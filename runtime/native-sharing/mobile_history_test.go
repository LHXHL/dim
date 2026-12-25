package main

import (
	"encoding/json"
	"fmt"
	"io"
	"net"
	"path/filepath"
	"strings"
	"testing"
)

func TestMobileConversationHistoryAndSubscription(t *testing.T) {
	conn, native := net.Pipe()
	t.Cleanup(func() { conn.Close(); native.Close() })
	frames := make(chan mobileBackendMessage, 6)
	business := mobileBusiness{reader: frames, writer: json.NewEncoder(conn), closer: conn, mobileRead: true, controls: []string{mobileApprovalCapability}}
	store := newMobileInputStore(t.TempDir(), accountTicket{Generation: "fixture"})
	business.input = &store
	business.directory.call = business.call
	workspace := filepath.Join(t.TempDir(), "project")
	go func() {
		input := json.NewDecoder(native)
		historyCalls := 0
		for {
			var request struct {
				ID     uint64          `json:"id"`
				Method string          `json:"method"`
				Params json.RawMessage `json:"params"`
			}
			if input.Decode(&request) != nil {
				return
			}
			var result string
			var failure json.RawMessage
			replayApprovals := false
			switch request.Method {
			case "session.catalog":
				var params v4CatalogParams
				if err := json.Unmarshal(request.Params, &params); err != nil || len(params.SessionIDs) != 1 {
					t.Errorf("catalog request is missing unique session: %s", request.Params)
					return
				}
				result = fmt.Sprintf(`{"sessions":[{"sessionId":%q,"cwd":%q,"title":"Example","createdAt":1720000000000,"updatedAt":1720000000000,"closed":false,"running":false,"pendingApprovalCount":0,"pendingQuestionCount":0}]}`, params.SessionIDs[0], workspace)
			case "session.attach":
				var params v4MobileAttach
				if err := json.Unmarshal(request.Params, &params); err != nil || params.Cwd != workspace {
					t.Errorf("invalid attach: %s", request.Params)
					return
				}
				if params.SessionID == "rejected" {
					failure = json.RawMessage(`{"code":-32602,"message":"PRIVATE owner attach error"}`)
				} else if params.SessionID == "unknown-attach" {
					result = `{"sessionId":"another-session"}`
				} else {
					replayApprovals = params.SessionID == "a"
					result = fmt.Sprintf(`{"sessionId":%q,"cwd":%q,"defaultBranch":{"branchId":"selected","sequence":20}}`, params.SessionID, workspace)
				}
			case "session.branches":
				result = `{"branches":[{"branchId":"selected"}],"defaultBranchId":"selected"}`
			case "session.history":
				historyCalls++
				var params v4MobileHistoryParams
				if err := json.Unmarshal(request.Params, &params); err != nil || params.LatestTurn != (params.Before == nil) || params.BranchID != "selected" {
					t.Errorf("history lost its selected branch: %s", request.Params)
					return
				}
				switch historyCalls {
				case 1:
					if params.Before != nil || params.Through != nil {
						t.Errorf("initial read pinned a head before attach: %s", request.Params)
					}
					frames <- mobileBackendMessage{Method: "approval.cancelled", Params: json.RawMessage(`{"sessionId":"a","branchId":"selected","requestId":"same"}`)}
					// 22 is already in the initial history, 23 must follow the reply.
					frames <- mobileBackendMessage{Method: "session.event", Params: json.RawMessage(`{"sessionId":"a","branchId":"selected","event":{"id":"text-2","sequence":22,"create_at":1720000000000,"type":"step","name":"text","data":{"delta":"world","request_id":"new"}}}`)}
					frames <- mobileBackendMessage{Method: "session.event", Params: json.RawMessage(`{"sessionId":"a","branchId":"sibling","event":{"id":"sibling","sequence":90,"create_at":1720000000000,"type":"step","name":"text","data":{"delta":"private sibling","request_id":"new"}}}`)}
					frames <- mobileBackendMessage{Method: "session.event", Params: json.RawMessage(`{"sessionId":"a","branchId":"selected","event":{"id":"text-3","sequence":23,"create_at":1720000000001,"type":"step","name":"text","data":{"delta":"!","request_id":"new"}}}`)}
					result = `{"through":22,"nextAfter":22,"nextBefore":18,"done":true,"events":[{"id":"removed","sequence":18,"create_at":1720000000000,"type":"input","name":"deleted","data":{"input_id":"old-removed"}},{"id":"new-user","sequence":19,"create_at":1720000000000,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":"new question"}]}}},{"id":"new-turn","sequence":20,"create_at":1720000000000,"type":"turn","name":"start","data":{"turn_id":"new-turn"}},{"id":"text-1","sequence":21,"create_at":1720000000000,"type":"step","name":"text","data":{"request_id":"new","delta":"hello "}},{"id":"text-2","sequence":22,"create_at":1720000000000,"type":"step","name":"text","data":{"request_id":"new","delta":"world"}}]}`
				case 2:
					if params.Before == nil || *params.Before != 18 || params.Through == nil || *params.Through != 22 {
						t.Errorf("history continuation changed H or its exclusive cursor: %s", request.Params)
					}
					result = `{"through":22,"nextAfter":13,"nextBefore":10,"done":true,"events":[{"id":"old-user","sequence":10,"create_at":1720000000000,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":"old question"},{"type":"image"},{"type":"attachment","name":"notes.md"}]}}},{"id":"old-turn","sequence":11,"create_at":1720000000000,"type":"turn","name":"start","data":{"turn_id":"old-turn"}},{"id":"old-text","sequence":12,"create_at":1720000000000,"type":"step","name":"text","data":{"request_id":"old","delta":"old answer"}},{"id":"old-removed","sequence":13,"create_at":1720000000000,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":"withdrawn"}]}}}]}`
				case 3:
					if params.SessionID != "b" || params.Through != nil {
						t.Errorf("a second session reused old history: %s", request.Params)
					}
					frames <- mobileBackendMessage{Method: "session.event", Params: json.RawMessage(`{"sessionId":"a","branchId":"selected","event":{"id":"stale","sequence":24,"create_at":1720000000001,"type":"step","name":"text","data":{"delta":"stale","request_id":"new"}}}`)}
					result = `{"events":[{"id":"end","sequence":20,"type":"branch","name":"end","data":{}}],"through":20,"nextAfter":20,"done":true}`
				default:
					t.Errorf("unexpected history backend call: %s", request.Params)
					return
				}
			case "session.detach":
				if string(request.Params) != `{"sessionId":"a"}` {
					t.Errorf("switching detached the wrong Session: %s", request.Params)
				}
				result = `{}`
			default:
				t.Errorf("unexpected native request: %s", request.Method)
				return
			}
			id := request.ID
			select {
			case frames <- mobileBackendMessage{ID: &id, Result: json.RawMessage(result), Error: failure}:
			case <-t.Context().Done():
				return
			}
			if replayApprovals {
				for _, frame := range []mobileBackendMessage{
					{Method: "approval.request", Params: json.RawMessage(`{"sessionId":"a","branchId":"selected","requestId":"grant","call":{"name":"request_resource_access","input":{}}}`)},
					{Method: "approval.request", Params: json.RawMessage(`{"sessionId":"a","branchId":"selected","requestId":"settled","call":{"name":"exec","input":{}}}`)},
					{Method: "approval.resolved", Params: json.RawMessage(`{"sessionId":"a","branchId":"selected","requestId":"settled"}`)},
					{Method: "approval.request", Params: json.RawMessage(`{"sessionId":"a","branchId":"selected","requestId":"same","call":{"name":"first","input":{}}}`)},
					{Method: "approval.request", Params: json.RawMessage(`{"sessionId":"a","branchId":"child","requestId":"same","call":{"name":"write","input":{"path":"/private/notes.txt","content":"` + strings.Repeat("x", mobileHistoryBytes) + `"}}}`)},
				} {
					select {
					case frames <- frame:
					case <-t.Context().Done():
						return
					}
				}
			}
		}
	}()

	request := func(method, params string) mobileResponse {
		t.Helper()
		return business.respond(t.Context(), mobileRequest{Version: "2.0", ID: json.RawMessage(`1`), Method: method, Params: json.RawMessage(params)})
	}
	load := request("session.load", `{"sessionId":"a","endpointId":"endpoint","projectId":"project","limit":1,"readAccess":true,"includeTarget":true}`)
	window, ok := load.Result.(mobileLoadReply)
	if !ok || load.Error != nil || window.Session.ID != "a" || window.Session.Execution != "waiting_permission" || !window.Session.PendingInteraction || window.BranchID != "selected" ||
		window.Source != "live_owner" || window.Access == nil || len(window.Messages) != 1 || *window.Messages[0].Parts[0].Text != "hello world" || window.BeforeMessageID != window.Messages[0].ID {
		t.Fatalf("invalid initial result: %#v", load)
	}
	if business.noticeBytes > 4096 || len(business.notices) == 0 || business.notices[0].approval == nil || string(business.notices[0].approval.Call.Input) != `{"path":"notes.txt"}` {
		t.Fatalf("approval replay retained raw fields or lost the operation summary: %d bytes", business.noticeBytes)
	}
	var notices []mobileNotification
	send := func(notice mobileNotification) error { notices = append(notices, notice); return nil }
	if err := business.flushNotices(t.Context(), send); err != nil || len(notices) != 2 ||
		notices[0].Method != "event/permission:requested" || notices[1].Method != "event/text:delta" {
		t.Fatalf("attachment replayed a settled approval, omitted a pending approval, or reordered history: %+v, %v", notices, err)
	}
	if _, ok := business.active.approvals[`["a","child","approval","same"]`]; !ok || len(business.active.approvals) != 1 {
		t.Fatalf("approval replay lost the original branch: %+v", business.active.approvals)
	}
	delta := notices[1].Params.(mobileDeltaNotice)
	if delta.Delta != "!" || delta.MessageID != window.Messages[0].ID {
		t.Fatalf("live handoff lost assistant message identity: %+v", delta)
	}
	if response := request("session.messages.load_older", `{"sessionId":"b","beforeMessageId":"other"}`); response.Error == nil {
		t.Fatal("a different target used the cursor")
	}
	older := request("session.messages.load_older", fmt.Sprintf(`{"sessionId":"a","beforeMessageId":%q,"limit":8}`, window.BeforeMessageID))
	olderResult, ok := older.Result.(mobileLoadReply)
	if !ok || older.Error != nil || olderResult.HasMore || len(olderResult.Messages) != 3 ||
		len(olderResult.Messages[0].Parts) != 3 || *olderResult.Messages[0].Parts[0].Text != "old question" ||
		*olderResult.Messages[0].Parts[1].Text != "[Image attachment]" || *olderResult.Messages[0].Parts[2].Text != "[Attachment: notes.md]" ||
		*olderResult.Messages[2].Parts[0].Text != "new question" {
		t.Fatalf("incomplete or incorrectly ordered older page: %#v", older)
	}
	second := request("session.load", `{"sessionId":"b","readAccess":true}`)
	wire, err := json.Marshal(second)
	if err != nil || second.Error != nil || !strings.Contains(string(wire), `"historySource":"persisted"`) || (!strings.Contains(string(wire), `"messages":[]`) || !strings.Contains(string(wire), `"executionStatus":"idle"`)) || strings.Contains(string(wire), workspace) {
		t.Fatalf("invalid empty history: %s, %v", wire, err)
	}
	if err := business.flushNotices(t.Context(), send); err != nil || len(notices) != 2 {
		t.Fatalf("old subscription survived newer load: %+v, %v", notices, err)
	}
	known := request("session.load", `{"sessionId":"rejected"}`)
	if known.Error == nil || strings.Contains(known.Error.Message, "PRIVATE") || business.active.SessionID != "b" || business.flushNotices(t.Context(), send) != nil {
		t.Fatalf("an explicit owner rejection disrupted the active subscription or leaked owner data: %+v", known)
	}
	unknown := request("session.load", `{"sessionId":"unknown-attach"}`)
	if unknown.Error == nil || business.flushNotices(t.Context(), send) == nil {
		t.Fatalf("an unconfirmed attach left the old subscription usable: %+v", unknown)
	}
}

