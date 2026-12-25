package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"sync/atomic"
	"testing"
)

func TestMobileQuestionsResumeAtTheirOwnCutoffAndAnswerTheOriginalCall(t *testing.T) {
	const input = `{"questions":[{"question":"Which database?","options":[{"label":"SQLite","description":"local"},{"label":"PostgreSQL"}],"multiSelect":true},{"id":"other","header":"Run","question":"Continue?","options":[{"label":"Yes"},{"label":"No"}],"allowCustom":false}]}`
	const tool = `{"id":"c1","name":"ask_user","input":` + input + `}`
	const cursor = `{"binding":"fixed","keys":[]}`
	const id = `["s","real-branch","ask","r2","c1"]`
	const laterID = `["s","real-branch","ask","r3","c1"]`
	var pages, responses atomic.Int32
	store := newMobileInputStore(t.TempDir(), accountTicket{Generation: "g"})
	b := inputTestBusiness(t, store, func(request mobileInputTestRequest) string {
		switch request.Method {
		case "session.methods":
			if string(request.Params) != `{"sessionId":"s"}` {
				t.Errorf("question capabilities read for wrong session: %s", request.Params)
			}
			return `{"methods":[{"name":"session.question.pending","mutating":false},{"name":"session.question.respond","mutating":true}]}`
		case "session.question.pending":
			if pages.Add(1) == 1 {
				if string(request.Params) != `{"sessionId":"s","branchId":"real-branch"}` {
					t.Errorf("first question page lost scope: %s", request.Params)
				}
				return `{"branchId":"real-branch","through":30,"batches":[{"eventId":"old","sequence":10,"requestId":"r1","calls":[` + tool + `]}],"next":` + cursor + `}`
			}
			if string(request.Params) != `{"sessionId":"s","branchId":"real-branch","through":30,"after":`+cursor+`}` {
				t.Errorf("question inventory continued at another cut: %s", request.Params)
			}
			return `{"branchId":"real-branch","through":30,"batches":[{"eventId":"open","sequence":20,"requestId":"r2","calls":[` + tool + `]}],"next":null}`
		case "session.question.respond":
			switch responses.Add(1) {
			case 1:
				if string(request.Params) != `{"sessionId":"s","branchId":"real-branch","requestId":"r2","callId":"c1","answers":[{"questionId":"1","selected":["SQLite"],"custom":"Other"},{"questionId":"other","selected":["Yes"]}]}` {
					t.Errorf("answer changed original target or choice: %s", request.Params)
				}
				return `{"code":-32000,"data":{"appError":"question_not_pending"}}`
			case 2:
				if string(request.Params) != `{"sessionId":"s","branchId":"real-branch","requestId":"r3","callId":"c1","declined":true}` {
					t.Errorf("explicit decline did not target the later question: %s", request.Params)
				}
				return `{}`
			}
		}
		t.Errorf("unexpected native request: %s %s", request.Method, request.Params)
		return ""
	})
	b.controls = append(b.controls, mobileQuestionCapability)
	target := b.active.v4MobileTarget
	state, err := b.readQuestions(t.Context(), target, 27)
	if err != nil || state == nil || state.through != 30 || len(state.cards) != 2 || pages.Load() != 2 {
		t.Fatalf("failed to read pinned question pages: %+v, %v", state, err)
	}
	b.active.questions = state
	cutoff := uint64(27)
	b.active.history.through, b.active.lastSequence = &cutoff, cutoff
	var call v4MobileCall
	if err := json.Unmarshal([]byte(tool), &call); err != nil {
		t.Fatal(err)
	}
	for batch, request := range map[string]string{"old": "r1", "open": "r2"} {
		if err := b.active.toolFacts(v4MobileFact{ID: batch, Kind: "tool_calls", RequestID: request, Dispatched: true, Calls: []v4MobileCall{call}}, nil, false); err != nil {
			t.Fatal(err)
		}
	}
	var received []mobileNotification
	send := func(notice mobileNotification) error { received = append(received, notice); return nil }
	buffer := func(event string) {
		t.Helper()
		params := json.RawMessage(`{"sessionId":"s","branchId":"real-branch","event":` + event + `}`)
		if err := b.bufferNotice(mobileBackendMessage{Method: "session.event", Params: params}); err != nil {
			t.Fatal(err)
		}
	}
	flush := func() {
		t.Helper()
		if err := b.flushNotices(t.Context(), send); err != nil {
			t.Fatal(err)
		}
	}
	buffer(`{"id":"old-end","sequence":31,"create_at":120,"type":"step","name":"tool-result","data":{"request_id":"r1","call_event_id":"old","results":[{"call_id":"c1","result":{"content":"done"}}]}}`)
	if err := b.active.reconcileQuestions(b.notices); err != nil || len(state.cards) != 1 {
		t.Fatalf("initial session summary could show a settled question: %+v, %v", state, err)
	}
	flush()
	if len(received) != 1 || received[0].Method != "event/ask:requested" {
		t.Fatalf("already settled question flashed or leaked a tool card: %+v", received)
	}
	var card struct {
		mobileAskRef
		Questions []mobileQuestion `json:"questions"`
	}
	wire, _ := json.Marshal(received[0].Params)
	if err := json.Unmarshal(wire, &card); err != nil || card.AskID != id || card.SessionID != "s" || len(card.Questions) != 2 ||
		card.Questions[0].ID != "1" || !card.Questions[0].AllowCustom || card.Questions[1].AllowCustom || card.Questions[0].Options[0].Description != "local" {
		t.Fatalf("wrong question prompt: %s (%v)", wire, err)
	}
	answer := func(session, ask, choices string) mobileResponse {
		return callMobileControl(t, b, "ask_response", fmt.Sprintf(`{"sessionId":%q,"askId":%q,"answers":%s}`, session, ask, choices))
	}
	for _, choices := range []string{
		`{"1":["SQLite","SQLite"],"other":["Yes"]}`,
		`{"1":["Custom 1","Custom 2"],"other":["Yes"]}`,
		`{"1":["SQLite"],"other":["Yes","No"]}`,
		`{"1":["SQLite"],"other":["Custom"]}`,
		`{"1":["SQLite"],"foreign":["Yes"]}`,
	} {
		if reject := answer("s", id, choices); reject.Result != nil || reject.Error == nil || reject.Error.Code != -32602 {
			t.Fatalf("invalid choices reached native reply path: %s %+v", choices, reject)
		}
	}
	const valid = `{"1":["SQLite","Other"],"other":["Yes"]}`
	if reject := answer("other", id, valid); reject.Result != nil || reject.Error == nil {
		t.Fatalf("wrong session could answer the question: %+v", reject)
	}
	b.inputAuthorize = func(context.Context) error { return errors.New("revoked") }
	if reject := answer("s", id, valid); reject.Error == nil || reject.Error.Message != errMobileControlDenied.Error() || responses.Load() != 0 {
		t.Fatalf("revoked authorization dispatched an answer: %+v", reject)
	}
	b.inputAuthorize = func(context.Context) error { return nil }
	if lostRace := answer("s", id, valid); lostRace.Result != nil || lostRace.Error == nil || len(received) != 1 || len(state.cards) != 1 || responses.Load() != 1 {
		t.Fatalf("a lost reply race falsely settled the card: %+v", lostRace)
	}
	buffer(`{"id":"tool-returned","sequence":32,"create_at":121,"type":"step","name":"tool-completed","data":{"request_id":"r2","call_event_id":"open","result":{"content":"done"},"call_id":"c1"}}`)
	flush()
	if len(received) != 1 || len(state.cards) != 1 {
		t.Fatalf("a per-tool completion retired the question before its batch result: %+v", received)
	}
	buffer(`{"id":"open-end","sequence":33,"create_at":122,"type":"step","name":"tool-result","data":{"request_id":"r2","call_event_id":"open","results":[{"call_id":"c1","result":{"content":"done"}}]}}`)
	buffer(`{"id":"later","sequence":34,"create_at":123,"type":"step","name":"tool-call","data":{"request_id":"r3","calls":[` + tool + `]}}`)
	flush()
	if len(received) != 3 || received[1].Method != "event/ask:cancelled" || received[1].Params != (mobileAskRef{"s", id}) || received[2].Method != "event/ask:requested" {
		t.Fatalf("terminal crossed its batch or reused call id: %+v", received)
	}
	decline := callMobileControl(t, b, "ask_cancel", fmt.Sprintf(`{"sessionId":"s","askId":%q}`, laterID))
	result, _ := json.Marshal(decline.Result)
	if decline.Error != nil || string(result) != `{"ok":true}` || responses.Load() != 2 || len(received) != 3 {
		t.Fatalf("decline did not wait for a native terminal: %+v", decline)
	}
}

