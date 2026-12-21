package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
)

func TestMobileApprovalUsesThePendingBranchAndFirstTerminal(t *testing.T) {
	store := newMobileInputStore(t.TempDir(), accountTicket{})
	var calls atomic.Int32
	b := inputTestBusiness(t, store, func(request mobileInputTestRequest) string {
		calls.Add(1)
		if request.Method != "approval.respond" || string(request.Params) != `{"sessionId":"s","branchId":"child","requestId":"same","decision":"allow"}` {
			t.Errorf("approval crossed its original request or branch: %s %s", request.Method, request.Params)
			return ""
		}
		return `{}`
	})
	const mainID = `["s","real-branch","approval","same"]`
	const childID = `["s","child","approval","same"]`
	answer := func(session, id, extra string) mobileResponse {
		return callMobileControl(t, b, "permission_response", fmt.Sprintf(`{"sessionId":%q,"requestId":%q,"decision":"allow"%s}`, session, id, extra))
	}
	var received []mobileNotification
	push := func(method, params string) {
		t.Helper()
		if err := b.bufferNotice(mobileBackendMessage{Method: method, Params: json.RawMessage(params)}); err != nil {
			t.Fatal(err)
		}
		if err := b.flushNotices(t.Context(), func(notice mobileNotification) error {
			received = append(received, notice)
			return nil
		}); err != nil {
			t.Fatal(err)
		}
	}
	const requested = `{"sessionId":"s","branchId":"real-branch","requestId":"same","call":{"name":"write","input":{ "path": "/private/project/notes.txt", "content":"private draft","nested":{"revision":7} }},"reason":"private policy"}`
	push("approval.request", requested)
	if reply := answer("s", mainID, ""); len(received) != 0 || reply.Error == nil || reply.Error.Code != -32601 {
		t.Fatalf("unnegotiated approval: %+v, notices=%+v", reply, received)
	}
	offer := []string{mobileApprovalCapability, mobileAttachmentCapability}
	features := []string{"session.history", mobileNativeUploadMethod}
	storePolicy := &accountIOSPolicy{Name: iosStorePolicy}
	if got := negotiateMobileControls(offer, features, storePolicy, false); len(got) != 0 {
		t.Fatalf("read-only Store link obtained controls: %v", got)
	}
	if got := negotiateMobileControls(offer, features[1:], storePolicy, true); len(got) != 0 {
		t.Fatalf("Store link obtained approval without native replay: %v", got)
	}
	if got := negotiateMobileControls(offer, features, &accountIOSPolicy{Name: "ios_nano_v1"}, true); len(got) != 0 {
		t.Fatalf("Nano link obtained controls: %v", got)
	}
	b.controls = negotiateMobileControls(offer, features, storePolicy, true)
	if !slices.Equal(b.controls, []string{mobileApprovalCapability}) {
		t.Fatalf("wrong Store capabilities: %v", b.controls)
	}
	current := append(features, "session.methods")
	if got := negotiateMobileControls(offer, current, storePolicy, true); !slices.Equal(got, []string{mobileAttachmentCapability, mobileApprovalCapability}) {
		t.Fatalf("Store attachment was not negotiated with the current App Server: %v", got)
	}
	if got := negotiateMobileControls(offer, current, storePolicy, false); len(got) != 0 {
		t.Fatalf("read-only Store link obtained attachment controls: %v", got)
	}
	push("approval.request", `{"sessionId":"s","branchId":"real-branch","requestId":"grant","call":{"name":"request_resource_access","input":{"path":"/private","mode":"write","kind":"dir","reason":"resource"}}}`)
	if reply := answer("s", `["s","real-branch","approval","grant"]`, ""); reply.Error == nil || len(received) != 0 || calls.Load() != 0 {
		t.Fatalf("grant-only request was actionable on the phone: %+v", reply)
	}
	push("approval.request", strings.Replace(requested, "private draft", strings.Repeat("x", mobileHistoryBytes), 1))
	push("approval.request", requested)
	push("approval.request", `{"sessionId":"other","branchId":"child","requestId":"same","call":{"name":"echo","input":{}}}`)
	push("approval.request", `{"sessionId":"s","branchId":"child","requestId":"same","call":{"name":"echo","input":{}}}`)
	if len(received) != 2 {
		t.Fatalf("approval replay was duplicated or leaked a different session: %+v", received)
	}
	assertNotice := func(index int, method, id string) map[string]json.RawMessage {
		t.Helper()
		if len(received) <= index || received[index].Method != method {
			t.Fatalf("missing %s at index %d: %+v", method, index, received)
		}
		wire, err := json.Marshal(received[index].Params)
		var fields map[string]json.RawMessage
		if err != nil || json.Unmarshal(wire, &fields) != nil || string(fields["requestId"]) != fmt.Sprintf("%q", id) || string(fields["sessionId"]) != `"s"` {
			t.Fatalf("wrong approval identity: %s, %v", wire, err)
		}
		return fields
	}
	first := assertNotice(0, "event/permission:requested", mainID)
	if string(first["reason"]) != `""` || string(first["toolInput"]) != `"{\"path\":\"notes.txt\"}"` || string(first["options"]) != `[{"id":"allow","kind":"allow_once"},{"id":"deny","kind":"reject_once"}]` {
		t.Fatalf("incorrect card content: %+v", first)
	}
	assertNotice(1, "event/permission:requested", childID)
	for _, extra := range []string{`,"remember":true`, `,"remember":null`, `,"selectedId":"deny"`, `,"selectedId":null`} {
		if reply := answer("s", childID, extra); reply.Error == nil || reply.Error.Code != -32602 || reply.Result != nil {
			t.Fatalf("non-equivalent approval choice %s: %+v", extra, reply)
		}
	}
	for _, attempt := range []struct{ s, id string }{{"other", childID}, {"s", "unseen"}} {
		if reply := answer(attempt.s, attempt.id, ""); reply.Result != nil || reply.Error == nil {
			t.Fatalf("approval accepted outside the pending card: %+v", reply)
		}
	}
	push("approval.cancelled", `{"sessionId":"s","branchId":"real-branch","requestId":"same","reason":"cancelled"}`)
	push("approval.resolved", `{"sessionId":"s","branchId":"real-branch","requestId":"same","decision":"allow"}`)
	if notice := assertNotice(2, "event/permission:withdrawn", mainID); len(received) != 3 || notice["decision"] != nil {
		t.Fatalf("withdrawal was reported as a decision: %+v", received)
	}
	if reply := answer("s", mainID, ""); reply.Result != nil || reply.Error == nil || reply.Error.Message != errMobileApprovalMissing.Error() {
		t.Fatalf("cancelled approval reached the App Server: %+v", reply)
	}
	b.inputAuthorize = func(context.Context) error { return errors.New("revoked") }
	if reply := answer("s", childID, ""); reply.Error == nil || reply.Error.Message != errMobileControlDenied.Error() || calls.Load() != 0 {
		t.Fatalf("revoked grant reached the App Server: %+v, calls=%v", reply, calls.Load())
	}
	b.inputAuthorize = func(context.Context) error { return nil }
	reply := answer("s", childID, `,"remember":false,"selectedId":"allow"`)
	result, err := json.Marshal(reply.Result)
	if err != nil || reply.Error != nil || string(result) != `{"ok":true}` || calls.Load() != 1 || len(received) != 3 {
		t.Fatalf("reply did not acknowledge the original approval: %s, %+v, %v", result, reply, err)
	}
	push("approval.resolved", `{"sessionId":"s","branchId":"child","requestId":"same","decision":"allow"}`)
	push("approval.cancelled", `{"sessionId":"s","branchId":"child","requestId":"same","reason":"cancelled"}`)
	if notice := assertNotice(3, "event/permission:resolved", childID); len(received) != 4 || string(notice["decision"]) != `"allow"` {
		t.Fatalf("first native decision was lost: %+v", received)
	}
}
