package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"sync/atomic"
	"testing"
	"time"
)

func callMobileControl(t *testing.T, b *mobileBusiness, method, params string) mobileResponse {
	t.Helper()
	return b.respond(t.Context(), mobileRequest{Version: "2.0", ID: json.RawMessage(`1`), Method: method, Params: json.RawMessage(params)})
}

func TestMobileStopRequiresTheNegotiatedOriginalBranch(t *testing.T) {
	store := newMobileInputStore(t.TempDir(), accountTicket{})
	var calls atomic.Int32
	b := inputTestBusiness(t, store, func(request mobileInputTestRequest) string {
		var target v4MobileTarget
		if request.Method != "session.stop" || json.Unmarshal(request.Params, &target) != nil || target != (v4MobileTarget{"s", "real-branch"}) {
			t.Errorf("incorrect native stop: %s %s", request.Method, request.Params)
		}
		if calls.Add(1) == 1 {
			return `{"sequence":0}`
		}
		return `{}`
	})
	const original = `{"sessionId":"s","branchId":"real-branch"}`
	stop := func(params string) mobileResponse { return callMobileControl(t, b, "session.cancel", params) }
	if reply := stop(original); reply.Result != nil || reply.Error == nil || reply.Error.Code != -32601 {
		t.Fatalf("unnegotiated stop: %+v", reply)
	}
	b.controls = []string{mobileCancelCapability}
	for _, params := range []string{`{"sessionId":"s"}`, `{"sessionId":"another","branchId":"real-branch"}`, `{"sessionId":"s","branchId":"previous-branch"}`} {
		if reply := stop(params); reply.Result != nil || reply.Error == nil || reply.Error.Code != -32602 {
			t.Fatalf("stop without original target %s: %+v", params, reply)
		}
	}
	b.inputAuthorize = func(context.Context) error { return errors.New("grant revoked") }
	if reply := stop(original); reply.Result != nil || reply.Error == nil || reply.Error.Message != errMobileControlDenied.Error() {
		t.Fatalf("revoked stop: %+v", reply)
	}
	if calls.Load() != 0 {
		t.Fatal("a rejected stop reached App Server")
	}
	b.inputAuthorize = func(context.Context) error { return nil }
	reply := stop(original)
	result, err := json.Marshal(reply.Result)
	if err != nil || reply.Error != nil || string(result) != `{"ok":true}` || len(b.notices) != 0 {
		t.Fatalf("stop should acknowledge the native barrier without emitting any notice: %+v %s %v", reply, result, err)
	}
	if reply := stop(original); reply.Result != nil || reply.Error == nil || reply.Error.Message != errMobileStopUncertain.Error() {
		t.Fatalf("missing native barrier produced an acknowledgement: %+v", reply)
	}
}

