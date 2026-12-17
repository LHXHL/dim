package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"slices"
	"strings"
)

const (
	mobileHistoryLimit     = 80
	mobileHistoryReadLimit = 128
	mobileHistoryReads     = 16
	mobileHistoryBytes     = 3 << 20
	mobileNoticeLimit      = 512
	mobileReplyBytes       = 512 << 10
)

var (
	errMobileHistoryIncomplete = errors.New("The conversation could not be read completely. Refresh and try again.")
	errMobileHistoryCursor     = errors.New("Reopen the session before loading older messages.")
)

type mobileLoadParams struct {
	SessionID         string `json:"sessionId"`
	EndpointID        string `json:"endpointId"`
	ProjectID         string `json:"projectId"`
	BeforeMessageID   string `json:"beforeMessageId"`
	Limit             *int   `json:"limit"`
	DiagnosticID      string `json:"diagnosticId"`
	ReadAccess        bool   `json:"readAccess"`
	IncludeTarget     bool   `json:"includeTarget"`
	IncludeCheckpoint bool   `json:"includeCheckpoint"`
}

type v4MobileAttach struct {
	SessionID string `json:"sessionId"`
	Cwd       string `json:"expectedCwd"`
	Portable  bool   `json:"portable"`
}

type v4MobileAttached struct {
	ApprovalReplay bool   `json:"approvalReplay"`
	SessionID      string `json:"sessionId"`
	Cwd            string `json:"cwd"`
	DefaultBranch  struct {
		ID       string  `json:"branchId"`
		Sequence *uint64 `json:"sequence"`
	} `json:"defaultBranch"`
}

type v4MobileTarget struct {
	SessionID string `json:"sessionId"`
	BranchID  string `json:"branchId"`
}

type v4MobileHistoryParams struct {
	PortableBytes int `json:"portableBytes,omitempty"`
	v4MobileTarget
	Limit   int     `json:"limit"`
	Before  *uint64 `json:"before,omitempty"`
	After   *uint64 `json:"after,omitempty"`
	Through *uint64 `json:"through,omitempty"`
}

type v4MobilePage struct {
	Items      []v4MobileFact `json:"items"`
	Through    *uint64        `json:"through"`
	NextAfter  *uint64        `json:"nextAfter"`
	NextBefore *uint64        `json:"nextBefore"`
	Done       *bool          `json:"done"`
	Source     string         `json:"historySource"`
	Execution  string         `json:"execution"`
}

type v4TranscriptPart struct {
	Type string `json:"type"`
	Text string `json:"text"`
	Name string `json:"name"`
}

type v4MobileFact struct {
	ID          string               `json:"id"`
	Sequence    uint64               `json:"sequence"`
	Created     *uint64              `json:"createAt"`
	Kind        string               `json:"kind"`
	Content     []v4TranscriptPart   `json:"content"`
	InputID     string               `json:"inputId"`
	RequestID   string               `json:"requestId"`
	Delta       string               `json:"delta"`
	TurnID      string               `json:"turnId"`
	Calls       []v4MobileCall       `json:"calls"`
	CallID      string               `json:"callId"`
	CallEventID string               `json:"callEventId"`
	Dispatched  bool                 `json:"dispatched"`
	ToolResult  *v4MobileToolResult  `json:"result"`
	Results     []v4MobileToolResult `json:"results"`
}

type v4MobileNotice struct {
	v4MobileTarget
	Fact         v4MobileFact `json:"event"`
	approval     *v4MobileApprovalNotice
	questionOnly bool
}

type mobilePart struct {
	Type       string               `json:"type"`
	Text       *string              `json:"text,omitempty"`
	Thinking   *string              `json:"thinking,omitempty"`
	CallID     string               `json:"id,omitempty"`
	Name       string               `json:"name,omitempty"`
	Input      json.RawMessage      `json:"input,omitempty"`
	ToolUseID  string               `json:"tool_use_id,omitempty"`
	Content    json.RawMessage      `json:"content,omitempty"`
	Structured json.RawMessage      `json:"structuredContent,omitempty"`
	IsError    *bool                `json:"is_error,omitempty"`
	FileID     string               `json:"fileId,omitempty"`
	MediaType  string               `json:"mediaType,omitempty"`
	Size       int64                `json:"size,omitempty"`
	Version    string               `json:"version,omitempty"`
	Source     *mobileArtifactImage `json:"source,omitempty"`
}

