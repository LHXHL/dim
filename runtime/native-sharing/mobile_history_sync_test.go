package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
)

func TestMobileHistoryCheckpointSurvivesReconnectDuringEmptyPage(t *testing.T) {
	dir := t.TempDir()
	workspace := filepath.Join(dir, "project")
	ticket := accountTicket{
		AccountID: "owner", ComputerID: "computer", ClientDeviceID: "app",
		AuthorizedClientID: "grant", Generation: "g1",
	}
	store := newMobileInputStore(dir, ticket)
	secret, err := loadMobileHistoryKey(t.Context(), dir)
	if err != nil {
		t.Fatal(err)
	}
	firstTokens := newMobileHistoryTokens(secret, ticket)
	const startText = `{"id":"start","sequence":5,"create_at":1720000000000,"type":"step","name":"text","data":{"request_id":"turn-request","delta":"First part"}}`
	const endText = `{"id":"end","sequence":149,"create_at":1720000000001,"type":"step","name":"text","data":{"request_id":"turn-request","delta":" and continuation"}}`
	target := v4MobileTarget{"s", "real-branch"}

	initial := inputTestBusiness(t, store, func(request mobileInputTestRequest) string {
		switch request.Method {
		case "session.catalog":
			return fmt.Sprintf(`{"sessions":[{"sessionId":"s","cwd":%q,"createdAt":1720000000000,"updatedAt":1720000000000,"closed":false,"running":true,"pendingApprovalCount":0,"pendingQuestionCount":0}]}`, workspace)
		case "session.attach":
			return fmt.Sprintf(`{"sessionId":"s","cwd":%q,"defaultBranch":{"branchId":"real-branch","sequence":100}}`, workspace)
		case "session.branches":
			return `{"branches":[{"branchId":"real-branch"}],"defaultBranchId":"real-branch"}`
		case "session.history":
			var params v4MobileHistoryParams
			if err := json.Unmarshal(request.Params, &params); err != nil || params.v4MobileTarget != target {
				t.Errorf("history used another target: %s", request.Params)
				return ""
			}
			switch {
			case params.After == nil && params.Through == nil:
				return `{"events":[` + startText + `],"through":100,"nextAfter":100,"done":true}`
			case params.After != nil && *params.After == 100 && params.Through == nil:
				return `{"events":[],"through":148,"nextAfter":124,"done":false}`
			case params.After != nil && *params.After == 124 && params.Through != nil && *params.Through == 148:
				return `{"events":[],"through":148,"nextAfter":148,"done":true}`
			}
		}
		t.Errorf("unexpected initial backend call: %s %s", request.Method, request.Params)
		return ""
	})
	initial.active = nil
	initial.input = nil
	initial.historyAuthorize = func(context.Context) error { return nil }
	initial.inputAuthorize = func(context.Context) error { return errors.New("read-only") }
	call := func(b *mobileBusiness, method string, params string) mobileResponse {
		t.Helper()
		return b.respond(t.Context(), mobileRequest{Version: "2.0", ID: json.RawMessage(`1`), Method: method, Params: json.RawMessage(params)})
	}
	if reply := call(initial, "session.history.sync", `{}`); reply.Error == nil || reply.Error.Code != -32601 {
		t.Fatalf("sync available without negotiation: %+v", reply)
	}
	initial.historyTokens = &firstTokens
	loaded := call(initial, "session.load", `{"sessionId":"s","includeCheckpoint":true}`)
	window, ok := loaded.Result.(mobileLoadReply)
	if !ok || window.BranchID != target.BranchID || window.Checkpoint == "" || len(window.Messages) != 1 {
		t.Fatalf("load did not establish an independent checkpoint: %+v", loaded)
	}
	syncParams := func(checkpoint, page string) string {
		params := mobileHistorySyncParams{v4MobileTarget: target, Checkpoint: checkpoint}
		if page != "" {
			params.Page, _ = json.Marshal(page)
		}
		raw, _ := json.Marshal(params)
		return string(raw)
	}
	empty := call(initial, "session.history.sync", syncParams(window.Checkpoint, ""))
	partial, ok := empty.Result.(mobileHistoryDelta)
	if !ok || partial.BaseCheckpoint != window.Checkpoint || partial.Checkpoint == window.Checkpoint ||
		partial.NextPage == "" || partial.Changes == nil || len(partial.Changes) != 0 {
		t.Fatalf("empty page lost progress: %+v", empty)
	}
	continued := call(initial, "session.history.sync", syncParams(partial.Checkpoint, partial.NextPage))
	pinned, ok := continued.Result.(mobileHistoryDelta)
	if !ok || pinned.BaseCheckpoint != partial.Checkpoint || pinned.Checkpoint == partial.Checkpoint || pinned.NextPage != "" || len(pinned.Changes) != 0 {
		t.Fatalf("continuation changed its pinned watermark: %+v", continued)
	}

	reopened := inputTestBusiness(t, store, func(request mobileInputTestRequest) string {
		if request.Method == "session.branches" {
			return `{"branches":[{"branchId":"real-branch"}],"defaultBranchId":"real-branch"}`
		}
		var params v4MobileHistoryParams
		if err := json.Unmarshal(request.Params, &params); err == nil && request.Method == "session.history" && params.v4MobileTarget == target {
			switch {
			case params.After != nil && *params.After == 124 && params.Through == nil:
				return `{"events":[` + endText + `],"through":149,"nextAfter":149,"done":true}`
			case params.After == nil && params.Through != nil && *params.Through == 149:
				return `{"events":[` + startText + "," + endText + `],"through":149,"nextAfter":149,"done":true}`
			case params.After != nil && *params.After == 149 && params.Through == nil:
				return `{"through":150,"nextAfter":150,"done":true,"events":[{"id":"user","sequence":150,"create_at":1720000000002,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":"Next input"}]}}}]}`
			case params.After != nil && *params.After == 150 && params.Through == nil:
				return `{"through":152,"nextAfter":152,"done":true,"events":[{"id":"delete","sequence":151,"create_at":1720000000003,"type":"input","name":"deleted","data":{"input_id":"user"}},{"id":"replacement","sequence":152,"create_at":1720000000004,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":"Edited input"}]}}}]}`
			}
		}
		t.Errorf("unexpected reconnect backend call: %s %s", request.Method, request.Params)
		return ""
	})
	reopened.active = nil
	reopened.historyAuthorize = func(context.Context) error { return nil }
	ticket.ID = "different-ticket"
	reloaded, err := loadMobileHistoryKey(t.Context(), dir)
	if err != nil {
		t.Fatal(err)
	}
	secondTokens := newMobileHistoryTokens(reloaded, ticket)
	reopened.historyTokens = &secondTokens
	expired := call(reopened, "session.history.sync", syncParams(partial.Checkpoint, partial.NextPage))
	if expired.Result != (mobileHistoryReset{"reset", "page_expired"}) {
		t.Fatalf("a continuation crossed connections: %+v", expired)
	}
	otherBranch := strings.Replace(syncParams(partial.Checkpoint, ""), "real-branch", "other", 1)
	if result := call(reopened, "session.history.sync", otherBranch); result.Result != (mobileHistoryReset{"reset", "target_changed"}) {
		t.Fatalf("a checkpoint crossed branches: %+v", result)
	}
	resumed := call(reopened, "session.history.sync", syncParams(partial.Checkpoint, ""))
	delta, ok := resumed.Result.(mobileHistoryDelta)
	if !ok || delta.BaseCheckpoint != partial.Checkpoint || delta.Checkpoint == pinned.Checkpoint ||
		delta.NextPage != "" || len(delta.Changes) != 1 || delta.Changes[0].Op != "upsert" {
		t.Fatalf("resume lost the newer row: %+v", resumed)
	}
	row := delta.Changes[0].Message
	if row.ID != window.Messages[0].ID || len(row.Parts) != 1 || row.Parts[0].Text == nil ||
		*row.Parts[0].Text != "First part and continuation" {
		t.Fatalf("assistant upsert omitted the row's previous text: %+v", row)
	}
	appended := call(reopened, "session.history.sync", syncParams(delta.Checkpoint, ""))
	appendDelta, ok := appended.Result.(mobileHistoryDelta)
	if !ok || len(appendDelta.Changes) != 1 || appendDelta.Changes[0].Message.ID != mobileMessageID(target, "user", "user") ||
		*appendDelta.Changes[0].Message.Parts[0].Text != "Next input" {
		t.Fatalf("append did not yield a complete user row: %+v", appended)
	}
	edited := call(reopened, "session.history.sync", syncParams(appendDelta.Checkpoint, ""))
	editDelta, ok := edited.Result.(mobileHistoryDelta)
	if !ok || len(editDelta.Changes) != 2 {
		t.Fatalf("edit did not yield the original removal and replacement: %+v", edited)
	}
	removed, replacement := editDelta.Changes[0], editDelta.Changes[1]
	if removed.Op != "remove" || removed.Message != nil || removed.MessageID != appendDelta.Changes[0].Message.ID ||
		replacement.Op != "upsert" || replacement.Message == nil || *replacement.Message.Parts[0].Text != "Edited input" {
		t.Fatalf("edit changed the wrong rows: %+v", editDelta)
	}
	live := mobileSubscription{v4MobileTarget: target}
	notice, err := live.project(v4MobileFact{Kind: "input_removed", InputID: "user"})
	if err != nil || notice.Method != "event/message:removed" || notice.Params != (mobileMessageRemovedNotice{target.SessionID, removed.MessageID}) {
		t.Fatalf("live removal disagreed with the history delta: %+v %v", notice, err)
	}
	ticket.Generation = "g2"
	otherGrant := newMobileHistoryTokens(secret, ticket)
	reopened.historyTokens = &otherGrant
	if result := call(reopened, "session.history.sync", syncParams(partial.Checkpoint, "")); result.Result != (mobileHistoryReset{"reset", "checkpoint_invalid"}) {
		t.Fatalf("a checkpoint crossed authorization generations: %+v", result)
	}
	reopened.historyAuthorize = func(_ context.Context) error { return errors.New("revoked") }
	if result := call(reopened, "session.history.sync", syncParams(partial.Checkpoint, "")); result.Error == nil || result.Error.Code != -32000 {
		t.Fatalf("revoked authorization was treated as a reset: %+v", result)
	}
}