func TestMobileSteerRecoversTheAcceptedInputOnTheOriginalBranch(t *testing.T) {
	for _, id := range []string{fixtureInputID, "original-phone-id-🧭"} {
		t.Run(id, func(t *testing.T) {
			dir := t.TempDir()
			ticket := accountTicket{AccountID: "owner", ClientDeviceID: "phone", AuthorizedClientID: "grant", Generation: "g1"}
			store := newMobileInputStore(dir, ticket)
			var writes, lookups atomic.Int32
			nativeID := make(chan string, 1)
			first := inputTestBusiness(t, store, func(request mobileInputTestRequest) string {
				writes.Add(1)
				var input v4MobileSubmit
				if request.Method != "session.submit" || json.Unmarshal(request.Params, &input) != nil || input.Mode != "steer" || input.Text != "steer this turn" ||
					input.v4MobileTarget != (v4MobileTarget{"s", "real-branch"}) || input.UUID == "" {
					t.Errorf("incorrect native steer: %s %s", request.Method, request.Params)
				}
				nativeID <- input.UUID
				return ""
			})
			params := fmt.Sprintf(`{"sessionId":"s","branchId":"real-branch","clientMessageId":%q,"message":"steer this turn"}`, id)
			steer := func(b *mobileBusiness, raw string) mobileResponse {
				return callMobileControl(t, b, "session.steer", raw)
			}
			if reply := steer(first, params); reply.Result != nil || reply.Error == nil || reply.Error.Code != -32602 {
				t.Fatalf("unnegotiated steer: %+v", reply)
			}
			first.controls = []string{mobileSteerCapability}
			if reply := steer(first, fmt.Sprintf(`{"sessionId":"s","clientMessageId":%q,"message":"steer this turn"}`, id)); reply.Result != nil || reply.Error == nil || reply.Error.Code != -32602 {
				t.Fatalf("steer without branch: %+v", reply)
			}
			if writes.Load() != 0 {
				t.Fatal("a rejected steer reached App Server")
			}
			if reply := steer(first, params); reply.Result != nil || reply.Error == nil || reply.Error.Message != errMobileSteerUnknown.Error() {
				t.Fatalf("lost native receipt: %+v", reply)
			}
			var submittedID string
			select {
			case submittedID = <-nativeID:
			default:
				t.Fatal("the native steer did not run")
			}
			reopened := inputTestBusiness(t, newMobileInputStore(dir, ticket), func(request mobileInputTestRequest) string {
				lookups.Add(1)
				var lookup v4MobileInputLookup
				if request.Method != "session.input_lookup" || json.Unmarshal(request.Params, &lookup) != nil || lookup.UUID != submittedID || lookup.v4MobileTarget != (v4MobileTarget{"s", "real-branch"}) {
					t.Errorf("retry did not look up the original submission and branch: %s %s", request.Method, request.Params)
				}
				return fmt.Sprintf(`{"status":"accepted","event":{"id":"input-event","type":"input","name":"message","data":{"submission_id":%q}}}`, submittedID)
			})
			reopened.controls = []string{mobileSteerCapability}
			reopened.active.BranchID = "different-branch"
			if reply := steer(reopened, params); reply.Result != nil || reply.Error == nil || reply.Error.Code != -32602 || lookups.Load() != 0 {
				t.Fatalf("reattached on a different branch: %+v", reply)
			}
			if id == fixtureInputID {
				status := inputTestCall(t, reopened, "session.send_status", fmt.Sprintf(`{"clientMessageId":%q}`, id))
				if status.State != "accepted" || status.ID != id || status.Session != "s" ||
					status.Branch != "real-branch" || status.Event != "input-event" || lookups.Load() != 1 {
					t.Fatalf("status did not recover the original steer while subscribed elsewhere: %+v", status)
				}
			}
			reopened.active.BranchID = "real-branch"
			for range 2 {
				reply := steer(reopened, params)
				result, err := json.Marshal(reply.Result)
				if err != nil || reply.Error != nil || string(result) != `{"accepted":true}` {
					t.Fatalf("steer receipt: %+v %s %v", reply, result, err)
				}
			}
			if id == fixtureInputID {
				queue := inputTestCall(t, reopened, "session.send_input", fmt.Sprintf(`{"target":{"sessionId":"s","branchId":"real-branch"},"clientMessageId":%q,"message":"steer this turn"}`, id))
				if queue.State != "conflict" {
					t.Fatalf("the same ID was reused with a different submission mode: %+v", queue)
				}
			}
			if writes.Load() != 1 || lookups.Load() != 1 {
				t.Fatalf("unexpected native calls or input ID projection: writes=%d lookups=%d", writes.Load(), lookups.Load())
			}

			head := uint64(7)
			reopened.active.history.through = &head
			reopened.active.steers = map[string]bool{"input-event": true}
			var notices []mobileNotification
			for _, branch := range []string{"other", "real-branch", "real-branch"} {
				wire := fmt.Sprintf(`{"sessionId":"s","branchId":%q,"event":{"id":"consumed","sequence":8,"create_at":9,"type":"input","name":"consumed","data":{"input_id":"input-event"}}}`, branch)
				if err := reopened.bufferNotice(mobileBackendMessage{Method: "session.event", Params: json.RawMessage(wire)}); err != nil {
					t.Fatal(err)
				}
				if err := reopened.flushNotices(t.Context(), func(notice mobileNotification) error {
					notices = append(notices, notice)
					return nil
				}); err != nil {
					t.Fatal(err)
				}
			}
			want := mobileSteerNotice{"s", mobileMessageID(reopened.active.v4MobileTarget, "user", "input-event"), 1, id}
			if len(notices) != 1 || notices[0].Method != "event/steer:inserted" || notices[0].Params != want {
				t.Fatalf("a duplicate or foreign consumption changed the original steer result: %+v", notices)
			}
		})
	}
}