type mobileMessage struct {
	ID                 string       `json:"messageId"`
	ClientMessageID    string       `json:"clientMessageId,omitempty"`
	Role               string       `json:"role"`
	OrderKey           string       `json:"orderKey"`
	Created            string       `json:"createdAt"`
	Updated            string       `json:"updatedAt,omitempty"`
	Parts              []mobilePart `json:"parts"`
	artifactWindow     *mobileArtifactWindow
	artifactsProjected bool
}

type mobileReadAccess struct {
	Mode   string `json:"mode"`
	Reason string `json:"reason"`
}

type mobileLoadReply struct {
	Messages        []mobileMessage    `json:"messages"`
	Session         *mobileSessionItem `json:"session,omitempty"`
	HasMore         bool               `json:"hasMore"`
	BeforeMessageID string             `json:"beforeMessageId,omitempty"`
	BranchID        string             `json:"branchId,omitempty"`
	Checkpoint      string             `json:"checkpoint,omitempty"`
	Access          *mobileReadAccess  `json:"access,omitempty"`
	Source          string             `json:"historySource,omitempty"`
	execution       string
}

// A window cursor belongs to this attachment and is fixed at the first read's head.
// Messages folded from a complete turn can remain in front of the returned window.
type mobileHistoryCursor struct {
	through *uint64
	before  *uint64
	done    bool
	older   []mobileMessage
	name    string
}

type mobileSubscription struct {
	v4MobileTarget
	cwd          string
	clientIDs    mobileClientIDs
	endpointID   string
	projectID    string
	history      mobileHistoryCursor
	lastSequence uint64
	lastID       string
	tools        map[mobileToolKey]mobileToolProgress
	toolBytes    int
	approvals    map[string]v4MobileApprovalRef
	questions    *mobileQuestionState
	permission   *mobilePermissionLimit
	artifacts    map[string]mobileArtifact
}

func readMobileLoad(raw json.RawMessage, older bool) (mobileLoadParams, int, error) {
	var params mobileLoadParams
	if err := readMobileParams(raw, &params); err != nil {
		return params, 0, err
	}
	if params.SessionID == "" || strings.TrimSpace(params.SessionID) != params.SessionID ||
		older != (params.BeforeMessageID != "") || older && (params.IncludeTarget || params.IncludeCheckpoint || params.DiagnosticID != "") {
		return params, 0, errMobileDirectoryParams
	}
	limit := mobileHistoryLimit
	if params.Limit != nil {
		if *params.Limit < 0 {
			return params, 0, errMobileDirectoryParams
		}
		if *params.Limit > 0 {
			limit = min(*params.Limit, mobileHistoryLimit)
		}
	}
	return params, limit, nil
}

func mobileMessageID(target v4MobileTarget, kind string, identity ...string) string {
	// Neither JSON separators nor HTML escaping have meaning in a wire identity.
	var buffer strings.Builder
	encode := json.NewEncoder(&buffer)
	encode.SetEscapeHTML(false)
	_ = encode.Encode(append([]string{target.SessionID, target.BranchID, kind}, identity...))
	return strings.TrimSuffix(buffer.String(), "\n")
}

func (event v4MobileFact) valid() bool {
	return event.ID != "" && event.Sequence > 0 && event.Sequence <= 9007199254740991 &&
		event.Created != nil && *event.Created <= 253402300799999
}

func (event v4MobileFact) row(target v4MobileTarget, role, identity string, parts []mobilePart) mobileMessage {
	return mobileMessage{
		ID: mobileMessageID(target, role, identity), Role: role, OrderKey: fmt.Sprintf("%016d", event.Sequence),
		Created: mobileDate(*event.Created), Updated: mobileDate(*event.Created), Parts: parts,
	}
}

func (event v4MobileFact) user(target v4MobileTarget) (mobileMessage, error) {
	if len(event.Content) == 0 {
		return mobileMessage{}, errMobileHistoryIncomplete
	}
	parts := make([]mobilePart, 0, len(event.Content))
	for _, block := range event.Content {
		var text string
		switch block.Type {
		case "text":
			text = block.Text
		case "image":
			text = "[Image attachment]"
		case "attachment":
			text = "[Attachment: " + block.Name + "]"
		default:
			return mobileMessage{}, errMobileHistoryIncomplete
		}
		parts = append(parts, mobilePart{Type: "text", Text: &text})
	}
	return event.row(target, "user", event.ID, parts), nil
}

