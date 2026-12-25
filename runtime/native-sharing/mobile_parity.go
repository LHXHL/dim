package main

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
)

const (
	mobileCreatePreferencesCapability = "session_create_preferences_v1"
	mobileCreateWorktreeCapability    = "session_create_worktree_v1"
	mobileSessionToolsCapability      = "session_tools_v1"
	mobileAttentionCapability         = "session_attention_v1"
	mobileDirectoriesCapability       = "workspace_directories_v1"
)

var errMobileMethodUnavailable = errors.New("The operation is unavailable on this host.")
var errMobileQueueChanged = errors.New("The queued message has changed. Refresh the queue before trying again.")

type mobileParityMethod struct {
	wire     string
	native   string
	mutating bool
}

var mobileSessionTools = []mobileParityMethod{
	{"session.rename", "session.rename", true},
	{"session.files.search", "session.files.search", false},
	{"session.files.changes", "session.files.changes", false},
	{"session.input.pending", "session.input.pending", false},
	{"session.input.withdraw", "session.input.withdraw", true},
	{"session.context.compact", "session.context.compact", true},
}

func (b *mobileBusiness) parity(ctx context.Context, request mobileRequest) (result any, err error) {
	switch request.Method {
	case "session.attention.list":
		if b.control(mobileAttentionCapability) && b.historyAuthorize(ctx) == nil {
			return b.attention(ctx, request.Params)
		}
	case "workspace.scoped_directories":
		if b.control(mobileDirectoriesCapability) && b.historyAuthorize(ctx) == nil {
			return b.scopedDirectories(ctx, request.Params)
		}
	default:
		if b.control(mobileSessionToolsCapability) {
			if request.Method == "session.tools" {
				var target v4MobileTarget
				if readMobileParams(request.Params, &target) != nil || !b.hasControlTarget(target) || b.historyAuthorize(ctx) != nil {
					return nil, errMobileControlDenied
				}
				inventory, err := b.sessionMethods(ctx, target.SessionID)
				output := struct {
					Methods []string `json:"methods"`
				}{Methods: []string{}}
				for _, method := range mobileSessionTools {
					if slices.Contains(inventory, mobileSessionMethod{method.native, method.mutating}) {
						output.Methods = append(output.Methods, method.wire)
					}
				}
				return output, err
			}
			for _, method := range mobileSessionTools {
				if request.Method == method.wire {
					return b.sessionTool(ctx, method, request.Params)
				}
			}
		}
	}
	return nil, errMobileMethodUnavailable
}

type mobileSessionMethod struct {
	Name     string `json:"name"`
	Mutating bool   `json:"mutating"`
}

type mobileSessionRef struct {
	SessionID string `json:"sessionId"`
}

func (b *mobileBusiness) sessionMethods(ctx context.Context, session string) ([]mobileSessionMethod, error) {
	var inventory struct {
		Methods []mobileSessionMethod `json:"methods"`
	}
	err := b.call(ctx, "session.methods", mobileSessionRef{session}, &inventory)
	return inventory.Methods, err
}

type mobileSessionToolRequest struct {
	v4MobileTarget
	Title   string `json:"title"`
	Query   string `json:"query"`
	InputID string `json:"inputId"`
}