func TestMobileConversationToolsKeepTheSameCallAcrossHistoryAndLive(t *testing.T) {
	target := v4MobileTarget{SessionID: "session", BranchID: "branch"}
	created := uint64(1720000000000)
	raw := func(what string) json.RawMessage { return json.RawMessage(what) }
	call := v4MobileCall{ID: "call", Name: "read", Input: raw(`{"path":"notes.md"}`)}
	textResult := productResult{Structured: raw(`{"kind":"text","size":28}`)}.pending("call")
	facts := []v4MobileFact{
		{ID: "turn", Sequence: 1, Created: &created, Kind: "turn_start", TurnID: "turn"},
		{ID: "plan", Sequence: 2, Created: &created, Kind: "tool_calls", RequestID: "request", Calls: []v4MobileCall{call}},
		{ID: "dispatch", Sequence: 3, Created: &created, Kind: "tool_calls", RequestID: "request", Calls: []v4MobileCall{call}, Dispatched: true},
		{ID: "start", Sequence: 4, Created: &created, Kind: "tool_start", RequestID: "request", CallEventID: "dispatch", CallID: "call"},
		{ID: "completion", Sequence: 5, Created: &created, Kind: "tool_completed", RequestID: "request", CallEventID: "dispatch", ToolResult: &textResult},
		{ID: "batch", Sequence: 6, Created: &created, Kind: "tool_results", RequestID: "request", CallEventID: "dispatch", Results: []v4MobileToolResult{textResult}},
	}
	rows, err := mobileHistoryRows(target, facts, 0)
	if err != nil || len(rows) != 2 || rows[0].Role != "assistant" || len(rows[0].Parts) != 1 || rows[0].Parts[0].Name != "read" || string(rows[0].Parts[0].Input) != `{"path":"notes.md"}` || rows[1].Role != "tool_result" {
		t.Fatalf("tool history is incomplete or contains duplicate calls: %+v, %v", rows, err)
	}
	toolID := rows[0].Parts[0].CallID
	if part := rows[1].Parts[0]; toolID == "" || part.ToolUseID != toolID || string(part.Structured) != `{"kind":"text","size":28}` || string(part.Content) != `"Additional tool output is available on the host."` {
		t.Fatalf("tool result lost identity or structured output: %+v", part)
	}
	h := uint64(3)
	business := mobileBusiness{active: &mobileSubscription{v4MobileTarget: target, history: mobileHistoryCursor{through: &h}, lastSequence: h}}
	for _, fact := range facts[:3] {
		if err := business.active.toolFacts(fact, nil, false); err != nil {
			t.Fatal(err)
		}
	}
	for _, fact := range facts[3:] {
		business.notices = append(business.notices, v4MobileNotice{v4MobileTarget: target, Fact: fact})
	}
	var notices []mobileNotification
	if err := business.flushNotices(t.Context(), func(n mobileNotification) error { notices = append(notices, n); return nil }); err != nil || len(notices) != 2 ||
		notices[0].Method != "event/tool:started" || notices[1].Method != "event/tool:completed" {
		t.Fatalf("wrong real start/terminal handoff: %+v, %v", notices, err)
	}
	if start, end := notices[0].Params.(mobileToolNotice), notices[1].Params.(mobileToolNotice); start.CallID != toolID || end.CallID != toolID || start.Input != `{"path":"notes.md"}` || end.Result != "Additional tool output is available on the host." {
		t.Fatalf("live tool identity or payload differs from history: %+v, %+v", start, end)
	}
	for _, tc := range []struct {
		name, metadata, want string
	}{
		{"exec", `{"exitCode":0}`, "Exit code: 0"},
		{"exec", `{"exitCode":1}`, "Exit code: 1"},
		{"edit", `{"path":"notes.md","diff":"-old\n+new"}`, "-old\n+new"},
		{"read", `{"kind":"text","size":28}`, "Additional tool output is available on the host."},
	} {
		metadata := tc.metadata
		if tc.name == "exec" {
			metadata = `{"type":"finished",` + metadata[1:]
		}
		settled := v4MobileFact{ID: "other", Sequence: 7, Created: &created, Kind: "tool_results", RequestID: "request", CallEventID: "dispatch", Results: []v4MobileToolResult{productResult{Structured: raw(metadata)}.pending("call")}}
		dispatch := facts[2]
		dispatch.Calls = []v4MobileCall{{ID: "call", Name: tc.name, Input: raw("{}")}}
		projected, err := mobileHistoryRows(target, []v4MobileFact{dispatch, settled}, 0)
		want, _ := json.Marshal(tc.want)
		if err != nil || len(projected) != 2 || string(projected[1].Parts[0].Content) != string(want) || string(projected[1].Parts[0].Structured) != tc.metadata {
			t.Fatalf("incorrect history for %s: %+v, %v", tc.name, projected, err)
		}
		active := mobileSubscription{v4MobileTarget: target}
		if err := active.toolFacts(dispatch, nil, false); err != nil {
			t.Fatal(err)
		}
		if err := active.toolFacts(facts[3], nil, false); err != nil {
			t.Fatal(err)
		}
		var completed []mobileToolNotice
		if err := active.toolFacts(settled, func(n mobileNotification) error {
			completed = append(completed, n.Params.(mobileToolNotice))
			return nil
		}, false); err != nil || len(completed) != 1 || completed[0].Result != tc.want {
			t.Fatalf("incorrect live result for %s: %+v, %v", tc.name, completed, err)
		}
	}
	if rows, err := mobileHistoryRows(target, append(facts, v4MobileFact{Kind: "incomplete"}), 0); err == nil || rows != nil {
		t.Fatalf("an unrepresentable native result yielded a successful partial page: %+v, %v", rows, err)
	}
}