func TestMobileAttachedHistoryFindsLaterReceiptsWithoutResubmitting(t *testing.T) {
	for _, scenario := range []string{"pending-steer-sync", "pending-store-older", "peer-user", "peer-insertion", "peer-sync", "peer-older"} {
		t.Run(scenario, func(t *testing.T) {
			dir := t.TempDir()
			target := v4MobileTarget{"s", "real-branch"}
			ticket := accountTicket{AccountID: "owner", ComputerID: "host", ClientDeviceID: "phone", AuthorizedClientID: "grant", Generation: "1"}
			restricted := scenario == "pending-store-older"
			if restricted {
				ticket.ClientPolicy = &accountIOSPolicy{Name: iosStorePolicy, Issuer: "https://accounts.example.test", Subject: "owner"}
			}
			store := newMobileInputStore(dir, ticket)
			clientID := "steer-without-uuid"
			if restricted {
				clientID = fixtureInputID
			}
			native, err := store.operationID(clientID, !restricted)
			if err != nil {
				t.Fatal(err)
			}
			const event = `{"id":"saved","sequence":2,"create_at":8,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":"continue"}]}}}`
			original := fmt.Sprintf(`"event":{"id":"saved","type":"input","name":"message","data":{"submission_id":%q}}`, native.String())
			var submissions, lookups atomic.Int32
			backend := func(r mobileInputTestRequest) string {
				switch r.Method {
				case "session.submit":
					if submissions.Add(1) != 1 {
						t.Errorf("duplicate submission: %s", r.Params)
					}
					if scenario == "pending-steer-sync" {
						return `{"code":-32000,"message":"unknown","data":{"appError":"submission_unknown"}}`
					}
					return `{` + original + `}`
				case "session.input_lookup":
					var params v4MobileInputLookup
					if json.Unmarshal(r.Params, &params) != nil || params != (v4MobileInputLookup{target, native.String()}) {
						t.Errorf("wrong lookup: %s", r.Params)
					}
					if lookups.Add(1) == 1 && restricted {
						return `{"status":"accepted",` + original + `}`
					}
					return `{"status":"accepted","executionAuthorized":true,` + original + `}`
				case "session.history":
					return `{"events":[` + event + `],"through":2,"nextAfter":2,"done":true}`
				default:
					t.Errorf("unexpected request: %s", r.Method)
					return ""
				}
			}
			attached := inputTestBusiness(t, store, backend)
			head := uint64(1)
			attached.active.history.through = &head
			attached.active.clientIDs = make(mobileClientIDs)
			attached.controls = []string{mobileSteerCapability}
			sender := attached
			if strings.HasPrefix(scenario, "peer-") {
				sender = inputTestBusiness(t, newMobileInputStore(dir, ticket), backend)
				sender.controls = attached.controls
			}
			if restricted {
				sender.eligibility = &accountIOSEligibility{ProviderID: "managed", Owner: "owner/1", ClientPolicy: *ticket.ClientPolicy}
				reply := inputTestCall(t, sender, "session.send_input", fmt.Sprintf(`{"target":{"sessionId":"s","branchId":"real-branch"},"clientMessageId":%q,"message":"continue"}`, clientID))
				if reply.State != "unknown" {
					t.Fatalf("expected pending execution, got %+v", reply)
				}
			} else {
				reply := callMobileControl(t, sender, "session.steer", fmt.Sprintf(`{"sessionId":"s","branchId":"real-branch","clientMessageId":%q,"message":"continue"}`, clientID))
				if (reply.Error != nil) != (scenario == "pending-steer-sync") {
					t.Fatalf("steer: %+v", reply)
				}
			}
			var gotID, gotClient string
			switch {
			case strings.HasSuffix(scenario, "-sync"):
				secret, err := loadMobileHistoryKey(t.Context(), dir)
				if err != nil {
					t.Fatal(err)
				}
				tokens := newMobileHistoryTokens(secret, ticket)
				attached.historyTokens = &tokens
				attached.historyAuthorize = attached.inputAuthorize
				params, _ := json.Marshal(mobileHistorySyncParams{v4MobileTarget: target, Checkpoint: tokens.seal(mobileHistoryPosition{v4MobileTarget: target, After: 1})})
				reply := callMobileControl(t, attached, "session.history.sync", string(params))
				delta, ok := reply.Result.(mobileHistoryDelta)
				if !ok || len(delta.Changes) != 1 || delta.Changes[0].Message == nil {
					t.Fatalf("sync: %+v", reply)
				}
				row := delta.Changes[0].Message
				gotID, gotClient = row.ID, row.ClientMessageID
			case strings.HasSuffix(scenario, "-older"):
				var nativeEvent productEvent
				if err := json.Unmarshal([]byte(event), &nativeEvent); err != nil {
					t.Fatal(err)
				}
				fact, err := nativeEvent.fact()
				if err != nil {
					t.Fatal(err)
				}
				rows, err := mobileHistoryRows(target, []v4MobileFact{fact}, 0)
				if err != nil {
					t.Fatal(err)
				}
				attached.active.history = mobileHistoryCursor{through: &head, name: "cut", done: true, older: rows}
				reply := callMobileControl(t, attached, "session.messages.load_older", `{"sessionId":"s","beforeMessageId":"cut"}`)
				page, ok := reply.Result.(mobileLoadReply)
				if !ok || len(page.Messages) != 1 {
					t.Fatalf("load_older: %+v", reply)
				}
				gotID, gotClient = page.Messages[0].ID, page.Messages[0].ClientMessageID
			default:
				fact := event
				if scenario == "peer-insertion" {
					attached.active.steers = map[string]bool{"saved": true}
					fact = `{"id":"consumed","sequence":3,"create_at":9,"type":"input","name":"consumed","data":{"input_id":"saved"}}`
				}
				wire := `{"sessionId":"s","branchId":"real-branch","event":` + fact + `}`
				if err := attached.bufferNotice(mobileBackendMessage{Method: "session.event", Params: json.RawMessage(wire)}); err != nil {
					t.Fatal(err)
				}
				err := attached.flushNotices(t.Context(), func(notice mobileNotification) error {
					switch n := notice.Params.(type) {
					case mobileUserNotice:
						gotID, gotClient = n.Message.ID, n.Message.ClientMessageID
					case mobileSteerNotice:
						gotID, gotClient = n.MessageID, n.ClientMessageID
					}
					return nil
				})
				if err != nil {
					t.Fatal(err)
				}
			}
			want := map[string]int32{"pending-steer-sync": 1, "pending-store-older": 2}[scenario]
			if gotID != mobileMessageID(target, "user", "saved") || gotClient != clientID || submissions.Load() != 1 || lookups.Load() != want {
				t.Fatalf("message=%q client=%q submissions=%d lookups=%d", gotID, gotClient, submissions.Load(), lookups.Load())
			}
		})
	}
}