func TestMobileQuestionInventoryRejectsAMovingCutoff(t *testing.T) {
	var pages atomic.Int32
	b := inputTestBusiness(t, newMobileInputStore(t.TempDir(), accountTicket{}), func(request mobileInputTestRequest) string {
		if request.Method == "session.methods" {
			return `{"methods":[{"name":"session.question.pending"},{"name":"session.question.respond","mutating":true}]}`
		}
		if pages.Add(1) == 1 {
			return `{"branchId":"real-branch","through":30,"batches":[{"eventId":"a","sequence":19,"requestId":"r1","calls":[{"id":"c1","name":"ask_user","input":{"questions":[{"question":"Choose?","options":[{"label":"Yes"},{"label":"No"}]}]}}]}],"next":{"binding":"first","keys":[]}}`
		}
		return `{"branchId":"real-branch","through":31,"batches":[],"next":null}`
	})
	got, err := b.readQuestions(t.Context(), b.active.v4MobileTarget, 28)
	if got != nil || !errors.Is(err, errMobileQuestionInventory) || pages.Load() != 2 {
		t.Fatalf("a partial, moving inventory was published: %+v, %v", got, err)
	}
}

func TestMobileChildQuestionNoticesShareTheInventoryWithoutEnteringChat(t *testing.T) {
	target := v4MobileTarget{"session", "branch"}
	chatHead := uint64(20)
	active := &mobileSubscription{
		v4MobileTarget: target,
		history:        mobileHistoryCursor{through: &chatHead},
		lastSequence:   chatHead,
		questions:      &mobileQuestionState{through: 30, replay: true},
	}
	b := &mobileBusiness{active: active}
	const input = `{"questions":[{"question":"Pick a label","options":[{"label":"A"},{"label":"B"}]}]}`
	const old = `["session","branch","ask","old-request","same-call"]`
	const next = `["session","branch","ask","new-request","same-call"]`
	const tool = `{"id":"same-call","name":"ask_user","input":` + input + `}`
	push := func(params string) {
		t.Helper()
		if err := b.bufferNotice(mobileBackendMessage{Method: "session.event", Params: json.RawMessage(params)}); err != nil {
			t.Fatal(err)
		}
	}
	const settled = `{"sessionId":"session","branchId":"branch","event":{"id":"child-end","sequence":31,"create_at":1,"type":"step","name":"tool-result","data":{"request_id":"old-request","call_event_id":"child-old"},"parent_call_id":"parent"}}`
	push(settled)
	if len(b.notices) != 0 {
		t.Fatal("a legacy connection buffered a private question notice")
	}
	b.controls = append(b.controls, mobileQuestionCapability)
	if err := active.questions.add(target, "child-old", "old-request", v4MobileCall{"same-call", "ask_user", json.RawMessage(input)}); err != nil {
		t.Fatal(err)
	}
	push(`{"sessionId":"session","branchId":"branch","event":{"id":"unrelated","sequence":30,"create_at":1,"type":"step","name":"tool-call","data":{"calls":[{"id":"read","name":"read","input":{}}]},"parent_call_id":"parent"}}`)
	if len(b.notices) != 0 {
		t.Fatal("unrelated nested calls consumed the question buffer")
	}
	for i := 0; i <= mobileNoticeLimit; i++ {
		push(fmt.Sprintf(`{"sessionId":"session","branchId":"branch","event":{"id":"unrelated-%d","sequence":%d,"create_at":1,"type":"step","name":"tool-result","data":{"request_id":"other","call_event_id":"ordinary-%d"},"parent_call_id":"parent"}}`, i, i+1, i))
	}
	if len(b.notices) != 0 {
		t.Fatal("ordinary child results consumed the question buffer")
	}
	push(settled)
	push(`{"sessionId":"session","branchId":"branch","event":{"id":"child-new","sequence":32,"create_at":1,"type":"step","name":"tool-call","data":{"request_id":"new-request","calls":[` + tool + `]},"parent_call_id":"parent"}}`)
	if err := active.reconcileQuestions(b.notices); err != nil {
		t.Fatal(err)
	}
	var phone []mobileNotification
	flush := func() {
		t.Helper()
		if err := b.flushNotices(t.Context(), func(notice mobileNotification) error { phone = append(phone, notice); return nil }); err != nil {
			t.Fatal(err)
		}
	}
	flush()
	if len(phone) != 1 || phone[0].Method != "event/ask:requested" || len(active.questions.cards) != 1 || active.questions.cards[0].id != next {
		t.Fatalf("child batch handoff re-opened %s or suppressed %s: %+v", old, next, phone)
	}
	push(`{"sessionId":"session","branchId":"other","event":{"id":"other-end","sequence":40,"create_at":1,"type":"step","name":"tool-result","data":{"request_id":"new-request","call_event_id":"child-new"},"parent_call_id":"parent"}}`)
	push(`{"sessionId":"session","branchId":"branch","event":{"id":"child-end-2","sequence":33,"create_at":1,"type":"step","name":"tool-result","data":{"request_id":"old-request","call_event_id":"child-old"},"parent_call_id":"parent"}}`)
	flush()
	if len(phone) != 1 || len(active.questions.cards) != 1 {
		t.Fatalf("a mismatched terminal settled the new question: %+v", phone)
	}
	push(`{"sessionId":"session","branchId":"branch","event":{"id":"child-end-3","sequence":34,"create_at":1,"type":"step","name":"tool-result","data":{"request_id":"new-request","call_event_id":"child-new"},"parent_call_id":"parent"}}`)
	flush()
	if len(phone) != 2 || phone[1].Method != "event/ask:cancelled" || phone[1].Params != (mobileAskRef{"session", next}) || len(active.questions.cards) != 0 ||
		active.lastSequence != chatHead || len(active.tools) != 0 || active.questions.through != 34 {
		t.Fatalf("child settlement did not stay in the question stream: %+v", phone)
	}
}