func TestMobileToolFieldsRequireTheOriginalDispatch(t *testing.T) {
	target := v4MobileTarget{"s", "main"}
	for _, tc := range []struct{ name, tool, batch, fields, want string }{
		{"unknown", "other", "batch", `{"type":"finished","preview":"PRIVATE","exitCode":0}`, ""},
		{"mismatched", "exec", "unrelated", `{"type":"finished","preview":"PRIVATE","exitCode":0}`, ""},
		{"command", "exec", "batch", `{"type":"finished","preview":"build succeeded","exitCode":0,"extra":"PRIVATE"}`, "build succeeded"},
		{"credential", "exec", "batch", `{"type":"finished","preview":"TOKEN=PRIVATE","exitCode":1}`, "Exit code: 1"},
		{"diff", "edit", "batch", `{"path":"/PRIVATE/project/notes.txt","diff":"-old\n+new","extra":"PRIVATE"}`, "-old\n+new"},
		{"host path", "edit", "batch", `{"path":"/PRIVATE/project/notes.txt","diff":"+ /PRIVATE/notes.txt"}`, ""},
		{"bad question", "ask_user", "batch", `{"answers":[{"questionId":"1","selected":["PRIVATE"]}],"declined":false}`, ""},
	} {
		t.Run(tc.name, func(t *testing.T) {
			wire := fmt.Sprintf(`[
 {"id":"batch","sequence":1,"create_at":1,"type":"step","name":"tool-call","data":{"request_id":"req","turn_id":"t","calls":[{"id":"c","name":%q,"input":{"path":"/PRIVATE/notes.txt","command":"PRIVATE","content":"PRIVATE","title":"file:/PRIVATE"}}]}},
 {"id":"result","sequence":2,"create_at":2,"type":"step","name":"tool-result","data":{"request_id":"req","turn_id":"t","call_event_id":%q,"results":[{"call_id":"c","result":{"content":"PRIVATE","structuredContent":%s}}]}}
 ]`, tc.tool, tc.batch, tc.fields)
			var events []productEvent
			if err := json.Unmarshal([]byte(wire), &events); err != nil {
				t.Fatal(err)
			}
			var facts []v4MobileFact
			for _, e := range events {
				f, err := e.fact()
				if err != nil {
					t.Fatal(err)
				}
				facts = append(facts, f)
			}
			rows, err := mobileHistoryRows(target, facts, 0)
			if err != nil || len(rows) != 2 {
				t.Fatalf("history: %+v %v", rows, err)
			}
			payload, err := json.Marshal(rows)
			if err != nil || strings.Contains(string(payload), "PRIVATE") {
				t.Fatalf("unexpected tool detail: %s", payload)
			}
			want := tc.want
			if want == "" {
				want = "Additional tool output is available on the host."
			}
			var text string
			if json.Unmarshal(rows[1].Parts[0].Content, &text) != nil || text != want {
				t.Fatalf("got %q, want %q", text, want)
			}
		})
	}
}

