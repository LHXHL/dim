package main

import (
	"bufio"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"io"
	"net"
	"slices"
	"strings"
	"testing"

	"github.com/google/uuid"
)

func mobileTestIntent(target mobileInputTarget, message string, steer bool) string {
	wire, _ := json.Marshal(struct {
		Target      mobileInputTarget
		Message     string
		Attachments []mobileInputAttachment `json:",omitempty"`
		Steer       bool                    `json:",omitempty"`
	}{target, message, nil, steer})
	sum := sha256.Sum256(wire)
	return hex.EncodeToString(sum[:])
}

func inputTestScript(t *testing.T, store mobileInputStore, handle func(mobileInputTestRequest, *json.Encoder)) *mobileBusiness {
	t.Helper()
	conn, native := net.Pipe()
	t.Cleanup(func() { _ = conn.Close(); _ = native.Close() })
	backend := mobileBackend{conn: conn, frames: bufio.NewScanner(conn)}
	reader, _ := backend.readFrames(t.Context())
	business := &mobileBusiness{
		reader: reader, writer: json.NewEncoder(conn), closer: conn,
		mobileRead: true, input: &store, requireDefault: true,
		historyAuthorize: func(context.Context) error { return nil }, inputAuthorize: func(context.Context) error { return nil },
		active: &mobileSubscription{v4MobileTarget: v4MobileTarget{"s", "real-branch"}},
	}
	business.directory.call = business.call
	go func() {
		defer native.Close()
		input, output := json.NewDecoder(native), json.NewEncoder(native)
		for {
			var request mobileInputTestRequest
			if input.Decode(&request) != nil {
				return
			}
			handle(request, output)
		}
	}()
	return business
}

func inputTestReply(t *testing.T, output *json.Encoder, id uint64, result, failure string) {
	t.Helper()
	wire := struct {
		Version string          `json:"jsonrpc"`
		ID      uint64          `json:"id"`
		Result  json.RawMessage `json:"result,omitempty"`
		Error   json.RawMessage `json:"error,omitempty"`
	}{Version: "2.0", ID: id}
	if failure != "" {
		wire.Error = json.RawMessage(failure)
	} else {
		wire.Result = json.RawMessage(result)
	}
	if output.Encode(wire) != nil {
		t.Error("backend reply was not written")
	}
}

func inputTestNotice(t *testing.T, output *json.Encoder, branch string) {
	t.Helper()
	frame := `{"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"s","branchId":"old","event":{"id":"default","sequence":9,"create_at":9,"type":"branch","name":"default","data":{"branch":"` + branch + `"}}}}`
	if output.Encode(json.RawMessage(frame)) != nil {
		t.Error("backend notice was not written")
	}
}

func inputTestSubmitParams(t *testing.T, request mobileInputTestRequest) v4MobileSubmit {
	t.Helper()
	var input v4MobileSubmit
	if json.Unmarshal(request.Params, &input) != nil {
		t.Fatalf("unexpected backend request: %s %s", request.Method, request.Params)
	}
	return input
}

func TestMobileInputRequiresTheDefaultBranch(t *testing.T) {
	for _, steer := range []bool{false, true} {
		name := "input"
		method, params := "session.send_input", `{"target":{"sessionId":"s","branchId":"real-branch"},"clientMessageId":"`+fixtureInputID+`","message":"late"}`
		if steer {
			name = "steer"
			method, params = "session.steer", `{"sessionId":"s","branchId":"real-branch","clientMessageId":"`+fixtureInputID+`","message":"late"}`
		}
		t.Run(name, func(t *testing.T) {
			moved := false
			business := inputTestScript(t, newMobileInputStore(t.TempDir(), accountTicket{Generation: "g"}), func(request mobileInputTestRequest, output *json.Encoder) {
				input := inputTestSubmitParams(t, request)
				if request.Method != "session.submit" || !input.RequireDefault {
					t.Errorf("submission did not require the default branch: %s %s", request.Method, request.Params)
				}
				if moved {
					return
				}
				moved = true
				inputTestNotice(t, output, "other")
				inputTestReply(t, output, request.ID, "", `{"code":-32000,"message":"The branch is no longer the Session's default","data":{"appError":"branch_not_default"}}`)
			})
			business.controls = []string{mobileSteerCapability}
			reply := business.respond(t.Context(), mobileRequest{Version: "2.0", ID: json.RawMessage(`1`), Method: method, Params: json.RawMessage(params)})
			if steer {
				if reply.Error == nil || reply.Error.Message != errMobileSteerRejected.Error() {
					t.Fatalf("steer reported a stale branch as saved: %+v", reply)
				}
				return
			}
			want := mobileInputReply{State: "notWritten", ID: fixtureInputID, Reason: "target_changed"}
			if result, ok := reply.Result.(mobileInputReply); !ok || result != want || reply.Error != nil {
				t.Fatalf("stale branch was not reported as not written: %+v", reply)
			}
		})
	}
}