func mobileHistoryRows(target v4MobileTarget, events []v4MobileFact) ([]mobileMessage, error) {
	rows := make([]mobileMessage, 0)
	assistants := make(map[string]int)
	calls := make(map[[2]string]bool)
	var turnStart uint64
	var turnID string
	var turnRow int
	assistant := func(event v4MobileFact) *mobileMessage {
		index, exists := assistants[event.RequestID]
		if !exists {
			index = len(rows)
			assistants[event.RequestID] = index
			rows = append(rows, event.row(target, "assistant", event.RequestID, nil))
		}
		return &rows[index]
	}
	for _, event := range events {
		switch event.Kind {
		case "turn_start":
			turnStart, turnID, turnRow = *event.Created, event.TurnID, len(rows)
		case "turn_end":
			if turnStart != 0 && turnID == event.TurnID {
				window := &mobileArtifactWindow{turnStart, *event.Created, event.Sequence}
				for i := turnRow; i < len(rows); i++ {
					if rows[i].Role == "assistant" {
						rows[i].artifactWindow = window
					}
				}
				turnStart = 0
			}
		case "user":
			row, err := event.user(target)
			if err != nil {
				return nil, err
			}
			rows = append(rows, row)
		case "input_removed":
			// Delta reconciliation discards its upsert and emits the removal.
		case "text", "thinking":
			if event.RequestID == "" {
				return nil, errMobileHistoryIncomplete
			}
			row := assistant(event)
			row.Updated = mobileDate(*event.Created)
			parts := row.Parts
			if len(parts) == 0 || parts[len(parts)-1].Type != event.Kind {
				value := event.Delta
				part := mobilePart{Type: event.Kind}
				if event.Kind == "text" {
					part.Text = &value
				} else {
					part.Thinking = &value
				}
				row.Parts = append(parts, part)
			} else if event.Kind == "text" {
				*parts[len(parts)-1].Text += event.Delta
			} else {
				*parts[len(parts)-1].Thinking += event.Delta
			}
		case "tool_calls":
			if event.RequestID == "" || len(event.Calls) == 0 {
				return nil, errMobileHistoryIncomplete
			}
			for _, call := range event.Calls {
				if !call.valid() {
					return nil, errMobileHistoryIncomplete
				}
				key := [2]string{event.RequestID, call.ID}
				if calls[key] {
					continue
				}
				row := assistant(event)
				row.Updated = mobileDate(*event.Created)
				row.Parts = append(row.Parts, mobilePart{Type: "tool_use", CallID: mobileToolID(target, event.RequestID, call.ID), Name: call.Name, Input: call.Input})
				calls[key] = true
			}
		case "tool_results":
			if event.RequestID == "" || len(event.Results) == 0 {
				return nil, errMobileHistoryIncomplete
			}
			parts := make([]mobilePart, 0, len(event.Results))
			for _, result := range event.Results {
				if !result.valid() {
					return nil, errMobileHistoryIncomplete
				}
				parts = append(parts, mobilePart{Type: "tool_result", ToolUseID: mobileToolID(target, event.RequestID, result.CallID), Content: result.Content, Structured: result.Structured, IsError: result.IsError})
			}
			row := event.row(target, "tool_result", event.ID, parts)
			row.ID = mobileMessageID(target, "result", event.ID)
			rows = append(rows, row)
		case "tool_start", "tool_completed":
		default:
			return nil, errMobileHistoryIncomplete
		}
	}
	return rows, nil
}