func TestMobileHistoryRowFrameBoundary(t *testing.T) {
	for _, n := range []int{mobileReplyBytes - 1, mobileReplyBytes, mobileReplyBytes + 1} {
		text := ""
		row := mobileMessage{ID: "a", Parts: []mobilePart{{Type: "text", Text: &text}}}
		encoded, err := json.Marshal(row)
		if err != nil {
			t.Fatal(err)
		}
		text = strings.Repeat("a", n-len(encoded))
		b := mobileBusiness{}
		reply, _, err := b.historyPage(t.Context(), v4MobileTarget{}, mobileHistoryCursor{done: true, older: []mobileMessage{row}}, 80, nil)
		if err != nil || len(reply.Messages) != 1 {
			t.Fatalf("row of %d bytes: %v", n, err)
		}
		fitted := reply.Messages[0]
		if wire, err := json.Marshal(fitted); err != nil || len(wire)+1 > mobileReplyBytes {
			t.Fatalf("row of %d bytes was not bounded: %d", n, len(wire))
		}
		if n >= mobileReplyBytes && !strings.Contains(testMobileRowText(fitted), "[Message truncated; full content is available on the host.]") {
			t.Fatalf("row of %d bytes carries no truncation notice", n)
		}
	}
}

func TestMobileProjectedEventBudget(t *testing.T) {
	target := v4MobileTarget{"s", "b"}
	large := strings.Repeat("X", mobileHistoryBytes)
	call := `{"id":"c","sequence":1,"create_at":1,"type":"step","name":"tool-call","data":{"request_id":"r","calls":[{"id":"a","name":"read","input":{"path":"/project/tokenizer.go","hidden":"` + large + `"}}]}}`
	result := `{"id":"end","sequence":2,"create_at":2,"type":"step","name":"tool-result","data":{"request_id":"r","call_event_id":"c","results":[{"call_id":"a","result":{"isError":false,"structuredContent":{"kind":"text","size":7,"hidden":"` + large + `"}}}]}}`
	t.Run("history", func(t *testing.T) {
		frames := make(chan mobileBackendMessage, 1)
		b := mobileBusiness{reader: frames, writer: json.NewEncoder(io.Discard)}
		id := uint64(1)
		frames <- mobileBackendMessage{ID: &id, Result: json.RawMessage(`{"through":2,"nextAfter":2,"nextBefore":1,"done":true,"events":[` + call + "," + result + "]}")}
		reply, _, err := b.historyPage(t.Context(), target, mobileHistoryCursor{segments: []mobileHistorySegment{{target: target}}}, 80, nil)
		if err != nil || len(reply.Messages) != 2 || string(reply.Messages[1].Parts[0].Structured) != `{"kind":"text","size":7}` {
			t.Fatalf("filtered history: %v rows=%d", err, len(reply.Messages))
		}
	})
	t.Run("live", func(t *testing.T) {
		b := mobileBusiness{attaching: target}
		push := func(event string) error {
			return b.bufferNotice(mobileBackendMessage{Method: "session.event", Params: json.RawMessage(`{"sessionId":"s","branchId":"b","event":` + event + "}")})
		}
		for _, event := range []string{call, result} {
			if err := push(event); err != nil {
				t.Fatal(err)
			}
		}
		if len(b.notices) != 2 || b.noticeBytes > 4096 || string(b.notices[0].Fact.Calls[0].Input) != `{"path":"tokenizer.go"}` {
			t.Fatalf("buffered %d events, %d bytes", len(b.notices), b.noticeBytes)
		}
		if err := push(`{"id":"text","sequence":3,"create_at":3,"type":"step","name":"text","data":{"delta":"` + large + `"}}`); err != errMobileHistoryIncomplete {
			t.Fatalf("unbounded visible text: %v", err)
		}
	})
}

