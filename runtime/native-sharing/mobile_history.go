package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"slices"
	"strings"
	"time"
)

const (
	mobileHistoryLimit     = 80
	mobileHistoryReadLimit = 128
	mobileHistoryReads     = 16
	mobileHistoryBytes     = 3 << 20
	mobileNoticeLimit      = 512
	mobileReplyBytes       = 512 << 10

	mobileHistoryReplyReserve = time.Second
	mobileHistoryMaxSequence  = 9007199254740991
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
}

type v4MobileAttached struct {
	SessionID     string `json:"sessionId"`
	Cwd           string `json:"cwd"`
	DefaultBranch struct {
		ID       string  `json:"branchId"`
		Sequence *uint64 `json:"sequence"`
	} `json:"defaultBranch"`
}

type v4MobileTarget struct {
	SessionID string `json:"sessionId"`
	BranchID  string `json:"branchId"`
}

type v4MobileHistoryParams struct {
	LatestTurn bool `json:"latestTurn,omitempty"`
	v4MobileTarget
	Limit   int     `json:"limit"`
	Before  *uint64 `json:"before,omitempty"`
	After   *uint64 `json:"after,omitempty"`
	Through *uint64 `json:"through,omitempty"`
}

type v4MobilePage struct {
	ended      bool
	Events     []productEvent `json:"events"`
	Items      []v4MobileFact `json:"-"`
	Through    *uint64        `json:"through"`
	NextAfter  *uint64        `json:"nextAfter"`
	NextBefore *uint64        `json:"nextBefore"`
	Done       *bool          `json:"done"`
}

type v4TranscriptPart struct {
	Type string `json:"type"`
	Text string `json:"text"`
	Name string `json:"name"`
}

type v4MobileFact struct {
	ID          string
	Sequence    uint64
	Created     *uint64
	Kind        string
	Content     []v4TranscriptPart
	InputID     string
	RequestID   string
	Delta       string
	TurnID      string
	Calls       []v4MobileCall
	CallID      string
	CallEventID string
	steer       bool
	Dispatched  bool
	ToolResult  *v4MobileToolResult
	Results     []v4MobileToolResult
}

type v4MobileNotice struct {
	v4MobileTarget
	Fact         v4MobileFact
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
	branch             string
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
	Source          string             `json:"historySource,omitempty"`
	Access          *mobileReadAccess  `json:"access,omitempty"`

	execution string
}

// A window cursor belongs to this attachment and is fixed at the first read's head.
// Messages folded from a complete turn can remain in front of the returned window.
type mobileHistoryCursor struct {
	removed  map[string]bool
	consumed map[string]bool
	through  *uint64
	done     bool
	older    []mobileMessage
	name     string
	segments []mobileHistorySegment
	partial  []v4MobileFact
}

type mobileHistorySegment struct {
	target  v4MobileTarget
	through *uint64
	before  *uint64
	order   uint64
}

type mobileSubscription struct {
	v4MobileTarget
	cwd          string
	order        uint64
	ended        bool
	steers       map[string]bool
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
	return event.ID != "" && event.Sequence > 0 && event.Sequence <= mobileHistoryMaxSequence &&
		event.Created != nil && *event.Created <= 253402300799999
}

func (event v4MobileFact) row(order uint64, target v4MobileTarget, role, identity string, parts []mobilePart) mobileMessage {
	return mobileMessage{
		ID: mobileMessageID(target, role, identity), Role: role, OrderKey: fmt.Sprintf("%016d", order+event.Sequence),
		Created: mobileDate(*event.Created), Updated: mobileDate(*event.Created), Parts: parts, branch: target.BranchID,
	}
}

func (event v4MobileFact) user(order uint64, target v4MobileTarget) (mobileMessage, error) {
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
	return event.row(order, target, "user", event.ID, parts), nil
}