func (b *mobileBusiness) historyPage(ctx context.Context, target v4MobileTarget, cursor mobileHistoryCursor, limit int, seed *mobileSubscription) (mobileLoadReply, mobileHistoryCursor, error) {
	var events []v4MobileFact
	var rows []mobileMessage
	var source, execution string
	before := cursor.before
	done := cursor.done
	var size int
	for reads := 0; !done && len(rows)+len(cursor.older) <= limit; reads++ {
		if reads == mobileHistoryReads {
			return mobileLoadReply{}, cursor, errMobileHistoryIncomplete
		}
		var page v4MobilePage
		params := v4MobileHistoryParams{PortableBytes: mobileReplyBytes, v4MobileTarget: target, Limit: mobileHistoryReadLimit, Before: before, Through: cursor.through}
		if err := b.readTranscript(ctx, params, &page); err != nil {
			return mobileLoadReply{}, cursor, err
		}
		if page.Items == nil || page.Through == nil || page.NextAfter == nil || page.Done == nil ||
			*page.NextAfter != *page.Through || (cursor.through != nil && *cursor.through != *page.Through) ||
			(page.Source != "live_owner" && page.Source != "persisted") {
			return mobileLoadReply{}, cursor, errMobileHistoryIncomplete
		}
		if !*page.Done && (page.NextBefore == nil || *page.NextBefore == 0 || *page.NextBefore > *page.Through ||
			(before != nil && *page.NextBefore >= *before)) {
			return mobileLoadReply{}, cursor, errMobileHistoryIncomplete
		}
		var previous uint64
		for _, event := range page.Items {
			if !event.valid() || event.Sequence <= previous || event.Sequence > *page.Through ||
				(before != nil && event.Sequence >= *before) || (page.NextBefore != nil && event.Sequence < *page.NextBefore) {
				return mobileLoadReply{}, cursor, errMobileHistoryIncomplete
			}
			previous = event.Sequence
			for _, block := range event.Content {
				size += len(block.Text) + len(block.Name) + 32
			}
			size += len(event.Delta) + 256
			for _, call := range event.Calls {
				size += len(call.Input) + len(call.Name)
			}
			for _, result := range event.Results {
				size += len(result.Content) + len(result.Structured)
			}
			if event.ToolResult != nil {
				size += len(event.ToolResult.Content) + len(event.ToolResult.Structured)
			}
		}
		if size > mobileHistoryBytes {
			return mobileLoadReply{}, cursor, errMobileHistoryIncomplete
		}
		if cursor.through == nil {
			if page.Execution != "idle" && page.Execution != "running" {
				return mobileLoadReply{}, cursor, errMobileHistoryIncomplete
			}
			execution = page.Execution
			source = page.Source
		} else if source != "" && source != page.Source {
			return mobileLoadReply{}, cursor, errMobileHistoryIncomplete
		}
		cursor.through = page.Through
		done = *page.Done
		before = page.NextBefore
		events = slices.Concat(page.Items, events)
		// A complete turn starts a fresh set of model request identities. If native
		// paging cuts through a turn, never create its first row from that suffix.
		start := 0
		if !done {
			start = slices.IndexFunc(events, func(event v4MobileFact) bool { return event.Kind == "turn_start" })
			if start < 0 {
				continue
			}
		}
		projected, err := mobileHistoryRows(target, events[start:])
		if err != nil {
			return mobileLoadReply{}, cursor, err
		}
		rows = projected
		if !done {
			cursor.before = &events[start].Sequence
		}
	}
	if seed != nil {
		for i := len(events) - 1; i >= 0; i-- {
			if events[i].Kind != "turn_start" {
				continue
			}
			for _, event := range events[i:] {
				if err := seed.toolFacts(event, nil); err != nil {
					return mobileLoadReply{}, cursor, err
				}
			}
			break
		}
	}
	rows = slices.Concat(rows, cursor.older)
	if rows == nil {
		rows = []mobileMessage{}
	}
	if seed != nil {
		seed.clientIDs = b.inputIDs(ctx, target)
		seed.clientIDs.project(rows)
	} else {
		b.projectInputIDs(ctx, target, rows)
	}
	start := max(len(rows)-limit, 0)
	if b.control(mobileArtifactCapability) {
		active := seed
		if active == nil && b.hasControlTarget(target) {
			active = b.active
		}
		if active != nil {
			if b.historyAuthorize(ctx) != nil {
				return mobileLoadReply{}, cursor, errMobileHistoryAuthorization
			}
			active.projectArtifacts(ctx, rows[start:])
			if b.historyAuthorize(ctx) != nil {
				return mobileLoadReply{}, cursor, errMobileHistoryAuthorization
			}
		}
	}
	// Keep the most recent complete rows that fit one legacy encrypted frame.
	for bytes, i := 0, len(rows)-1; i >= start; i-- {
		encoded, err := json.Marshal(rows[i])
		if err != nil || len(encoded) > mobileReplyBytes {
			return mobileLoadReply{}, cursor, errMobileHistoryIncomplete
		}
		bytes += len(encoded) + 1
		if bytes > mobileReplyBytes {
			start = i + 1
			break
		}
	}
	cursor.done = done
	cursor.older = slices.Clone(rows[:start])
	cursor.name = ""
	reply := mobileLoadReply{Messages: rows[start:], HasMore: start > 0, Source: source, execution: execution}
	if reply.HasMore {
		cursor.name = reply.Messages[0].ID
		reply.BeforeMessageID = cursor.name
	}
	return reply, cursor, nil
}

