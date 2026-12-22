package main

import (
	"context"
	"encoding/json"
	"path"
	"strconv"
	"strings"
	"unicode"
)

type productEvent struct {
	ID       string          `json:"id"`
	Sequence uint64          `json:"sequence"`
	Created  *uint64         `json:"create_at"`
	Parent   string          `json:"parent_call_id"`
	Type     string          `json:"type"`
	Name     string          `json:"name"`
	Data     json.RawMessage `json:"data"`
}

type productData struct {
	User *struct {
		Content []v4TranscriptPart `json:"content"`
	} `json:"user"`
	Mode        string         `json:"mode"`
	InputID     string         `json:"input_id"`
	RequestID   string         `json:"request_id"`
	TurnID      string         `json:"turn_id"`
	CallID      string         `json:"call_id"`
	CallEventID string         `json:"call_event_id"`
	Delta       string         `json:"delta"`
	Calls       []v4MobileCall `json:"calls"`
	Call        v4MobileCall   `json:"call"`
	Results     []struct {
		CallID string        `json:"call_id"`
		Result productResult `json:"result"`
	} `json:"results"`
	Result productResult `json:"result"`
}

type productResult struct {
	IsError    *bool             `json:"isError"`
	Structured json.RawMessage   `json:"structuredContent"`
	Blobs      []json.RawMessage `json:"blobRefs"`
}

type mobileResultFields struct {
	Type     string  `json:"type"`
	Preview  string  `json:"preview"`
	ExitCode *int64  `json:"exitCode"`
	Kind     string  `json:"kind"`
	Size     *uint64 `json:"size"`
	Path     string  `json:"path"`
	Diff     string  `json:"diff"`
	answer   json.RawMessage
	summary  string
}

func (r productResult) pending(id string) v4MobileToolResult {
	var fields mobileResultFields
	if json.Unmarshal(r.Structured, &fields) != nil {
		fields = mobileResultFields{}
	}
	if fields.Type != "finished" {
		fields.Type = ""
	}
	if fields.Kind != "text" {
		fields.Kind = ""
	}
	if len(r.Blobs) > 0 || len(fields.Preview) > 8192 || !mobileDetail(fields.Preview) {
		fields.Preview = ""
	}
	fields.Path = mobileFileName(fields.Path)
	if len(fields.Diff) > 16384 || !mobileDetail(fields.Diff) {
		fields.Diff = ""
	}
	var answer struct {
		Answers  []v4MobileQuestionAnswer `json:"answers"`
		Declined *bool                    `json:"declined"`
	}
	if len(r.Structured) <= mobileReplyBytes && readMobileParams(r.Structured, &answer) == nil && answer.Declined != nil && answer.Answers != nil && *answer.Declined == (len(answer.Answers) == 0) {
		summary := mobileAnswerSummary(answer.Answers)
		if *answer.Declined {
			summary = "User declined to answer. Proceed without these answers."
		}
		if mobileDetail(summary) {
			fields.summary = summary
			fields.answer, _ = json.Marshal(answer)
		}
	}
	return v4MobileToolResult{CallID: id, IsError: r.IsError, fields: &fields}
}

func (r v4MobileToolResult) retainedBytes() int {
	n := len(r.CallID) + len(r.Content) + len(r.Structured) + 128
	if f := r.fields; f != nil {
		n += len(f.Preview) + len(f.Path) + len(f.Diff) + len(f.answer) + len(f.summary)
	}
	return n
}

func (f v4MobileFact) retainedBytes() int {
	n := 256 + len(f.ID) + len(f.InputID) + len(f.RequestID) + len(f.Delta) + len(f.TurnID) + len(f.CallID) + len(f.CallEventID)
	for _, block := range f.Content {
		n += len(block.Text) + len(block.Name) + 32
	}
	for _, call := range f.Calls {
		n += len(call.ID) + len(call.Input) + len(call.Name) + 48
	}
	for _, result := range f.Results {
		n += result.retainedBytes()
	}
	if f.ToolResult != nil {
		n += f.ToolResult.retainedBytes()
	}
	return n
}