func (b *mobileBusiness) sessionTool(ctx context.Context, method mobileParityMethod, raw json.RawMessage) (any, error) {
	var p mobileSessionToolRequest
	if readMobileParams(raw, &p) != nil || p.SessionID == "" || p.BranchID == "" {
		return nil, errMobileDirectoryParams
	}
	if !b.hasControlTarget(p.v4MobileTarget) || b.historyAuthorize(ctx) != nil ||
		method.mutating && (b.input == nil || b.inputAuthorize(ctx) != nil) {
		return nil, errMobileControlDenied
	}
	inventory, err := b.sessionMethods(ctx, p.SessionID)
	if err != nil {
		return nil, err
	}
	if !slices.Contains(inventory, mobileSessionMethod{method.native, method.mutating}) {
		return nil, errMobileMethodUnavailable
	}
	ref := mobileSessionRef{p.SessionID}
	switch method.native {
	case "session.rename":
		var reply struct {
			Title string `json:"title"`
		}
		p.Title = strings.TrimSpace(p.Title)
		if len(p.Title) == 0 || len(p.Title) > 1024 {
			return nil, errMobileDirectoryParams
		}
		err := b.call(ctx, method.native, struct {
			mobileSessionRef
			Title string `json:"title"`
		}{ref, p.Title}, &reply)
		return reply, err
	case "session.files.search":
		if len(p.Query) > 512 || strings.ContainsRune(p.Query, 0) {
			return nil, errMobileDirectoryParams
		}
		var reply struct {
			Candidates []struct {
				Path string `json:"relativePath"`
				Dir  bool   `json:"dir"`
			} `json:"candidates"`
		}
		err := b.call(ctx, method.native, struct {
			mobileSessionRef
			Query string `json:"query"`
			Limit int    `json:"limit"`
		}{ref, p.Query, 50}, &reply)
		return reply, err
	case "session.files.changes":
		var reply struct {
			Kind  string `json:"kind"`
			Files []struct {
				Path   string `json:"path"`
				Status string `json:"status"`
			} `json:"files"`
			More bool `json:"more"`
		}
		err := b.call(ctx, method.native, ref, &reply)
		if len(reply.Files) > 200 {
			reply.Files, reply.More = reply.Files[:200], true
		}
		return reply, err
	case "session.input.pending", "session.input.withdraw":
		return b.queueOperation(ctx, method.native, p)
	case "session.context.compact":
		var reply struct {
			Status string `json:"status"`
			Reason string `json:"reason,omitempty"`
		}
		err := b.callTarget(ctx, p.v4MobileTarget, method.native, p.v4MobileTarget, &reply)
		if errors.Is(err, errMobileControlTarget) {
			return nil, errMobileControlDenied
		}
		return reply, err
	}
	return nil, errMobileMethodUnavailable
}

type mobileHeldInput struct {
	ID           string `json:"inputId"`
	Text         string `json:"text"`
	Editable     bool   `json:"editable"`
	Withdrawable bool   `json:"withdrawable"`
}

func (b *mobileBusiness) queueOperation(ctx context.Context, method string, p mobileSessionToolRequest) (any, error) {
	var pending struct {
		Branch string `json:"branchId"`
		Inputs []struct {
			ID      string `json:"inputId"`
			Mode    string `json:"mode"`
			Applied bool   `json:"applied"`
			User    *struct {
				Content []v4MobileContentBlock `json:"content"`
			} `json:"user"`
		} `json:"inputs"`
		Next json.RawMessage `json:"next"`
	}
	if err := b.call(ctx, "session.input.pending", p.v4MobileTarget, &pending); err != nil || pending.Branch != p.BranchID {
		return nil, errMobileQueueChanged
	}
	owned := make(map[string]bool)
	for _, row := range pending.Inputs {
		if row.Mode == "queue" && !row.Applied && row.User != nil {
			owned[row.ID] = false
		}
	}
	if b.input != nil && len(owned) != 0 {
		b.input.markOwnedQueued(ctx, p.v4MobileTarget, owned)
	}
	if method == "session.input.pending" {
		held := make([]mobileHeldInput, 0, len(owned))
		for _, row := range pending.Inputs {
			if !owned[row.ID] {
				continue
			}
			var text []string
			for _, block := range row.User.Content {
				if block.Type == "text" && block.Text != "" {
					text = append(text, block.Text)
				}
			}
			held = append(held, mobileHeldInput{ID: row.ID, Text: strings.Join(text, "\n"), Withdrawable: true})
		}
		return struct {
			Inputs []mobileHeldInput `json:"inputs"`
			More   bool              `json:"more"`
		}{held, len(pending.Next) > 0 && string(pending.Next) != "null"}, nil
	}
	if method == "session.input.withdraw" && owned[p.InputID] {
		var reply struct {
			Status string `json:"status"`
		}
		err := b.callTarget(ctx, p.v4MobileTarget, method, struct {
			v4MobileTarget
			InputID string `json:"inputId"`
		}{p.v4MobileTarget, p.InputID}, &reply)
		if errors.Is(err, errMobileControlTarget) {
			return nil, errMobileQueueChanged
		}
		return reply, err
	}
	return nil, errMobileQueueChanged
}

func (s mobileInputStore) markOwnedQueued(ctx context.Context, target v4MobileTarget, ids map[string]bool) {
	remaining := len(ids)
	for receipt := range s.records(ctx, target) {
		if matched, exists := ids[receipt.Event]; exists && !matched && !receipt.Steer && receipt.Phase == inputAccepted {
			ids[receipt.Event] = true
			remaining--
			if remaining == 0 {
				return
			}
		}
	}
}