type mobileClientIDs map[string]string

func (ids mobileClientIDs) associate(target v4MobileTarget, event, client string) {
	key := mobileMessageID(target, "user", event)
	if prior, ok := ids[key]; ok && prior != client {
		ids[key] = ""
	} else {
		ids[key] = client
	}
}

func (b *mobileBusiness) inputIDs(ctx context.Context, target v4MobileTarget) mobileClientIDs {
	if b.input == nil {
		return nil
	}
	ids := make(mobileClientIDs)
	for record := range b.input.records(ctx, target) {
		if record.Phase == inputSubmitting {
			reply, _ := b.inputReceipt(ctx, record, record.ID)
			if reply.State == "accepted" {
				ids.associate(target, reply.Event, record.ID)
			}
		} else if record.Phase == inputAccepted && record.Event != "" {
			ids.associate(target, record.Event, record.ID)
		}
	}
	return ids
}

func (ids mobileClientIDs) project(rows []mobileMessage) {
	for i := range rows {
		if rows[i].Role == "user" {
			rows[i].ClientMessageID = ids[rows[i].ID]
		}
	}
}

func (b *mobileBusiness) projectInputIDs(ctx context.Context, target v4MobileTarget, rows []mobileMessage) {
	var ids mobileClientIDs
	attached := b.hasControlTarget(target)
	if attached {
		ids = b.active.clientIDs
	}
	if b.input != nil && slices.ContainsFunc(rows, func(row mobileMessage) bool {
		return row.Role == "user" && ids[row.ID] == ""
	}) {
		ids = b.inputIDs(ctx, target)
		if attached {
			b.active.clientIDs = ids
		}
	}
	ids.project(rows)
}

type mobileNotification struct {
	Version string `json:"jsonrpc"`
	Method  string `json:"method"`
	Params  any    `json:"params"`
}

type mobileUserNotice struct {
	SessionID string        `json:"sessionId"`
	Message   mobileMessage `json:"message"`
}

type mobileMessageRemovedNotice struct {
	SessionID string `json:"sessionId"`
	MessageID string `json:"messageId"`
}

type mobileDeltaNotice struct {
	SessionID string `json:"sessionId"`
	MessageID string `json:"messageId"`
	Delta     string `json:"delta"`
}

type mobileRunNotice struct {
	SessionID string `json:"sessionId"`
	RunID     string `json:"runId"`
}

func (b *mobileBusiness) load(ctx context.Context, raw json.RawMessage) (mobileLoadReply, error) {
	params, limit, err := readMobileLoad(raw, false)
	if err != nil {
		return mobileLoadReply{}, err
	}
	if params.IncludeTarget && (b.input == nil || b.readOnly) {
		return mobileLoadReply{}, errMobileInputParams
	}
	if params.IncludeCheckpoint {
		if b.historyTokens == nil {
			return mobileLoadReply{}, errMobileDirectoryParams
		}
		if err := b.historyAuthorize(ctx); err != nil {
			return mobileLoadReply{}, errMobileHistoryAuthorization
		}
	}
	return b.loadSession(ctx, params, limit)
}