func (e productEvent) fact() (v4MobileFact, error) {
	var empty v4MobileFact
	if e.Parent != "" && (e.Type != "step" || e.Name != "tool-call" && e.Name != "tool-result") {
		return empty, nil
	}
	kind := e.Type + "/" + e.Name
	switch kind {
	case "input/message", "input/consumed", "input/deleted", "step/text", "step/thinking", "turn/start", "turn/end", "step/tool-use", "step/tool-call", "step/tool-start", "step/tool-completed", "step/tool-result":
	default:
		return empty, nil
	}
	var d productData
	if err := json.Unmarshal(e.Data, &d); err != nil {
		return empty, err
	}
	f := v4MobileFact{ID: e.ID, Sequence: e.Sequence, Created: e.Created, RequestID: d.RequestID, TurnID: d.TurnID, CallID: d.CallID, CallEventID: d.CallEventID}
	if !f.valid() {
		return empty, errMobileHistoryIncomplete
	}
	switch kind {
	case "input/message":
		if d.User == nil {
			return empty, nil
		}
		f.Kind = "user"
		f.steer = d.Mode == "steer"
		for i, p := range d.User.Content {
			part := v4TranscriptPart{Type: p.Type}
			switch p.Type {
			case "text":
				if p.Text == "" || i > 0 && mobileRuntimeContext(p.Text) {
					continue
				}
				part.Text = p.Text
			case "attachment":
				part.Name = mobileFileName(p.Name)
			case "image":
			default:
				return empty, errMobileHistoryIncomplete
			}
			f.Content = append(f.Content, part)
		}
		if len(f.Content) == 0 {
			return empty, nil
		}
	case "input/consumed":
		f.Kind = "input_consumed"
		if d.InputID == "" {
			return empty, errMobileHistoryIncomplete
		}
		f.InputID = d.InputID
	case "input/deleted":
		f.Kind = "input_removed"
		if d.InputID == "" {
			return empty, errMobileHistoryIncomplete
		}
		f.InputID = d.InputID
	case "step/text", "step/thinking":
		f.Kind = e.Name
		f.Delta = d.Delta
	case "turn/start", "turn/end":
		f.Kind = "turn_" + e.Name
	case "step/tool-use", "step/tool-call":
		f.Kind = "tool_calls"
		f.Dispatched = e.Name == "tool-call"
		if !f.Dispatched {
			d.Calls = []v4MobileCall{d.Call}
		}
		for _, c := range d.Calls {
			if c.Name != mobileQuestionTool || new(mobileQuestionState).add(v4MobileTarget{}, e.ID, d.RequestID, c) != nil {
				if e.Parent != "" {
					continue
				}
				c.Name, c.Input = mobileOperation(c.Name, c.Input)
			}
			f.Calls = append(f.Calls, c)
		}
		if e.Parent != "" && len(f.Calls) == 0 {
			return empty, nil
		}
	case "step/tool-start":
		f.Kind = "tool_start"
	case "step/tool-completed":
		f.Kind = "tool_completed"
		r := d.Result.pending(d.CallID)
		f.ToolResult = &r
	case "step/tool-result":
		f.Kind = "tool_results"
		if e.Parent != "" {
			if f.CallEventID == "" || f.RequestID == "" {
				return empty, nil
			}
			break
		}
		for _, r := range d.Results {
			f.Results = append(f.Results, r.Result.pending(r.CallID))
		}
	}
	return f, nil
}

func (b *mobileBusiness) readHistory(ctx context.Context, req v4MobileHistoryParams, p *v4MobilePage) error {
	if err := b.call(ctx, "session.history", req, p); err != nil {
		return err
	}
	if p.Events == nil || p.Through == nil || p.NextAfter == nil || p.Done == nil {
		return errMobileHistoryIncomplete
	}
	if *p.NextAfter > *p.Through || req.Through != nil && *req.Through != *p.Through {
		return errMobileHistoryIncomplete
	}
	if req.After != nil {
		if p.NextBefore != nil || *p.NextAfter < *req.After || *p.Done != (*p.NextAfter == *p.Through) || !*p.Done && *p.NextAfter == *req.After {
			return errMobileHistoryIncomplete
		}
	} else if (!*p.Done && p.NextBefore == nil) || p.NextBefore != nil && (*p.NextBefore == 0 || *p.NextBefore > *p.Through || req.Before != nil && *p.NextBefore >= *req.Before) {
		return errMobileHistoryIncomplete
	}
	p.Items = make([]v4MobileFact, 0, len(p.Events))
	var previous uint64
	if req.After != nil {
		previous = *req.After
	}
	for _, e := range p.Events {
		if e.Sequence <= previous || e.Sequence > *p.NextAfter || req.Before != nil && e.Sequence >= *req.Before || p.NextBefore != nil && e.Sequence < *p.NextBefore {
			return errMobileHistoryIncomplete
		}
		previous = e.Sequence
		if e.Parent != "" {
			continue
		}
		if e.Type == "branch" && e.Name == "end" {
			p.ended = true
			continue
		}
		f, err := e.fact()
		if err != nil {
			return err
		}
		if f.Kind != "" && !(req.After != nil && f.Kind == "input_consumed") {
			p.Items = append(p.Items, f)
		}
	}
	p.Events = nil
	return nil
}

