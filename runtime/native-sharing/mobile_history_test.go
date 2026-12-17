package main

import (
	"encoding/json"
	"fmt"
	"net"
	"path/filepath"
	"strings"
	"testing"
)

func TestMobileConversationHistoryAndSubscription(t *testing.T) {
	conn, native := net.Pipe()
	t.Cleanup(func() { conn.Close(); native.Close() })
	frames := make(chan mobileBackendMessage)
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
				if err := json.Unmarshal(request.Params, &params); err != nil || !params.Portable || params.Cwd != workspace {
					t.Errorf("invalid attach: %s", request.Params)
					return
				}
				if params.SessionID == "rejected" {
					failure = json.RawMessage(`{"code":-32602,"message":"PRIVATE owner attach error"}`)
				} else if params.SessionID == "unknown-attach" {
					result = `{"sessionId":"another-session"}`
				} else {
					replayApprovals = params.SessionID == "a"
					result = fmt.Sprintf(`{"sessionId":%q,"cwd":%q,"defaultBranch":{"branchId":"selected","sequence":20},"approvalReplay":%t}`, params.SessionID, workspace, replayApprovals)
				}
			case "session.history.display":
				historyCalls++
				var params v4MobileHistoryParams
				if err := json.Unmarshal(request.Params, &params); err != nil || params.PortableBytes != mobileReplyBytes || params.BranchID != "selected" {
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
					frames <- mobileBackendMessage{Method: "session.transcript.event", Params: json.RawMessage(`{"sessionId":"a","branchId":"selected","event":{"id":"text-2","sequence":22,"createAt":1720000000000,"kind":"text","delta":"world","requestId":"new"}}`)}
					frames <- mobileBackendMessage{Method: "session.transcript.event", Params: json.RawMessage(`{"sessionId":"a","branchId":"sibling","event":{"id":"sibling","sequence":90,"createAt":1720000000000,"kind":"text","delta":"private sibling","requestId":"new"}}`)}
					frames <- mobileBackendMessage{Method: "session.transcript.event", Params: json.RawMessage(`{"sessionId":"a","branchId":"selected","event":{"id":"text-3","sequence":23,"createAt":1720000000001,"kind":"text","delta":"!","requestId":"new"}}`)}
					result = `{"items":[{"id":"new-user","sequence":19,"createAt":1720000000000,"kind":"user","content":[{"type":"text","text":"new question"}]},{"id":"new-turn","sequence":20,"createAt":1720000000000,"kind":"turn_start","turnId":"new-turn"},{"id":"text-1","sequence":21,"createAt":1720000000000,"kind":"text","requestId":"new","delta":"hello "},{"id":"text-2","sequence":22,"createAt":1720000000000,"kind":"text","requestId":"new","delta":"world"}],"through":22,"nextAfter":22,"nextBefore":19,"done":false,"historySource":"live_owner","execution":"running"}`
				case 2:
					if params.Before == nil || *params.Before != 19 || params.Through == nil || *params.Through != 22 {
						t.Errorf("history continuation changed H or its exclusive cursor: %s", request.Params)
					}
					result = `{"items":[{"id":"old-user","sequence":10,"createAt":1720000000000,"kind":"user","content":[{"type":"text","text":"old question"},{"type":"image"},{"type":"attachment","name":"notes.md"}]},{"id":"old-turn","sequence":11,"createAt":1720000000000,"kind":"turn_start","turnId":"old-turn"},{"id":"old-text","sequence":12,"createAt":1720000000000,"kind":"text","requestId":"old","delta":"old answer"}],"through":22,"nextAfter":22,"nextBefore":10,"done":true,"historySource":"live_owner"}`
				case 3:
					if params.SessionID != "b" || params.Through != nil {
						t.Errorf("a second session reused old history: %s", request.Params)
					}
					frames <- mobileBackendMessage{Method: "session.transcript.event", Params: json.RawMessage(`{"sessionId":"a","branchId":"selected","event":{"id":"stale","sequence":24,"createAt":1720000000001,"kind":"text","delta":"stale","requestId":"new"}}`)}
					result = `{"items":[],"through":20,"nextAfter":20,"done":true,"historySource":"live_owner","execution":"idle"}`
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
					{Method: "approval.request", Params: json.RawMessage(`{"sessionId":"a","branchId":"selected","requestId":"same","call":{"name":"first","input":{}}}`)},
					{Method: "session.approval.replay_complete", Params: json.RawMessage(`{"sessionId":"unrelated"}`)},
					{Method: "approval.request", Params: json.RawMessage(`{"sessionId":"a","branchId":"child","requestId":"same","call":{"name":"second","input":{}}}`)},
					{Method: "session.approval.replay_complete", Params: json.RawMessage(`{"sessionId":"a"}`)},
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
	if !ok || load.Error != nil || window.Session.ID != "a" || window.Session.Execution != "waiting_permission" || !window.Session.PendingInteraction || window.BranchID != "selected" || window.Source != "live_owner" ||
		window.Access == nil || len(window.Messages) != 1 || *window.Messages[0].Parts[0].Text != "hello world" || window.BeforeMessageID != window.Messages[0].ID {
		t.Fatalf("invalid initial result: %#v", load)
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
	second := request("session.load", `{"sessionId":"b"}`)
	wire, err := json.Marshal(second)
	if err != nil || second.Error != nil || (!strings.Contains(string(wire), `"messages":[]`) || !strings.Contains(string(wire), `"executionStatus":"idle"`)) || strings.Contains(string(wire), workspace) {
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
	textResult := v4MobileToolResult{CallID: "call", Content: raw(`"1\tdim2446-fixture-tool-output"`), Structured: raw(`{"kind":"text","size":28}`)}
	facts := []v4MobileFact{
		{ID: "turn", Sequence: 1, Created: &created, Kind: "turn_start", TurnID: "turn"},
		{ID: "plan", Sequence: 2, Created: &created, Kind: "tool_calls", RequestID: "request", Calls: []v4MobileCall{call}},
		{ID: "dispatch", Sequence: 3, Created: &created, Kind: "tool_calls", RequestID: "request", Calls: []v4MobileCall{call}, Dispatched: true},
		{ID: "start", Sequence: 4, Created: &created, Kind: "tool_start", RequestID: "request", CallEventID: "dispatch", CallID: "call"},
		{ID: "completion", Sequence: 5, Created: &created, Kind: "tool_completed", RequestID: "request", CallEventID: "dispatch", ToolResult: &textResult},
		{ID: "batch", Sequence: 6, Created: &created, Kind: "tool_results", RequestID: "request", CallEventID: "dispatch", Results: []v4MobileToolResult{textResult}},
	}
	wire, err := json.Marshal(facts)
	if err != nil {
		t.Fatal(err)
	}
	facts = nil
	if err := json.Unmarshal(wire, &facts); err != nil {
		t.Fatal(err)
	}
	rows, err := mobileHistoryRows(target, facts)
	if err != nil || len(rows) != 2 || rows[0].Role != "assistant" || len(rows[0].Parts) != 1 || rows[0].Parts[0].Name != "read" || string(rows[0].Parts[0].Input) != `{"path":"notes.md"}` || rows[1].Role != "tool_result" {
		t.Fatalf("tool history is incomplete or contains duplicate calls: %+v, %v", rows, err)
	}
	toolID := rows[0].Parts[0].CallID
	if part := rows[1].Parts[0]; toolID == "" || part.ToolUseID != toolID || string(part.Structured) != `{"kind":"text","size":28}` || string(part.Content) != `"1\tdim2446-fixture-tool-output"` {
		t.Fatalf("tool result lost identity or structured output: %+v", part)
	}
	h := uint64(3)
	business := mobileBusiness{active: &mobileSubscription{v4MobileTarget: target, history: mobileHistoryCursor{through: &h}, lastSequence: h}}
	for _, fact := range facts[:3] {
		if err := business.active.toolFacts(fact, nil); err != nil {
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
	if start, end := notices[0].Params.(mobileToolNotice), notices[1].Params.(mobileToolNotice); start.CallID != toolID || end.CallID != toolID || start.Input != `{"path":"notes.md"}` || end.Result != "1	dim2446-fixture-tool-output" {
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
		var settled v4MobileFact
		wire := fmt.Sprintf(`{"id":"other","sequence":7,"createAt":1720000000001,"kind":"tool_results","requestId":"request","callEventId":"dispatch","results":[{"callId":"call","content":null,"structuredContent":%s}]}`, tc.metadata)
		if err := json.Unmarshal([]byte(wire), &settled); err != nil {
			t.Fatal(err)
		}
		projected, err := mobileHistoryRows(target, []v4MobileFact{settled})
		want, _ := json.Marshal(tc.want)
		if err != nil || len(projected) != 1 || string(projected[0].Parts[0].Content) != string(want) || string(projected[0].Parts[0].Structured) != tc.metadata {
			t.Fatalf("incorrect history for %s: %+v, %v", tc.name, projected, err)
		}
		active := mobileSubscription{v4MobileTarget: target}
		dispatch := facts[2]
		dispatch.Calls = []v4MobileCall{{ID: "call", Name: tc.name, Input: raw("{}")}}
		if err := active.toolFacts(dispatch, nil); err != nil {
			t.Fatal(err)
		}
		if err := active.toolFacts(facts[3], nil); err != nil {
			t.Fatal(err)
		}
		var completed []mobileToolNotice
		if err := active.toolFacts(settled, func(n mobileNotification) error {
			completed = append(completed, n.Params.(mobileToolNotice))
			return nil
		}); err != nil || len(completed) != 1 || completed[0].Result != tc.want {
			t.Fatalf("incorrect live result for %s: %+v, %v", tc.name, completed, err)
		}
	}
	if rows, err := mobileHistoryRows(target, append(facts, v4MobileFact{Kind: "incomplete"})); err == nil || rows != nil {
		t.Fatalf("an unrepresentable native result yielded a successful partial page: %+v, %v", rows, err)
	}
}