func TestMobileQuestionResultsMatchHistoryAndLegacyLiveNotifications(t *testing.T) {
	target := v4MobileTarget{"s", "real-branch"}
	for _, tc := range []struct{ name, structured, want string }{
		{"answered", `{"answers":[{"questionId":"db","selected":["SQLite"],"custom":"local"}],"declined":false}`, "User answered:\n1. db\n   -> SQLite, (custom) local"},
		{"declined", `{"answers":[],"declined":true}`, "User declined to answer. Proceed without these answers."},
		{"withheld", `{}`, "Additional tool output is available on the host."},
	} {
		t.Run(tc.name, func(t *testing.T) {
			result := productResult{Structured: json.RawMessage(tc.structured)}.pending("call")
			created := uint64(1)
			call := v4MobileCall{"call", "ask_user", json.RawMessage(`{"questions":[{"id":"db","question":"Choose a database","options":[{"label":"SQLite"},{"label":"PostgreSQL"}]}]}`)}
			facts := []v4MobileFact{
				{ID: "dispatch", Created: &created, Sequence: 1, Kind: "tool_calls", Dispatched: true, RequestID: "request", Calls: []v4MobileCall{call}},
				{ID: "started", Created: &created, Sequence: 2, Kind: "tool_start", RequestID: "request", CallEventID: "dispatch", CallID: "call"},
				{ID: "finished", Created: &created, Sequence: 3, Kind: "tool_completed", RequestID: "request", CallEventID: "dispatch", ToolResult: &result},
				{ID: "batch", Created: &created, Sequence: 4, Kind: "tool_results", RequestID: "request", CallEventID: "dispatch", Results: []v4MobileToolResult{result}},
			}
			rows, err := mobileHistoryRows(target, facts, 0)
			if err != nil || len(rows) != 2 || rows[1].Role != "tool_result" || len(rows[1].Parts) != 1 {
				t.Fatalf("history: %+v %v", rows, err)
			}
			var text string
			if err := json.Unmarshal(rows[1].Parts[0].Content, &text); err != nil || text != tc.want {
				t.Fatalf("history content: %q %v", text, err)
			}
			head := uint64(0)
			b := mobileBusiness{active: &mobileSubscription{v4MobileTarget: target, history: mobileHistoryCursor{through: &head}}}
			for _, fact := range facts {
				b.notices = append(b.notices, v4MobileNotice{v4MobileTarget: target, Fact: fact})
			}
			var results []string
			err = b.flushNotices(t.Context(), func(n mobileNotification) error {
				if n.Method == "event/tool:completed" {
					results = append(results, n.Params.(mobileToolNotice).Result)
				}
				return nil
			})
			if err != nil || len(results) != 1 || results[0] != text {
				t.Fatalf("live completion: %v %v", results, err)
			}
		})
	}
}