func mobileHistoryRows(target v4MobileTarget, events []v4MobileFact, order uint64) ([]mobileMessage, error) {
	rows := make([]mobileMessage, 0)
	assistants := make(map[string]int)
	calls := make(map[[2]string]bool)
	names := map[mobileToolKey]string{}
	var turnStart uint64
	var turnID string
	var turnRow int
	assistant := func(event v4MobileFact) *mobileMessage {
		index, exists := assistants[event.RequestID]
		if !exists {
			index = len(rows)
			assistants[event.RequestID] = index
			rows = append(rows, event.row(order, target, "assistant", event.RequestID, nil))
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
			row, err := event.user(order, target)
			if err != nil {
				return nil, err
			}
			rows = append(rows, row)
		case "input_removed", "input_consumed":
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
				if event.Dispatched {
					names[mobileToolKey{event.ID, event.RequestID, call.ID, event.TurnID}] = call.Name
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
				result.summarize(names[mobileToolKey{event.CallEventID, event.RequestID, result.CallID, event.TurnID}])
				if !result.valid() {
					return nil, errMobileHistoryIncomplete
				}
				parts = append(parts, mobilePart{Type: "tool_result", ToolUseID: mobileToolID(target, event.RequestID, result.CallID), Content: result.Content, Structured: result.Structured, IsError: result.IsError})
			}
			row := event.row(order, target, "tool_result", event.ID, parts)
			row.ID = mobileMessageID(target, "result", event.ID)
			rows = append(rows, row)
		case "tool_start", "tool_completed":
		default:
			return nil, errMobileHistoryIncomplete
		}
	}
	return rows, nil
}

type v4MobileBranch struct {
	BranchID       string  `json:"branchId"`
	ParentBranchID string  `json:"parentBranchId"`
	BranchPoint    *uint64 `json:"branchPoint"`
}

func (b *mobileBusiness) branchSegments(ctx context.Context, target v4MobileTarget) ([]mobileHistorySegment, uint64, bool, error) {
	var directory struct {
		Branches        []v4MobileBranch `json:"branches"`
		DefaultBranchID string           `json:"defaultBranchId"`
	}
	err := b.call(ctx, "session.branches", struct {
		SessionID string `json:"sessionId"`
	}{target.SessionID}, &directory)
	if errors.Is(err, errMobileBackendRead) {
		return nil, 0, false, err
	}
	var native *mobileBackendError
	if err != nil && b.eligibility != nil && errors.As(err, &native) && native.Code == -32601 {
		return []mobileHistorySegment{{target: target}}, 0, false, nil
	}
	if err != nil || directory.DefaultBranchID == "" {
		return nil, 0, false, errMobileHistoryIncomplete
	}
	listed := make(map[string]v4MobileBranch, len(directory.Branches))
	for _, branch := range directory.Branches {
		if branch.BranchID == "" || listed[branch.BranchID].BranchID != "" {
			return nil, 0, false, errMobileHistoryIncomplete
		}
		listed[branch.BranchID] = branch
	}
	if directory.DefaultBranchID != target.BranchID {
		return nil, 0, true, nil
	}
	var chain []v4MobileBranch
	var order uint64
	seen := map[string]bool{target.BranchID: true}
	for id := target.BranchID; ; {
		branch, ok := listed[id]
		if !ok {
			return nil, 0, false, errMobileHistoryIncomplete
		}
		if branch.ParentBranchID == "" {
			break
		}
		if branch.BranchPoint == nil || *branch.BranchPoint > mobileHistoryMaxSequence || seen[branch.ParentBranchID] {
			return nil, 0, false, errMobileHistoryIncomplete
		}
		seen[branch.ParentBranchID], order = true, order+*branch.BranchPoint
		if order > mobileHistoryMaxSequence {
			return nil, 0, false, errMobileHistoryIncomplete
		}
		chain = append(chain, branch)
		id = branch.ParentBranchID
	}
	segments := []mobileHistorySegment{{target: target, order: order}}
	offset := order
	for _, branch := range chain {
		through := *branch.BranchPoint
		offset -= through
		if through == 0 {
			continue
		}
		segments = append(segments, mobileHistorySegment{
			target:  v4MobileTarget{target.SessionID, branch.ParentBranchID},
			through: &through,
			order:   offset,
		})
	}
	return segments, order, true, nil
}

func (b *mobileBusiness) targetState(ctx context.Context, target v4MobileTarget) (uint64, bool, error) {
	if b.active != nil && b.active.SessionID == target.SessionID {
		return b.active.order, b.isCurrentTarget(target), nil
	}
	segments, order, checked, err := b.branchSegments(ctx, target)
	if err != nil {
		return 0, false, err
	}
	if !checked {
		return 0, true, nil
	}
	return order, segments != nil, nil
}

func cloneMobileSet(set map[string]bool) map[string]bool {
	if set == nil {
		return make(map[string]bool)
	}
	return maps.Clone(set)
}