type mobileAttentionCursor struct {
	Session string `json:"sessionId"`
	Branch  string `json:"branchId"`
}

func (b *mobileBusiness) attention(ctx context.Context, raw json.RawMessage) (any, error) {
	var request struct {
		SessionIDs []string `json:"sessionIds"`
	}
	if readMobileParams(raw, &request) != nil || len(request.SessionIDs) > 200 {
		return nil, errMobileDirectoryParams
	}
	output := struct {
		Sessions map[string]mobileAttentionCounts `json:"sessions"`
	}{make(map[string]mobileAttentionCounts)}
	if len(request.SessionIDs) == 0 {
		return output, nil
	}
	visible, err := b.directory.sessions(ctx, v4CatalogParams{
		mobileCatalogWindow: mobileCatalogWindow{Limit: 200}, SessionIDs: request.SessionIDs,
	})
	if err != nil {
		return nil, err
	}
	allowed := make(map[string]bool, len(visible.Sessions))
	for _, row := range visible.Sessions {
		allowed[row.ID] = true
	}
	native := struct {
		Limit  int                    `json:"limit"`
		Cursor *mobileAttentionCursor `json:"cursor,omitempty"`
	}{Limit: 100}
	for {
		var page struct {
			Branches []struct {
				mobileAttentionCursor
				mobileAttentionCounts
			} `json:"branches"`
			Next *mobileAttentionCursor `json:"nextCursor"`
		}
		if err := b.call(ctx, "session.attention.list", native, &page); err != nil {
			return nil, err
		}
		for _, branch := range page.Branches {
			if allowed[branch.Session] {
				counts := output.Sessions[branch.Session]
				counts.Approvals += branch.Approvals
				counts.Questions += branch.Questions
				if counts.Approvals != 0 || counts.Questions != 0 {
					output.Sessions[branch.Session] = counts
				}
			}
		}
		if page.Next == nil {
			return output, nil
		}
		if native.Cursor != nil && *native.Cursor == *page.Next {
			return nil, errMobileDirectoryIncomplete
		}
		native.Cursor = page.Next
	}
}

type mobileAttentionCounts struct {
	Approvals int `json:"pendingApprovalCount"`
	Questions int `json:"pendingQuestionCount"`
}

func (b *mobileBusiness) scopedDirectories(ctx context.Context, raw json.RawMessage) (any, error) {
	var p struct {
		Workspace string `json:"workspaceId"`
		Path      string `json:"relativePath"`
		After     string `json:"after"`
	}
	if readMobileParams(raw, &p) != nil || !validMobileWorkspaceHash(p.Workspace) ||
		len(p.Path) > 1024 || len(p.After) > 255 {
		return nil, errMobileDirectoryParams
	}
	relative := "."
	if p.Path != "" {
		path, err := filepath.Localize(p.Path)
		if err != nil || path == "." {
			return nil, errMobileDirectoryParams
		}
		relative = path
	}
	cwd, err := b.directory.restoreAttachmentWorkspace(ctx, p.Workspace)
	if err != nil || cwd == "" {
		return nil, errMobileWorkspaceRefresh
	}
	root, err := os.OpenRoot(cwd)
	if err != nil {
		return nil, errMobileControlDenied
	}
	defer root.Close()
	dir, err := root.Open(relative)
	if err != nil {
		return nil, errMobileControlDenied
	}
	defer dir.Close()
	var native struct {
		Directories []struct {
			Name string `json:"name"`
		} `json:"directories"`
	}
	if err := b.call(ctx, "workspace.files.directories", struct {
		Path string `json:"path"`
	}{filepath.Join(cwd, relative)}, &native); err != nil {
		return nil, err
	}
	var output struct {
		Directories []string `json:"directories"`
		Next        string   `json:"next,omitempty"`
	}
	output.Directories = []string{}
	for _, row := range native.Directories {
		if row.Name <= p.After || filepath.Base(row.Name) != row.Name || strings.HasPrefix(row.Name, ".") {
			continue
		}
		info, err := root.Lstat(filepath.Join(relative, row.Name))
		if err != nil || !info.IsDir() {
			continue
		}
		if len(output.Directories) == 100 {
			output.Next = output.Directories[99]
			break
		}
		output.Directories = append(output.Directories, row.Name)
	}
	return output, nil
}