func (a *mobileSubscription) trackSteer(f v4MobileFact) bool {
	if f.steer {
		if a.steers == nil {
			a.steers = make(map[string]bool)
		}
		a.steers[f.ID] = true
	}
	if f.Kind == "input_consumed" || f.Kind == "input_removed" {
		found := a.steers[f.InputID]
		delete(a.steers, f.InputID)
		return found
	}
	return false
}

func mobileRuntimeContext(text string) bool {
	if !strings.HasPrefix(text, "<dim-") {
		return false
	}
	end := strings.IndexFunc(text, func(r rune) bool { return r == '>' || unicode.IsSpace(r) })
	if end < 0 {
		return false
	}
	switch text[1:end] {
	case "dim-agent-approval", "dim-agent-approval-ended", "dim-agent-message", "dim-agent-report",
		"dim-branch-ended", "dim-branch-idle", "dim-branch-line", "dim-branch-lines", "dim-branch-message", "dim-branch-parent",
		"dim-digest", "dim-event", "dim-event-guide", "dim-goal", "dim-hooks", "dim-notification", "dim-rule", "dim-scheduler",
		"dim-shell-input", "dim-skill", "dim-state", "dim-summary", "dim-thread", "dim-workflow":
		return true
	}
	return false
}

func mobileDetail(text string) bool {
	if strings.ContainsAny(text, "\x00\\") || strings.Contains(text, ":/") {
		return false
	}
	for _, word := range strings.FieldsFunc(strings.ToLower(text), func(c rune) bool { return unicode.IsSpace(c) || strings.ContainsRune("\"'`=()[]{}<>,;|", c) }) {
		word = strings.TrimLeft(word, "+-")
		if strings.HasPrefix(word, "/") {
			return false
		}
		for _, prefix := range []string{"file:", "blob:", "resource:", "img:"} {
			if strings.HasPrefix(word, prefix) {
				return false
			}
		}
		for _, key := range []string{"token", "password", "secret", "api_key", "apikey", "authorization"} {
			if strings.Contains(word, key) {
				return false
			}
		}
	}
	return true
}

func mobileLabel(name string) bool {
	if name == "" || len(name) > 255 || strings.ContainsAny(name, "/\\:=\x00\r\n") {
		return false
	}
	return !strings.ContainsAny(name, " \t") || mobileDetail(name)
}

func mobileFileName(name string) string {
	base := path.Base(strings.ReplaceAll(name, "\\", "/"))
	if base == "." || base == ".." || !mobileLabel(base) {
		return ""
	}
	return strings.Clone(base)
}

func mobileOperation(name string, input json.RawMessage) (string, json.RawMessage) {
	if name == mobileQuestionTool || !mobileLabel(name) {
		name = "tool"
	}
	var raw struct {
		Path  string `json:"path"`
		Title string `json:"title"`
	}
	var out struct {
		Path  string `json:"path,omitempty"`
		Title string `json:"title,omitempty"`
	}
	if json.Unmarshal(input, &raw) == nil {
		switch name {
		case "read", "write", "edit", "glob", "grep":
			out.Path = mobileFileName(raw.Path)
		case "exec":
			if len(raw.Title) <= 256 && mobileDetail(raw.Title) {
				out.Title = raw.Title
			}
		}
	}
	data, _ := json.Marshal(out)
	return name, data
}

func (r *v4MobileToolResult) summarize(name string) {
	fields := r.fields
	if fields == nil {
		return
	}
	r.fields = nil
	text := "Additional tool output is available on the host."
	switch name {
	case "exec":
		if fields.Type == "finished" {
			if fields.ExitCode != nil {
				text = "Exit code: " + strconv.FormatInt(*fields.ExitCode, 10)
				r.Structured, _ = json.Marshal(struct {
					ExitCode int64 `json:"exitCode"`
				}{*fields.ExitCode})
			}
			if fields.Preview != "" {
				text = fields.Preview
			}
		}
	case "read":
		if fields.Kind == "text" && fields.Size != nil {
			r.Structured, _ = json.Marshal(struct {
				Kind string `json:"kind"`
				Size uint64 `json:"size"`
			}{"text", *fields.Size})
		}
	case "edit", "write":
		if base := fields.Path; base != "" {
			diff := ""
			if name == "edit" {
				diff = fields.Diff
				if diff != "" {
					text = diff
				}
			}
			r.Structured, _ = json.Marshal(struct {
				Path string `json:"path"`
				Diff string `json:"diff,omitempty"`
			}{base, diff})
		}
	case mobileQuestionTool:
		if fields.answer != nil {
			text = fields.summary
			r.Structured = fields.answer
		}
	}
	r.Content, _ = json.Marshal(text)
}