func TestMobileInputKeepsTheReceiptOfASubmissionAcceptedBeforeTheMove(t *testing.T) {
	target := mobileInputTarget{SessionID: "s", BranchID: "real-branch"}
	store := newMobileInputStore(t.TempDir(), accountTicket{Generation: "g"})
	record := mobileInputRecord{
		ID: fixtureInputID, NativeID: store.nativeID(uuid.MustParse(fixtureInputID)),
		Intent:   mobileTestIntent(target, "late", false),
		Original: target, Target: v4MobileTarget{SessionID: "s", BranchID: "real-branch"}, Phase: inputSubmitting,
	}
	if err := store.save(record); err != nil {
		t.Fatal(err)
	}
	business := inputTestScript(t, store, func(request mobileInputTestRequest, output *json.Encoder) {
		input := inputTestSubmitParams(t, request)
		switch request.Method {
		case "session.submit":
			t.Fatalf("an accepted submission was sent again: %s", request.Params)
		case "session.input_lookup":
			if input.RequireDefault {
				t.Error("lookup carried the admission precondition")
			}
			inputTestReply(t, output, request.ID, `{"status":"accepted","event":{"id":"kept","type":"input","name":"message","data":{"submission_id":"`+input.UUID+`"}}}`, "")
		}
	})
	reply := inputTestCall(t, business, "session.send_input", `{"target":{"sessionId":"s","branchId":"real-branch"},"clientMessageId":"`+fixtureInputID+`","message":"late"}`)
	want := mobileInputReply{State: "accepted", ID: fixtureInputID, Session: "s", Branch: "real-branch", Event: "kept"}
	if reply != want {
		t.Fatalf("accepted receipt was lost across the default move: %+v", reply)
	}
}

func TestMobileInputRecoversARejectedSubmissionAsNotWritten(t *testing.T) {
	target := mobileInputTarget{SessionID: "s", BranchID: "real-branch"}
	store := newMobileInputStore(t.TempDir(), accountTicket{Generation: "g"})
	native := store.nativeID(uuid.MustParse(fixtureInputID))
	record := mobileInputRecord{
		ID: fixtureInputID, NativeID: native, Intent: mobileTestIntent(target, "late", false),
		Original: target, Target: v4MobileTarget{SessionID: "s", BranchID: "real-branch"}, Phase: inputSubmitting,
	}
	if err := store.save(record); err != nil {
		t.Fatal(err)
	}
	business := inputTestScript(t, store, func(request mobileInputTestRequest, output *json.Encoder) {
		input := inputTestSubmitParams(t, request)
		switch request.Method {
		case "session.input_lookup":
			inputTestReply(t, output, request.ID, `{"status":"unknown"}`, "")
		case "session.submit":
			if !input.RequireDefault || input.UUID != native.String() {
				t.Errorf("unexpected resubmission: %s", request.Params)
			}
			inputTestReply(t, output, request.ID, "", `{"code":-32000,"message":"The branch is no longer the Session's default","data":{"appError":"branch_not_default"}}`)
		}
	})
	business.eligibility = &accountIOSEligibility{ProviderID: iosProviderID, ClientPolicy: accountIOSPolicy{Name: iosStorePolicy}}
	reply := inputTestCall(t, business, "session.send_input", `{"target":{"sessionId":"s","branchId":"real-branch"},"clientMessageId":"`+fixtureInputID+`","message":"late"}`)
	want := mobileInputReply{State: "notWritten", ID: fixtureInputID, Reason: "target_changed"}
	if reply != want {
		t.Fatalf("a submission the server refused stayed unknown: %+v", reply)
	}
}

func TestMobileBackendNegotiatesRequireDefault(t *testing.T) {
	base := []string{"session.history", "session.history.latestTurn", "session.catalog", "session.catalog.sessionIds", "session.workspace.summaries", "session.attach.expectedCwd"}
	for _, features := range [][]string{base, append(slices.Clone(base), mobileRequireDefaultFeature)} {
		reply := `{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":4,"instanceId":"host","features":["` + strings.Join(features, `","`) + `"]}}`
		link := &mobileHelloFixture{ReadCloser: io.NopCloser(strings.NewReader(reply + "\n"))}
		backend, err := openMobileBackend(t.Context(), func(context.Context) (io.ReadWriteCloser, error) { return link, nil }, nil)
		if err != nil {
			t.Fatal(err)
		}
		_ = backend.conn.Close()
		want := features[len(features)-1] == mobileRequireDefaultFeature
		if backend.requireDefault != want {
			t.Fatalf("requireDefault = %t with features %v", backend.requireDefault, features)
		}
	}
}

func TestMobileInputWithoutTheFeatureOmitsTheField(t *testing.T) {
	seen := make(chan struct{})
	business := inputTestScript(t, newMobileInputStore(t.TempDir(), accountTicket{Generation: "g"}), func(request mobileInputTestRequest, output *json.Encoder) {
		input := inputTestSubmitParams(t, request)
		if input.RequireDefault {
			t.Error("a backend without the feature received requireDefault")
		}
		close(seen)
		inputTestReply(t, output, request.ID, `{"status":"accepted","event":{"id":"e","type":"input","name":"message","data":{"submission_id":"`+input.UUID+`"}}}`, "")
	})
	business.requireDefault = false
	inputTestCall(t, business, "session.send_input", `{"target":{"sessionId":"s","branchId":"real-branch"},"clientMessageId":"`+fixtureInputID+`","message":"hello"}`)
	<-seen
}