func (b *mobileBusiness) loadSession(ctx context.Context, params mobileLoadParams, limit int) (mobileLoadReply, error) {
	page, err := b.directory.sessions(ctx, v4CatalogParams{
		mobileCatalogWindow: mobileCatalogWindow{Limit: 1},
		SessionIDs:          []string{params.SessionID}, WithACPSessions: true, WithAutomation: true,
	})
	if err != nil {
		return mobileLoadReply{}, err
	}
	if len(page.Sessions) != 1 || page.Sessions[0].ID != params.SessionID || page.NextCursor != "" {
		return mobileLoadReply{}, errMobileHistoryIncomplete
	}
	row := page.Sessions[0]
	worktrees, err := b.directory.worktreeView(ctx)
	if err != nil {
		return mobileLoadReply{}, err
	}
	summary, err := row.mobile(worktrees)
	if err != nil {
		return mobileLoadReply{}, err
	}
	projectHash := params.ProjectID
	if params.EndpointID != "" {
		projectHash = strings.TrimPrefix(projectHash, params.EndpointID+":")
	}
	catalogRoute := b.directory.workspace[projectHash] != "" ||
		(b.directory.groupWorktrees && validMobileWorkspaceHash(projectHash))
	if catalogRoute && projectHash != summary.RootHash &&
		(summary.Worktree == nil || summary.Worktree.ParentWorkspaceRootHash != projectHash) {
		return mobileLoadReply{}, errMobileDirectoryParams
	}
	b.attaching = params.SessionID
	b.approvalsReady = false
	defer func() { b.attaching = "" }()
	var attached v4MobileAttached
	if err := b.attachTranscript(ctx, params.SessionID, row.Cwd, &attached); err != nil {
		if !errors.Is(err, errMobileBackendRejected) && !errors.Is(err, errMobileBackendInvalidParams) {
			b.noticeErr = err
		}
		return mobileLoadReply{}, err
	}
	installed := false
	defer func() {
		if !installed {
			if b.active != nil && b.active.SessionID == params.SessionID {
				// The new attach replaced this subscription; its old stream cannot resume.
				b.active = nil
				b.noticeErr = errMobileHistoryIncomplete
			}
			if b.noticeErr == nil {
				if err := b.detach(ctx, params.SessionID); err != nil {
					b.noticeErr = err
				}
			}
		}
	}()
	if attached.SessionID != params.SessionID || attached.Cwd != row.Cwd || attached.DefaultBranch.ID == "" || attached.DefaultBranch.Sequence == nil {
		b.noticeErr = errMobileHistoryIncomplete
		return mobileLoadReply{}, b.noticeErr
	}
	// Native attachment replies precede replay of its pending approvals.
	b.notices = slices.DeleteFunc(b.notices, func(notice v4MobileNotice) bool {
		return notice.approval != nil && notice.SessionID == params.SessionID
	})
	if attached.ApprovalReplay && b.control(mobileApprovalCapability) {
		if err := b.waitForApprovalReplay(ctx); err != nil {
			b.noticeErr = err
			return mobileLoadReply{}, err
		}
	}
	target := v4MobileTarget{SessionID: attached.SessionID, BranchID: attached.DefaultBranch.ID}
	candidate := &mobileSubscription{v4MobileTarget: target, cwd: row.Cwd, endpointID: params.EndpointID, projectID: params.ProjectID}
	if b.active != nil && b.active.v4MobileTarget == target && b.active.cwd == candidate.cwd {
		candidate.permission = b.active.permission
		candidate.artifacts = b.active.artifacts
	}
	reply, cursor, err := b.historyPage(ctx, target, mobileHistoryCursor{}, limit, candidate)
	if err != nil {
		return mobileLoadReply{}, err
	}
	if *cursor.through < *attached.DefaultBranch.Sequence {
		return mobileLoadReply{}, errMobileHistoryIncomplete
	}
	if b.control(mobileQuestionCapability) {
		candidate.questions, err = b.readQuestions(ctx, target, *cursor.through)
		if err != nil {
			return mobileLoadReply{}, err
		}
	}
	if b.active != nil && b.active.SessionID != params.SessionID {
		if err := b.detach(ctx, b.active.SessionID); err != nil {
			b.noticeErr = err
			return mobileLoadReply{}, err
		}
	}
	if candidate.questions != nil {
		if err := candidate.reconcileQuestions(b.notices); err != nil {
			return mobileLoadReply{}, err
		}
	}
	candidate.history, candidate.lastSequence = cursor, *cursor.through
	b.active = candidate
	installed = true
	// The directory can change during attach or describe another branch. Initial
	// running state belongs to the established branch at the same head H.
	summary.Execution = reply.execution
	switch {
	case b.control(mobileApprovalCapability) && b.reconcileApprovalReplay(candidate.SessionID):
		summary.Execution = "waiting_permission"
		summary.PendingInteraction = true
	case candidate.questions != nil && len(candidate.questions.cards) != 0:
		summary.Execution = "waiting_user"
		summary.PendingInteraction = true
	default:
		summary.PendingInteraction = false
	}
	reply.Session = &summary
	if params.IncludeTarget || params.IncludeCheckpoint {
		reply.BranchID = target.BranchID
	}
	if params.IncludeCheckpoint {
		reply.Checkpoint = b.historyTokens.seal(mobileHistoryPosition{v4MobileTarget: target, After: *cursor.through})
	}
	if params.ReadAccess {
		reply.Access = &mobileReadAccess{Mode: "read_only", Reason: "access_unconfirmed"}
	} else {
		reply.Source = ""
	}
	return reply, nil
}