func TestMobileProjectionPreservesNames(t *testing.T) {
	var event productEvent
	if err := json.Unmarshal([]byte(`{"id":"a","sequence":1,"create_at":1,"type":"input","name":"message","data":{"user":{"content":[{"type":"attachment","name":"/private/tokenizer.go"},{"type":"text","text":"<dim-example>hello</dim-example>"},{"type":"text","text":"<dim-hooks>hidden</dim-hooks>"}]}}}`), &event); err != nil {
		t.Fatal(err)
	}
	f, err := event.fact()
	if err != nil || len(f.Content) != 2 || f.Content[0].Name != "tokenizer.go" || f.Content[1].Text != "<dim-example>hello</dim-example>" {
		t.Fatalf("content: %+v %v", f.Content, err)
	}
	name, input := mobileOperation("count_tokens", json.RawMessage(`{"token":"private"}`))
	if name != "count_tokens" || string(input) != "{}" {
		t.Fatalf("tool: %q %s", name, input)
	}
}

func TestMobileSessionSwitchDuringQuestionRefresh(t *testing.T) {
	const methods = `{"methods":[{"name":"session.question.pending","mutating":false},{"name":"session.question.respond","mutating":true}]}`
	const snapshot = `{"branchId":"selected","through":%d,"batches":[{"eventId":"open","sequence":10,"requestId":"r","calls":[{"name":"ask_user","id":"c","input":{"questions":[{"question":"Continue?","options":[{"label":"Yes"},{"label":"No"}]}]}}]}],"next":null}`
	for _, scenario := range []string{"before detach", "refresh failed", "refresh exhausted", "refresh succeeded"} {
		t.Run(scenario, func(t *testing.T) {
			frames := make(chan mobileBackendMessage, 16+3*mobileHistoryReads)
			old := &mobileSubscription{v4MobileTarget: v4MobileTarget{"a", "selected"}}
			b := mobileBusiness{active: old, controls: []string{mobileQuestionCapability}, reader: frames, writer: json.NewEncoder(io.Discard)}
			b.directory.call = b.call
			workspace := t.TempDir()
			var next uint64
			reply := func(result string) {
				next++
				id := next
				m := mobileBackendMessage{ID: &id, Result: json.RawMessage(result)}
				if result == "" {
					m.Result = nil
					m.Error = json.RawMessage(`{"code":-32000,"message":"failed"}`)
				}
				frames <- m
			}
			settle := func(seq int) {
				frames <- mobileBackendMessage{Method: "session.event", Params: json.RawMessage(fmt.Sprintf(`{"sessionId":"b","branchId":"selected","event":{"id":"end-%d","sequence":%d,"create_at":1,"type":"step","name":"tool-result","data":{"request_id":"r","call_event_id":"batch-%d"},"parent_call_id":"parent"}}`, seq, seq, seq))}
			}
			reply(fmt.Sprintf(`{"sessions":[{"sessionId":"b","cwd":%q,"title":"Example","createdAt":1720000000000,"updatedAt":1720000000000,"closed":false,"running":false,"pendingApprovalCount":0,"pendingQuestionCount":0}]}`, workspace))
			reply(fmt.Sprintf(`{"sessionId":"b","cwd":%q,"defaultBranch":{"branchId":"selected","sequence":20}}`, workspace))
			reply(`{"branches":[{"branchId":"selected"}],"defaultBranchId":"selected"}`)
			reply(`{"events":[],"through":20,"nextAfter":20,"done":true}`)
			if scenario == "before detach" {
				reply("")
				reply(`{}`)
			} else {
				reply(methods)
				reply(fmt.Sprintf(snapshot, 20))
				settle(21)
				reply(`{}`)
				switch scenario {
				case "refresh failed":
					reply("")
				case "refresh exhausted":
					for i := range mobileHistoryReads {
						reply(methods)
						settle(22 + i)
						reply(fmt.Sprintf(snapshot, 21+i))
					}
				case "refresh succeeded":
					reply(methods)
					reply(`{"branchId":"selected","through":21,"batches":[],"next":null}`)
				}
			}
			close(frames)
			_, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "b"}, 80)
			flushErr := b.flushNotices(t.Context(), func(mobileNotification) error { return fmt.Errorf("unexpected notice") })
			switch scenario {
			case "before detach":
				if err == nil || b.active != old || flushErr != nil {
					t.Fatalf("lost intact subscription: %v, %v", err, flushErr)
				}
			case "refresh succeeded":
				if err != nil || b.active == nil || b.active.SessionID != "b" || flushErr != nil {
					t.Fatalf("new session unavailable: %v, %v", err, flushErr)
				}
			default:
				if err != errMobileQuestionInventory || b.active != nil || flushErr != errMobileHistoryIncomplete {
					t.Fatalf("detached session still active=%t load=%v flush=%v", b.active != nil, err, flushErr)
				}
			}
		})
	}
}