func TestMobileSteerHistoryRecoversOnlyForTheSubmittingGrant(t *testing.T) {
	dir := t.TempDir()
	owner := accountTicket{AccountID: "owner", ComputerID: "host", ClientDeviceID: "phone", AuthorizedClientID: "first", Generation: "1"}
	peer := owner
	peer.ClientDeviceID, peer.AuthorizedClientID = "other", "second"
	repaired := owner
	repaired.Generation = "2"
	const clientID = "steer-before-restart"
	const event = `{"id":"input-event","sequence":7,"create_at":8,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":"continue"}]},"mode":"steer"}}`
	target := v4MobileTarget{"s", "real-branch"}
	messageID := mobileMessageID(target, "user", "input-event")
	first, native := inputTestConnection(t, newMobileInputStore(dir, owner))
	first.controls = []string{mobileSteerCapability}
	head := uint64(6)
	first.active.history.through = &head
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	link := mobilePluginConnection{ctx: ctx, input: make(chan mobileRequest, 1), output: make(chan json.RawMessage, 3)}
	link.input <- mobileRequest{Version: "2.0", ID: json.RawMessage("1"), Method: "session.steer",
		Params: json.RawMessage(fmt.Sprintf(`{"sessionId":"s","branchId":"real-branch","clientMessageId":%q,"message":"continue"}`, clientID))}
	go func() {
		defer close(link.output)
		link.run(first)
	}()
	deadline, _ := ctx.Deadline()
	if err := native.SetDeadline(deadline); err != nil {
		t.Fatal(err)
	}
	var request mobileInputTestRequest
	if err := json.NewDecoder(native).Decode(&request); err != nil {
		t.Fatal(err)
	}
	var input v4MobileSubmit
	if request.Method != "session.submit" || json.Unmarshal(request.Params, &input) != nil ||
		input.v4MobileTarget != target || input.Mode != "steer" || input.UUID == "" || input.UUID == clientID {
		t.Fatalf("unexpected submission: %s %s", request.Method, request.Params)
	}
	nativeID := input.UUID
	notification := func(fact string) mobileBackendMessage {
		wire := fmt.Sprintf(`{"sessionId":"s","branchId":"real-branch","event":%s}`, fact)
		return mobileBackendMessage{Version: "2.0", Method: "session.event", Params: json.RawMessage(wire)}
	}
	if err := json.NewEncoder(native).Encode(notification(event)); err != nil {
		t.Fatal(err)
	}
	if err := native.Close(); err != nil {
		t.Fatal(err)
	}
	var result mobileResponse
	if err := json.Unmarshal(<-link.output, &result); err != nil || result.Error == nil || result.Error.Message != errMobileSteerUnknown.Error() {
		t.Fatalf("expected an unconfirmed steer: %+v %v", result, err)
	}
	var live struct {
		Method string           `json:"method"`
		Params mobileUserNotice `json:"params"`
	}
	frame := <-link.output
	if err := json.Unmarshal(frame, &live); err != nil || live.Method != "event/message:user" ||
		live.Params.Message.ID != messageID || bytes.Contains(frame, []byte(`"clientMessageId":`)) {
		t.Fatalf("expected one buffered message without a receipt: %+v %v", live, err)
	}
	if extra, ok := <-link.output; ok || ctx.Err() != nil {
		t.Fatalf("unexpected output or timeout: %s %v", extra, ctx.Err())
	}
	var lookups atomic.Int32
	reconnect := func(ticket accountTicket, expected string) *mobileBusiness {
		t.Helper()
		b := inputTestBusiness(t, newMobileInputStore(dir, ticket), func(request mobileInputTestRequest) string {
			switch request.Method {
			case "session.catalog":
				return fmt.Sprintf(`{"sessions":[{"sessionId":"s","cwd":%q,"createdAt":1,"updatedAt":2,"closed":false,"running":true,"pendingApprovalCount":0,"pendingQuestionCount":0}]}`, dir)
			case "session.attach":
				return fmt.Sprintf(`{"sessionId":"s","cwd":%q,"defaultBranch":{"branchId":"real-branch","sequence":7}}`, dir)
			case "session.branches":
				return `{"branches":[{"branchId":"real-branch"}],"defaultBranchId":"real-branch"}`
			case "session.history":
				return `{"events":[` + event + `],"through":7,"nextAfter":7,"done":true}`
			case "session.input_lookup":
				var lookup v4MobileInputLookup
				if expected == "" || lookups.Add(1) != 1 || json.Unmarshal(request.Params, &lookup) != nil || lookup.UUID != nativeID || lookup.v4MobileTarget != target {
					t.Errorf("unexpected receipt lookup: %s", request.Params)
				}
				return fmt.Sprintf(`{"status":"accepted","event":{"type":"input","name":"message","id":"input-event","data":{"submission_id":%q}}}`, nativeID)
			default:
				t.Errorf("unexpected recovery call: %s", request.Method)
				return ""
			}
		})
		b.controls = []string{mobileSteerCapability}
		reply := callMobileControl(t, b, "session.load", `{"sessionId":"s"}`)
		page, ok := reply.Result.(mobileLoadReply)
		if !ok || len(page.Messages) != 1 || page.Messages[0].ID != live.Params.Message.ID || page.Messages[0].ClientMessageID != expected {
			t.Fatalf("grant %s/%s history: %+v", ticket.AuthorizedClientID, ticket.Generation, reply)
		}
		return b
	}
	other := reconnect(peer, "")
	sender := reconnect(owner, clientID)
	const inserted = `{"id":"consumed","sequence":8,"create_at":9,"type":"input","name":"consumed","data":{"input_id":"input-event"}}`
	for b, expected := range map[*mobileBusiness]string{sender: clientID, other: ""} {
		if err := b.bufferNotice(notification(inserted)); err != nil {
			t.Fatal(err)
		}
		count := 0
		err := b.flushNotices(t.Context(), func(notice mobileNotification) error {
			count++
			n, ok := notice.Params.(mobileSteerNotice)
			if !ok || n.MessageID != live.Params.Message.ID || n.ClientMessageID != expected {
				t.Fatalf("wrong insertion identity: %+v", notice)
			}
			return nil
		})
		if err != nil || count != 1 {
			t.Fatalf("expected one insertion: %v %d", err, count)
		}
	}
	reconnect(repaired, "")
	reconnect(owner, clientID)
	if lookups.Load() != 1 {
		t.Fatalf("lookups=%d", lookups.Load())
	}
}