func TestMobileChildResultDuringQuestionSnapshot(t *testing.T) {
	var reads atomic.Int32
	b := inputTestBusiness(t, newMobileInputStore(t.TempDir(), accountTicket{Generation: "test"}), func(req mobileInputTestRequest) string {
		switch req.Method {
		case "session.methods":
			return `{"methods":[{"name":"session.question.pending","mutating":false},{"name":"session.question.respond","mutating":true}]}`
		case "session.question.pending":
			reads.Add(1)
			return `{"branchId":"real-branch","through":600,"batches":[],"next":null}`
		}
		t.Errorf("unexpected request %s", req.Method)
		return ""
	})
	target := b.active.v4MobileTarget
	b.attaching = target
	b.controls = append(b.controls, mobileQuestionCapability)
	push := func(id string, seq int, kind, data string) {
		t.Helper()
		params := fmt.Sprintf(`{"sessionId":"s","branchId":"real-branch","event":{"id":%q,"sequence":%d,"create_at":1,"type":"step","name":%q,"data":%s,"parent_call_id":"parent"}}`, id, seq, kind, data)
		if err := b.bufferNotice(mobileBackendMessage{Method: "session.event", Params: json.RawMessage(params)}); err != nil {
			t.Fatal(err)
		}
	}
	for i := 1; i <= mobileNoticeLimit+1; i++ {
		push(fmt.Sprint(i), i, "tool-result", fmt.Sprintf(`{"request_id":"other","call_event_id":"ordinary-%d"}`, i))
	}
	push("settled", 600, "tool-result", `{"request_id":"r","call_event_id":"open"}`)
	if len(b.notices) != 0 {
		t.Fatal("unmatched results filled the attach buffer")
	}
	candidate := &mobileSubscription{v4MobileTarget: target, questions: &mobileQuestionState{through: 599, cards: []mobileQuestionCard{{batchID: "open", requestID: "r"}}}}
	if err := b.reconcileAttachedQuestions(t.Context(), candidate); err != nil || reads.Load() != 1 || len(candidate.questions.cards) != 0 {
		t.Fatalf("stale question snapshot: %v, reads=%d", err, reads.Load())
	}
	push("batch", 601, "tool-call", `{"request_id":"request","calls":[{"name":"ask_user","id":"c","input":{"questions":[{"question":"Continue?","options":[{"label":"Yes"},{"label":"No"}]}]}}]}`)
	push("done", 602, "tool-result", `{"request_id":"request","call_event_id":"batch"}`)
	if err := b.reconcileAttachedQuestions(t.Context(), candidate); err != nil || reads.Load() != 1 || len(candidate.questions.cards) != 0 || candidate.questions.through != 602 {
		t.Fatalf("buffered question missed settlement: %v, reads=%d", err, reads.Load())
	}
}