func (b *mobileBusiness) loadOlder(ctx context.Context, raw json.RawMessage) (mobileLoadReply, error) {
	params, limit, err := readMobileLoad(raw, true)
	if err != nil {
		return mobileLoadReply{}, err
	}
	active := b.active
	if active == nil || active.SessionID != params.SessionID || active.history.name != params.BeforeMessageID ||
		(params.EndpointID != "" && params.EndpointID != active.endpointID) ||
		(params.ProjectID != "" && params.ProjectID != active.projectID) {
		return mobileLoadReply{}, errMobileHistoryCursor
	}
	reply, cursor, err := b.historyPage(ctx, active.v4MobileTarget, active.history, limit, nil)
	if err != nil {
		return mobileLoadReply{}, err
	}
	active.history = cursor
	reply.Source = ""
	return reply, nil
}

func (b *mobileBusiness) detach(ctx context.Context, sessionID string) error {
	return b.call(ctx, "session.detach", struct {
		SessionID string `json:"sessionId"`
	}{sessionID}, &struct{}{})
}

func (b *mobileBusiness) bufferNotice(message mobileBackendMessage) error {
	var notice v4MobileNotice
	if b.legacy {
		switch message.Method {
		case "session.mobile.event", "session.mobile.steer":
			if err := decodeLegacyEvent(message, &notice); err != nil {
				return err
			}
			message.Method = "session.transcript.event"
		case "session.mobile.question":
			message.Method = "session.question.changed"
		case "session.mobile.approvals_ready":
			message.Method = "session.approval.replay_complete"
		}
	}
	switch message.Method {
	case "session.transcript.event":
		if (!b.legacy && json.Unmarshal(message.Params, &notice) != nil) || notice.SessionID == "" || notice.BranchID == "" || !notice.Fact.valid() {
			return errMobileHistoryIncomplete
		}
		if notice.Fact.Kind == "steer_inserted" && !b.control(mobileSteerCapability) {
			return nil
		}
	case "session.question.changed":
		if !b.control(mobileQuestionCapability) {
			return nil
		}
		var err error
		notice, err = readMobileQuestionNotice(message.Params)
		if err != nil {
			return err
		}
	case "session.approval.replay_complete":
		if b.attaching != "" && b.control(mobileApprovalCapability) {
			var ready struct {
				SessionID string `json:"sessionId"`
			}
			if json.Unmarshal(message.Params, &ready) != nil || ready.SessionID == "" {
				return errMobileHistoryIncomplete
			}
			if ready.SessionID == b.attaching {
				b.approvalsReady = true
			}
		}
		return nil
	case "approval.request", "approval.resolved", "approval.cancelled":
		if !b.control(mobileApprovalCapability) {
			return nil
		}
		approval := v4MobileApprovalNotice{method: message.Method}
		if json.Unmarshal(message.Params, &approval) != nil || approval.SessionID == "" || approval.BranchID == "" || approval.RequestID == "" {
			return errMobileHistoryIncomplete
		}
		if approval.SessionID != b.attaching && (b.active == nil || approval.SessionID != b.active.SessionID) {
			return nil
		}
		notice = v4MobileNotice{v4MobileTarget: approval.v4MobileTarget, approval: &approval}
	default:
		return nil
	}
	if notice.approval == nil && notice.SessionID != b.attaching && (b.active == nil || notice.v4MobileTarget != b.active.v4MobileTarget) {
		return nil
	}
	b.noticeBytes += len(message.Params)
	if len(b.notices) >= mobileNoticeLimit || b.noticeBytes > mobileHistoryBytes {
		return errMobileHistoryIncomplete
	}
	b.notices = append(b.notices, notice)
	return nil
}