func (b *mobileBusiness) historyPage(ctx context.Context, target v4MobileTarget, cursor mobileHistoryCursor, limit int, seed *mobileSubscription) (mobileLoadReply, mobileHistoryCursor, error) {
	saved := cursor
	execution := "idle"
	cursor.removed = cloneMobileSet(cursor.removed)
	cursor.consumed = cloneMobileSet(cursor.consumed)
	cursor.segments = slices.Clone(cursor.segments)
	var defaultEvents []v4MobileFact
	truncated, size := false, 0
	for reads := 0; !cursor.done && len(cursor.older) <= limit; reads++ {
		if reads == mobileHistoryReads {
			truncated = true
			break
		}
		segment := &cursor.segments[0]
		if seed != nil && segment.target != target {
			if deadline, ok := ctx.Deadline(); ok && time.Until(deadline) <= mobileHistoryReplyReserve {
				truncated = true
				break
			}
		}
		var page v4MobilePage
		params := v4MobileHistoryParams{LatestTurn: segment.before == nil, v4MobileTarget: segment.target, Limit: mobileHistoryReadLimit, Before: segment.before, Through: segment.through}
		if err := b.readHistory(ctx, params, &page); err != nil {
			if errors.Is(err, errMobileBackendRead) {
				return mobileLoadReply{}, saved, err
			}
			if segment.target != target {
				truncated = true
				break
			}
			return mobileLoadReply{}, saved, err
		}
		if seed != nil && page.ended && segment.target == target {
			seed.ended = true
		}
		for _, event := range page.Items {
			size += event.retainedBytes()
			if event.Kind != "input_removed" && event.Kind != "input_consumed" {
				continue
			}
			set := cursor.removed
			if event.Kind == "input_consumed" {
				set = cursor.consumed
			}
			if event.InputID == "" || len(set) >= mobileHistoryBytes/64 {
				return mobileLoadReply{}, saved, errMobileHistoryIncomplete
			}
			if event.Kind == "input_removed" {
				set[segment.target.BranchID+"\x00"+event.InputID] = true
			} else {
				set[event.InputID] = true
			}
		}
		segment.before = page.NextBefore
		if segment.target == target {
			cursor.through, segment.through = page.Through, page.Through
			defaultEvents = slices.Concat(page.Items, defaultEvents)
		}
		if *page.Through > mobileHistoryMaxSequence-segment.order {
			return mobileLoadReply{}, saved, errMobileHistoryIncomplete
		}
		finished := *page.Done && (!params.LatestTurn || page.NextBefore == nil || *page.NextBefore <= 1)
		events := slices.Concat(page.Items, cursor.partial)
		events = slices.DeleteFunc(events, func(f v4MobileFact) bool {
			return f.Kind == "user" && cursor.removed[segment.target.BranchID+"\x00"+f.ID]
		})
		start := 0
		if !finished {
			start = slices.IndexFunc(events, func(event v4MobileFact) bool { return event.Kind == "turn_start" })
		}
		if start < 0 {
			cursor.partial = events
		} else {
			projectedEvents := events[start:]
			if segment.target != target {
				projectedEvents = slices.DeleteFunc(projectedEvents, func(event v4MobileFact) bool { return event.Kind == "user" && !cursor.consumed[event.ID] })
			}
			projected, err := mobileHistoryRows(segment.target, projectedEvents, segment.order)
			if err != nil {
				return mobileLoadReply{}, saved, err
			}
			cursor.older = slices.Concat(projected, cursor.older)
			cursor.partial = nil
			if finished {
				clear(cursor.removed)
				cursor.segments = cursor.segments[1:]
				cursor.done = len(cursor.segments) == 0
			} else {
				cursor.partial = slices.Clone(events[:start])
			}
		}
		if !cursor.done && size >= mobileHistoryBytes {
			truncated = true
			break
		}
	}
	if seed != nil {
		marked := false
		for _, event := range defaultEvents {
			if event.Kind == "turn_end" {
				execution, marked = "idle", true
			} else if event.Kind != "user" && event.Kind != "input_removed" && event.Kind != "input_consumed" {
				execution, marked = "running", true
			}
			seed.trackSteer(event)
		}
		if !marked && !cursor.done && cursor.segments[0].target == target {
			execution = "unknown"
		}
		i := len(defaultEvents) - 1
		for ; i >= 0; i-- {
			if defaultEvents[i].Kind != "turn_start" {
				continue
			}
			for _, event := range defaultEvents[i:] {
				if err := seed.toolFacts(event, nil, false); err != nil {
					return mobileLoadReply{}, saved, err
				}
			}
			break
		}
		if i < 0 && !cursor.done && cursor.segments[0].target == target {
			for _, event := range defaultEvents {
				if err := seed.toolFacts(event, nil, true); err != nil {
					return mobileLoadReply{}, saved, err
				}
			}
		}
	}
	rows := append([]mobileMessage{}, cursor.older...)
	start := max(len(rows)-limit, 0)
	if seed != nil {
		seed.clientIDs = b.inputIDs(ctx, target)
		seed.clientIDs.project(rows[start:])
	} else {
		b.projectInputIDs(ctx, target, rows[start:])
	}
	if b.control(mobileArtifactCapability) {
		active := seed
		if active == nil && b.hasControlTarget(target) {
			active = b.active
		}
		if active != nil {
			if b.historyAuthorize(ctx) != nil {
				return mobileLoadReply{}, saved, errMobileHistoryAuthorization
			}
			active.projectArtifacts(ctx, rows[start:])
			if b.historyAuthorize(ctx) != nil {
				return mobileLoadReply{}, saved, errMobileHistoryAuthorization
			}
		}
	}
	for bytes, i := 0, len(rows)-1; i >= start; i-- {
		fitted, encoded, err := fitMobileRow(rows[i])
		if err != nil {
			return mobileLoadReply{}, saved, err
		}
		rows[i] = fitted
		if len(encoded)+1 > mobileReplyBytes {
			if i < len(rows)-1 || seed != nil && rows[i].branch != target.BranchID {
				start = i + 1
				break
			}
			return mobileLoadReply{}, saved, errMobileHistoryIncomplete
		}
		bytes += len(encoded) + 1
		if bytes > mobileReplyBytes {
			start = i + 1
			break
		}
	}
	cursor.older = slices.Clone(rows[:start])
	reply := mobileLoadReply{Messages: rows[start:], HasMore: start > 0 || truncated, execution: execution}
	if reply.HasMore {
		if len(reply.Messages) != 0 {
			cursor.name = reply.Messages[0].ID
		} else if cursor.name == "" {
			cursor.name = mobileMessageID(target, "before", "0")
		}
		reply.BeforeMessageID = cursor.name
	} else {
		cursor.name = ""
	}
	if len(reply.Messages) == 0 && seed == nil && !cursor.done {
		return mobileLoadReply{}, cursor, errMobileHistoryIncomplete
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
		return row.Role == "user" && row.branch == target.BranchID && ids[row.ID] == ""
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

func (b *mobileBusiness) loadSession(ctx context.Context, params mobileLoadParams, limit int) (reply mobileLoadReply, loadErr error) {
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
	b.attaching.SessionID = params.SessionID

	defer func() { b.attaching = v4MobileTarget{}; b.questionThrough = 0 }()
	var attached v4MobileAttached
	if err := b.call(ctx, "session.attach", v4MobileAttach{SessionID: params.SessionID, Cwd: row.Cwd}, &attached); err != nil {
		if !errors.Is(err, errMobileBackendRejected) && !errors.Is(err, errMobileBackendInvalidParams) {
			b.noticeErr = err
		}
		return mobileLoadReply{}, err
	}
	installed, preserved, provisional := false, false, false
	previousReleased := b.active != nil && b.active.SessionID == params.SessionID
	defer func() {
		if installed {
			return
		}
		if errors.Is(loadErr, errMobileBackendRead) {
			b.noticeErr = loadErr
		}
		if provisional || previousReleased && !preserved {
			b.active = nil
		}
		if previousReleased && !preserved {
			b.noticeErr = errMobileHistoryIncomplete
		}
		if !preserved && b.noticeErr == nil {
			if err := b.detach(ctx, params.SessionID); err != nil {
				b.noticeErr = err
			}
		}
		if !preserved {
			delete(b.defaults, params.SessionID)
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
	target := v4MobileTarget{SessionID: attached.SessionID, BranchID: attached.DefaultBranch.ID}
	b.holdDefault(params.SessionID, target.BranchID)
	b.attaching = target
	candidate := &mobileSubscription{v4MobileTarget: target, cwd: row.Cwd, endpointID: params.EndpointID, projectID: params.ProjectID}
	if b.active != nil && b.active.v4MobileTarget == target && b.active.cwd == candidate.cwd {
		candidate.permission = b.active.permission
		candidate.artifacts = b.active.artifacts
	}
	segments, order, _, err := b.branchSegments(ctx, target)
	if err != nil {
		return mobileLoadReply{}, err
	}
	if segments == nil {
		return mobileLoadReply{}, errMobileHistoryIncomplete
	}
	reply, cursor, err := b.historyPage(ctx, target, mobileHistoryCursor{segments: segments}, limit, candidate)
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
	if known, held := b.defaults[params.SessionID]; held && known != target.BranchID {
		if previousReleased {
			preserved, b.noticeErr = true, errMobileHistoryIncomplete
		}
		return mobileLoadReply{}, errMobileHistoryIncomplete
	}
	if b.active != nil && b.active.SessionID != params.SessionID {
		if err := b.detach(ctx, b.active.SessionID); err != nil {
			b.noticeErr = err
			return mobileLoadReply{}, err
		}
		delete(b.defaults, b.active.SessionID)
		previousReleased = true
	}
	if candidate.questions != nil {
		if err := b.reconcileAttachedQuestions(ctx, candidate); err != nil {
			return mobileLoadReply{}, err
		}
	}
	candidate.history, candidate.lastSequence, candidate.order = cursor, *cursor.through, order
	b.active, provisional = candidate, true
	b.drain()
	if b.noticeErr != nil {
		return mobileLoadReply{}, b.noticeErr
	}
	if current, held := b.currentDefault(params.SessionID); !held || current != target.BranchID {
		return mobileLoadReply{}, errMobileHistoryIncomplete
	}
	provisional, installed = false, true
	// The directory can change during attach or describe another branch. Initial
	// running state belongs to the established branch at the same head H.
	if reply.execution == "unknown" && summary.Execution != "idle" {
		reply.execution = "running"
	}
	if reply.execution == "unknown" {
		reply.execution = "idle"
	}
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
		reply.Checkpoint = b.historyTokens.seal(mobileHistoryPosition{v4MobileTarget: target, After: *cursor.through, Order: order})
	}
	if params.ReadAccess {
		reply.Source = "live_owner"
		if candidate.ended {
			reply.Source = "persisted"
		}
		reply.Access = &mobileReadAccess{Mode: "read_only", Reason: "access_unconfirmed"}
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
		(params.ProjectID != "" && params.ProjectID != active.projectID) ||
		!b.isCurrentTarget(active.v4MobileTarget) {
		return mobileLoadReply{}, errMobileHistoryCursor
	}
	reply, cursor, err := b.historyPage(ctx, active.v4MobileTarget, active.history, limit, nil)
	if err != nil {
		if b.isCurrentTarget(active.v4MobileTarget) {
			active.history = cursor
		}
		return mobileLoadReply{}, err
	}
	if !b.isCurrentTarget(active.v4MobileTarget) {
		return mobileLoadReply{}, errMobileHistoryCursor
	}
	active.history = cursor

	return reply, nil
}

func (b *mobileBusiness) detach(ctx context.Context, sessionID string) error {
	return b.call(ctx, "session.detach", struct {
		SessionID string `json:"sessionId"`
	}{sessionID}, &struct{}{})
}

func (b *mobileBusiness) bufferNotice(message mobileBackendMessage) error {
	var notice v4MobileNotice
	switch message.Method {
	case "session.event":
		var raw struct {
			v4MobileTarget
			Event productEvent `json:"event"`
		}
		if json.Unmarshal(message.Params, &raw) != nil || raw.SessionID == "" || raw.BranchID == "" {
			return errMobileHistoryIncomplete
		}
		if raw.Event.Type == "branch" && raw.Event.Name == "default" {
			var changed struct {
				Branch string `json:"branch"`
			}
			if json.Unmarshal(raw.Event.Data, &changed) != nil || changed.Branch == "" {
				return errMobileHistoryIncomplete
			}
			if raw.SessionID != b.attaching.SessionID && (b.active == nil || raw.SessionID != b.active.SessionID) {
				return nil
			}
			b.holdDefault(raw.SessionID, changed.Branch)
			return nil
		}
		if raw.SessionID == b.attaching.SessionID {
			if b.attaching.BranchID != "" && raw.BranchID != b.attaching.BranchID {
				return nil
			}
		} else if b.active == nil || raw.v4MobileTarget != b.active.v4MobileTarget {
			return nil
		}
		nested := raw.Event.Parent != ""
		if nested && !b.control(mobileQuestionCapability) {
			return nil
		}
		fact, err := raw.Event.fact()
		if err != nil {
			return err
		}
		if fact.Kind == "" {
			return nil
		}
		if nested && fact.Kind == "tool_results" && !b.hasQuestionBatch(raw.v4MobileTarget, fact) {
			if raw.v4MobileTarget == b.attaching {
				b.questionThrough = max(b.questionThrough, fact.Sequence)
			}
			return nil
		}
		notice = v4MobileNotice{v4MobileTarget: raw.v4MobileTarget, Fact: fact, questionOnly: nested}
	case "approval.request", "approval.resolved", "approval.cancelled":
		if !b.control(mobileApprovalCapability) {
			return nil
		}
		approval := v4MobileApprovalNotice{method: message.Method}
		if json.Unmarshal(message.Params, &approval) != nil || approval.SessionID == "" || approval.BranchID == "" || approval.RequestID == "" {
			return errMobileHistoryIncomplete
		}
		if approval.SessionID != b.attaching.SessionID && (b.active == nil || approval.SessionID != b.active.SessionID) {
			return nil
		}
		if message.Method == "approval.request" {
			if approval.Call.Name == "request_resource_access" {
				return nil
			}
			if approval.Call.Name == "" || len(approval.Call.Input) == 0 || approval.Call.Input[0] != '{' {
				return errMobileHistoryIncomplete
			}
			approval.Call.Name, approval.Call.Input = mobileOperation(approval.Call.Name, approval.Call.Input)
			approval.Decision = ""
		} else {
			approval.Call.Name, approval.Call.Input = "", nil
		}
		notice = v4MobileNotice{v4MobileTarget: approval.v4MobileTarget, approval: &approval}
	default:
		return nil
	}
	b.noticeBytes += len(notice.SessionID) + len(notice.BranchID)
	if a := notice.approval; a != nil {
		b.noticeBytes += len(a.method) + len(a.RequestID) + len(a.Decision) + len(a.Call.Name) + len(a.Call.Input)
	} else {
		b.noticeBytes += notice.Fact.retainedBytes()
	}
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
	if !b.isCurrentTarget(active.v4MobileTarget) {
		return errMobileHistoryIncomplete
	}
	if b.input != nil && slices.ContainsFunc(b.notices, func(notice v4MobileNotice) bool {
		if notice.v4MobileTarget != active.v4MobileTarget {
			return false
		}
		event := notice.Fact
		switch event.Kind {
		case "user":
			return active.clientIDs[mobileMessageID(active.v4MobileTarget, "user", event.ID)] == ""
		case "input_consumed":
			return active.steers[event.InputID] && active.clientIDs[mobileMessageID(active.v4MobileTarget, "user", event.InputID)] == ""
		}
		return false
	}) {
		lookup, cancel := context.WithTimeout(ctx, mobileBusinessWait)
		active.clientIDs = b.inputIDs(lookup, active.v4MobileTarget)
		cancel()
		if b.noticeErr != nil {
			return b.noticeErr
		}
		if !b.isCurrentTarget(active.v4MobileTarget) {
			return errMobileHistoryIncomplete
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
		if event.Kind == "input_removed" {
			if active.history.removed == nil {
				active.history.removed = map[string]bool{}
			}
			active.history.removed[active.BranchID+"\x00"+event.InputID] = true
			id := mobileMessageID(active.v4MobileTarget, "user", event.InputID)
			active.history.older = slices.DeleteFunc(active.history.older, func(m mobileMessage) bool { return m.ID == id })
			if len(active.history.segments) != 0 && active.history.segments[0].target.BranchID == active.BranchID {
				active.history.partial = slices.DeleteFunc(active.history.partial, func(f v4MobileFact) bool { return f.Kind == "user" && f.ID == event.InputID })
			}
		}
		steer := active.trackSteer(event)
		if event.Kind == "input_consumed" {
			if !steer || !b.control(mobileSteerCapability) {
				active.lastID, active.lastSequence = event.ID, event.Sequence
				continue
			}
			event.Kind = "steer_inserted"
		}
		if err := active.toolFacts(event, send, false); err != nil {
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
		message, err := event.user(active.order, active.v4MobileTarget)
		if err == nil {
			message, _, err = fitMobileRow(message)
		}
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