func (b *mobileBusiness) flushNotices(ctx context.Context, send func(mobileNotification) error) error {
	defer func() {
		b.notices = nil
		b.noticeBytes = 0
	}()
	if b.noticeErr != nil {
		return b.noticeErr
	}
	active := b.active
	if active == nil {
		return nil
	}
	if b.input != nil && slices.ContainsFunc(b.notices, func(notice v4MobileNotice) bool {
		if notice.v4MobileTarget != active.v4MobileTarget {
			return false
		}
		event := notice.Fact
		switch event.Kind {
		case "user":
			return active.clientIDs[mobileMessageID(active.v4MobileTarget, "user", event.ID)] == ""
		case "steer_inserted":
			return active.clientIDs[mobileMessageID(active.v4MobileTarget, "user", event.InputID)] == ""
		}
		return false
	}) {
		lookup, cancel := context.WithTimeout(ctx, mobileBusinessWait)
		active.clientIDs = b.inputIDs(lookup, active.v4MobileTarget)
		cancel()
		if b.noticeErr != nil {
			return b.noticeErr
		}
	}
	if active.questions != nil && active.questions.replay {
		active.questions.replay = false
		for _, card := range active.questions.cards {
			if err := send(card.requested(active.SessionID)); err != nil {
				return err
			}
		}
	}
	for _, notice := range b.notices {
		if notice.approval != nil {
			if notice.SessionID == active.SessionID {
				if err := active.projectApproval(*notice.approval, send); err != nil {
					return err
				}
			}
			continue
		}
		if notice.v4MobileTarget != active.v4MobileTarget {
			continue
		}
		event := notice.Fact
		if active.questions != nil {
			if err := active.questionFacts(event, send); err != nil {
				return err
			}
		}
		if notice.questionOnly {
			continue
		}
		if event.Sequence <= *active.history.through || (event.Sequence == active.lastSequence && event.ID == active.lastID) {
			continue
		}
		if event.Sequence <= active.lastSequence {
			return errMobileHistoryIncomplete
		}
		if err := active.toolFacts(event, send); err != nil {
			return err
		}
		notification, err := active.project(event)
		if err != nil {
			return err
		}
		if event.Kind == "turn_end" && b.control(mobileContextUsageCapability) {
			reset := mobileNotification{"2.0", "event/context:reset", struct {
				SessionID string `json:"sessionId"`
			}{active.SessionID}}
			if err := send(reset); err != nil {
				return err
			}
		}
		if notification != nil {
			if err := send(*notification); err != nil {
				return err
			}
		}
		active.lastID, active.lastSequence = event.ID, event.Sequence
	}
	return nil
}

func (active *mobileSubscription) project(event v4MobileFact) (*mobileNotification, error) {
	var method string
	var params any
	switch event.Kind {
	case "steer_inserted":
		if event.InputID == "" {
			return nil, errMobileHistoryIncomplete
		}
		id := mobileMessageID(active.v4MobileTarget, "user", event.InputID)
		method, params = "event/steer:inserted", mobileSteerNotice{
			SessionID: active.SessionID, MessageID: id, SteerCount: 1, ClientMessageID: active.clientIDs[id],
		}
	case "user":
		message, err := event.user(active.v4MobileTarget)
		if err != nil {
			return nil, err
		}
		message.ClientMessageID = active.clientIDs[message.ID]
		method, params = "event/message:user", mobileUserNotice{active.SessionID, message}
	case "input_removed":
		id, err := event.removedMessageID(active.v4MobileTarget)
		if err != nil {
			return nil, err
		}
		method, params = "event/message:removed", mobileMessageRemovedNotice{active.SessionID, id}
	case "text":
		if event.RequestID == "" {
			return nil, errMobileHistoryIncomplete
		}
		method, params = "event/text:delta", mobileDeltaNotice{
			active.SessionID, mobileMessageID(active.v4MobileTarget, "assistant", event.RequestID), event.Delta,
		}
	case "thinking":
		// The legacy phone stores this preview by Session. Let authoritative
		// history place it under its request instead of guessing a live owner.
		return nil, nil
	case "turn_start", "turn_end":
		if event.TurnID == "" {
			return nil, errMobileHistoryIncomplete
		}
		method = "event/run:started"
		if event.Kind == "turn_end" {
			method = "event/run:ended"
		}
		params = mobileRunNotice{active.SessionID, mobileMessageID(active.v4MobileTarget, "run", event.TurnID)}
	case "tool_calls", "tool_start", "tool_completed", "tool_results":
		return nil, nil
	default:
		return nil, errMobileHistoryIncomplete
	}
	return &mobileNotification{"2.0", method, params}, nil
}

func (event v4MobileFact) removedMessageID(target v4MobileTarget) (string, error) {
	if event.InputID == "" {
		return "", errMobileHistoryIncomplete
	}
	return mobileMessageID(target, "user", event.InputID), nil
}
