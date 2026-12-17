package main

import (
	"bytes"
	"context"
	"crypto/aes"
	"crypto/cipher"
	"crypto/ecdh"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/gorilla/websocket"
)

// These fixtures were produced with GitLab's Node crypto derivation and frame format.
const mobileFixtureKey = "a19dde73038ab80466273b48977b2dad48cb17b79e2b02c7500a17153b17e1dd"
const mobileFixturePing = "0000000c000102030405060708090a0b583de33ae8025d8a06855837767ebf5d4e3e99c5108339fe409d80c955b58961cfa47f0c81146363010cf0cdec3b24eeb8a4a549d11e24d3d2e789ecf1a009fa666c0d1a8c4c3f20"
const mobileFixturePair = `{"jsonrpc":"2.0","id":0,"method":"rcp.pair","params":{"publicKey":"D6poTtKIZ7l/Smot7l34zpdOdrcBjj8iocTPJnhXDyA=","capabilities":["input_accepted_v1","host_message_chunks_v1"]}}`

func TestAccountRelayAddressUsesTicketScheme(t *testing.T) {
	for _, test := range []struct {
		address string
		want    string
	}{
		{"https://relay.example.test/base", "wss://relay.example.test/base/connect/ticket?role=daemon&ticket=ticket"},
		{"wss://relay.example.test", "wss://relay.example.test/connect/ticket?role=daemon&ticket=ticket"},
		{"http://127.0.0.1:8080", "ws://127.0.0.1:8080/connect/ticket?role=daemon&ticket=ticket"},
		{"http://relay.example.test", ""},
		{"https://relay.example.test/base?query=1", ""},
		{"https://user:password@relay.example.test", ""},
	} {
		got, err := (accountTicket{ID: "ticket", Relay: test.address}).relayAddress("daemon")
		if got != test.want || (err == nil) != (test.want != "") {
			t.Errorf("relay address %q: %q, %v", test.address, got, err)
		}
	}
}

func TestMobileRelayTicketHandshake(t *testing.T) {
	for _, name := range []string{"paired", iosStorePolicy, "ineligible before hello", "incomplete restricted App Server", "other key", "invalid encryption", "non-ping first request", "revoked", "incompatible App Server", "re-paired during hello", "cancelled during final authorization"} {
		t.Run(name, func(t *testing.T) {
			ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
			defer cancel()
			mounted := make(chan *websocket.Conn, 1)
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.URL.Path != "/relay/connect/fixed-mobile-ticket" || r.URL.Query().Get("role") != "daemon" || r.URL.Query().Get("ticket") != "fixed-mobile-ticket" {
					t.Error("relay did not mount the daemon role for the ticket")
					http.NotFound(w, r)
					return
				}
				upgrader := websocket.Upgrader{}
				ws, err := upgrader.Upgrade(w, r, nil)
				if err != nil {
					t.Error(err)
					return
				}
				mounted <- ws
			}))
			defer server.Close()
			host, err := ecdh.X25519().NewPrivateKey(bytes.Repeat([]byte{17}, 32))
			if err != nil {
				t.Fatal(err)
			}
			phone, err := ecdh.X25519().NewPrivateKey(bytes.Repeat([]byte{34}, 32))
			if err != nil {
				t.Fatal(err)
			}
			ticket := accountTicket{ID: "fixed-mobile-ticket", AccountID: "owner", ComputerID: "computer", AuthorizedClientID: "grant", ClientDeviceID: "installation", Generation: "g2", ClientKey: phone.PublicKey().Bytes(), HostKey: host.PublicKey().Bytes(), Relay: "ws" + strings.TrimPrefix(server.URL, "http") + "/relay", ExpiresAt: time.Now().Add(5 * time.Second)}
			restricted := knownIOSPolicy(name) || name == "ineligible before hello" || name == "incomplete restricted App Server"
			source := ordinarySource
			var checkPolicy mobilePolicyCheck
			var policyRevoked atomic.Bool
			if restricted {
				source = restrictedSource
				policy := name
				if !knownIOSPolicy(policy) {
					policy = iosStorePolicy
				}
				ticket.ClientPolicy = &accountIOSPolicy{Name: policy, Issuer: "https://accounts.example.test", Subject: "owner"}
				checkPolicy = func(context.Context) (accountIOSEligibility, error) {
					if name == "ineligible before hello" || policyRevoked.Load() {
						return accountIOSEligibility{}, errIOSMobilePolicy
					}
					return accountIOSEligibility{Owner: "fixture", ClientPolicy: *ticket.ClientPolicy, ProviderID: "dimcode-api-oauth", AllowedModels: []string{"m1"}}, nil
				}
			}
			paired := name == "paired" || knownIOSPolicy(name)
			receiver, err := mountMobileRelay(ctx, ticket, host)
			if err != nil {
				t.Fatal(err)
			}
			defer receiver.socket.Close()
			ws := <-mounted
			defer ws.Close()
			ws.SetReadDeadline(ticket.ExpiresAt)
			ws.SetWriteDeadline(ticket.ExpiresAt)
			block, err := aes.NewCipher(mobileHex(t, mobileFixtureKey))
			if err != nil {
				t.Fatal(err)
			}
			key, err := cipher.NewGCM(block)
			if err != nil {
				t.Fatal(err)
			}
			read := func() string {
				t.Helper()
				kind, frame, err := ws.ReadMessage()
				if err != nil {
					t.Fatal(err)
				}
				if kind != websocket.BinaryMessage || len(frame) < 32 || !bytes.Equal(frame[:4], []byte{0, 0, 0, 12}) {
					t.Fatal("expected an encrypted RCP frame")
				}
				plaintext, err := key.Open(nil, frame[4:16], frame[16:], nil)
				if err != nil {
					t.Fatal(err)
				}
				return string(plaintext)
			}
			var checked, opened, promoted atomic.Int32
			var rePaired atomic.Bool
			closed := make(chan error, 1)
			backendClosed := make(chan error, 1)
			catalogReached := make(chan struct{})
			releaseCatalog := make(chan struct{})
			helloStarted, finishHello, finalAuthorization := make(chan struct{}), make(chan struct{}), make(chan struct{})
			dial := func(context.Context) (io.ReadWriteCloser, error) {
				attempt := opened.Add(1)
				local, app := net.Pipe()
				if name == iosStorePolicy && attempt == 1 {
					go mobileFixtureBackend(t, app, "discovery", backendClosed, func() {}, func() {})
					return local, nil
				}
				go mobileFixtureBackend(t, app, name, backendClosed, func() {
					if name == "re-paired during hello" {
						close(helloStarted)
						select {
						case <-finishHello:
						case <-ctx.Done():
						}
					}
				}, func() {
					close(catalogReached)
					select {
					case <-releaseCatalog:
					case <-ctx.Done():
					}
				})
				return local, nil
			}

			pluginContext, stopPlugin := context.WithCancel(ctx)
			defer stopPlugin()
			plugin := &mobilePlugin{
				ctx: pluginContext, cancel: stopPlugin, active: make(map[string]*mobilePluginConnection), dial: dial,
				admission: mobileAdmissionService{Check: func(check context.Context, _ mobileAdmissionRequest) (mobileAdmissionReply, error) {
					if checkPolicy == nil {
						return mobileAdmissionReply{}, nil
					}
					eligible, err := checkPolicy(check)
					return mobileAdmissionReply{Eligibility: &eligible}, err
				}},
			}
			go func() {
				closed <- receiver.serve(ctx, func(check context.Context) error {
					attempt := checked.Add(1)
					if name == "revoked" || rePaired.Load() {
						return errors.New("grant no longer current")
					}
					if name == "cancelled during final authorization" && attempt == 2 {
						close(finalAuthorization)
						<-check.Done()
					}
					return nil
				}, func(open context.Context) (*mobileRelayBusiness, error) {
					opened, err := plugin.Open(open, mobilePluginOpen{
						AdmissionID: "fixture", Source: source, Input: restricted, AccountID: ticket.AccountID, ComputerID: ticket.ComputerID,
						DeviceID: ticket.ClientDeviceID, GrantID: ticket.AuthorizedClientID, Generation: ticket.Generation,
					})
					if err != nil {
						return nil, err
					}
					return &mobileRelayBusiness{
						ping: opened.Ping,
						receive: func(ctx context.Context, frame json.RawMessage) error {
							return plugin.Receive(ctx, mobilePluginFrame{opened.mobilePluginConnectionID, frame})
						},
						next: func(ctx context.Context) (mobilePluginNext, error) {
							return plugin.Next(ctx, opened.mobilePluginConnectionID)
						},
						close: func() {
							closeCtx, cancel := context.WithTimeout(context.Background(), time.Second)
							defer cancel()
							_ = plugin.Close(closeCtx, opened.mobilePluginConnectionID)
						},
					}, nil
				}, func(firstPing func() error) error {
					if err := firstPing(); err != nil {
						return err
					}
					promoted.Add(1)
					return nil
				})
			}()

			pair := mobileFixturePair
			if name == iosStorePolicy {
				pair = strings.Replace(pair, `"input_accepted_v1"`, `"input_accepted_v1","ios_execution_policy_v1"`, 1)
			}
			if name == "other key" {
				pair = strings.Replace(pair, "D6po", "A6po", 1)
			}
			if err := ws.WriteMessage(websocket.TextMessage, []byte(pair)); err != nil {
				t.Fatal(err)
			}
			if name != "other key" {
				if reply := read(); reply != `{"jsonrpc":"2.0","id":0,"result":{"ok":true}}` {
					t.Fatalf("unexpected pair reply %s", reply)
				}
				if name == "paired" {
					if err := ws.WriteMessage(websocket.TextMessage, []byte(pair)); err != nil {
						t.Fatal(err)
					}
					if reply := read(); reply != `{"jsonrpc":"2.0","id":0,"result":{"ok":true}}` {
						t.Fatalf("unexpected pair retry reply %s", reply)
					}
				}
				if checked.Load() != 0 || opened.Load() != 0 {
					t.Fatal("pairing text alone opened a business connection")
				}
				ping := mobileHex(t, mobileFixturePing)
				if name == "invalid encryption" {
					ping[len(ping)-1] ^= 1
				}
				if name == "non-ping first request" {
					prefix := []byte{0, 0, 0, 12, 0x11, 0x22, 0x33, 0x44, 0, 0, 0, 0, 0, 0, 0, 0}
					ping = key.Seal(prefix, prefix[4:], []byte(`{"jsonrpc":"2.0","id":3,"method":"session.send_input","params":{}}`), nil)
				}
				if err := ws.WriteMessage(websocket.BinaryMessage, ping); err != nil {
					t.Fatal(err)
				}
			}
			switch name {
			case "re-paired during hello":
				select {
				case <-helloStarted:
				case <-ctx.Done():
					t.Fatal("App Server hello did not start")
				}
				rePaired.Store(true)
				close(finishHello)
			case "cancelled during final authorization":
				select {
				case <-finalAuthorization:
				case <-ctx.Done():
					t.Fatal("the host did not recheck authorization after hello")
				}
				cancel()
			}
			if paired {
				var ping struct {
					ID     int
					Result struct {
						OK              bool
						HostTimeMs      int64
						ProtocolVersion int
						Capabilities    []string
					}
				}
				if err := json.Unmarshal([]byte(read()), &ping); err != nil || ping.ID != 3 || !ping.Result.OK || ping.Result.HostTimeMs <= 0 || ping.Result.ProtocolVersion != 2 || !slices.Equal(ping.Result.Capabilities, mobileBusinessPing(restricted, false, false).Capabilities) {
					t.Fatalf("unexpected authenticated ping: %+v %v", ping, err)
				}
				prefix := []byte{0, 0, 0, 12, 0x11, 0x22, 0x33, 0x44, 0, 0, 0, 0, 0, 0, 0, 0}
				frame := key.Seal(prefix, prefix[4:], []byte(`{"jsonrpc":"2.0","id":"write","method":"session.send_input","params":{}}`), nil)
				if err := ws.WriteMessage(websocket.BinaryMessage, frame); err != nil {
					t.Fatal(err)
				}
				if reply := read(); reply != `{"jsonrpc":"2.0","id":"write","error":{"code":-32601,"message":"Method not found"}}` {
					t.Fatalf("unexpected unsupported-method reply %s", reply)
				}
				send := func(id byte, method string, params string) {
					t.Helper()
					prefix[15] = id
					body := fmt.Appendf(nil, `{"jsonrpc":"2.0","id":%d,"method":%q,"params":%s}`, id, method, params)
					frame := key.Seal(prefix, prefix[4:], body, nil)
					if err := ws.WriteMessage(websocket.BinaryMessage, frame); err != nil {
						t.Fatal(err)
					}
				}
				call := func(id byte, method string, params string) []byte {
					send(id, method, params)
					return []byte(read())
				}
				var workspaces struct {
					ID     int
					Result mobileWorkspaceList
				}
				if err := json.Unmarshal(call(4, "workspace.list", `{"includeTerminalSessions":true}`), &workspaces); err != nil || workspaces.ID != 4 || len(workspaces.Result.Workspaces) != 1 {
					t.Fatalf("encrypted workspace list: %+v %v", workspaces, err)
				}
				root := workspaces.Result.Workspaces[0]
				if name == iosStorePolicy {
					const id = "a6a285e6-2b40-4cd8-88f5-a64fce7d9e8e"
					params := fmt.Sprintf(`{"clientMessageId":%q,"message":"keep this draft","target":{"workspaceId":%q}}`, id, root.ID)
					var reply mobileResponse
					if err := json.Unmarshal(call(14, "session.send_input", params), &reply); err != nil ||
						reply.Error == nil || reply.Error.Code != -32601 || reply.Result != nil {
						t.Fatalf("Store write was not rejected before dispatch: %+v %v", reply, err)
					}
				}
				var sessions struct {
					ID     int
					Result mobileSessionList
				}
				params := fmt.Sprintf(`{"workspaceRootHash":%q}`, root.RootHash)
				send(5, "session.list", params)
				select {
				case <-catalogReached:
				case <-ctx.Done():
					t.Fatal("encrypted catalog request did not reach the backend")
				}
				var activePing struct {
					ID     int
					Result mobilePing
				}
				if err := json.Unmarshal(call(11, "rcp.ping", `{}`), &activePing); err != nil || activePing.ID != 11 || !activePing.Result.OK {
					t.Fatalf("ping blocked behind backend catalog: %+v %v", activePing, err)
				}
				close(releaseCatalog)
				if err := json.Unmarshal([]byte(read()), &sessions); err != nil || sessions.ID != 5 || len(sessions.Result.Sessions) != 1 ||
					sessions.Result.Sessions[0].ID != "session-fixture" || sessions.Result.Sessions[0].RootHash != root.RootHash {
					t.Fatalf("encrypted scoped session list: %+v %v", sessions, err)
				}
				modelParams := fmt.Sprintf(`{"projectId":%q,"workspaceRootHash":%q,"endpointId":"native-computer","refresh":true}`, "native-computer:"+root.ID, root.RootHash)
				modelWire := call(11, "model.list", modelParams)
				var models struct {
					ID     int
					Result mobileModelList
				}
				if err := json.Unmarshal(modelWire, &models); err != nil || models.ID != 11 || bytes.Contains(modelWire, []byte("owner-only")) {
					t.Fatalf("encrypted model catalog: %+v %v", models, err)
				}
				if restricted {
					if len(models.Result.Providers) != 1 || models.Result.Providers[0].ID != "dimcode-api-oauth" ||
						!slices.Equal(models.Result.Providers[0].EnabledModelIDs, []string{"m1"}) {
						t.Fatalf("restricted catalog exposed an unentitled model or provider: %+v", models)
					}
				} else if len(models.Result.Providers) != 2 || !slices.Equal(models.Result.Providers[0].EnabledModelIDs, []string{"m1", "m2"}) {
					t.Fatalf("unrestricted catalog lost provider or model rows: %+v", models)
				}
				var wrongWorkspace mobileResponse
				if err := json.Unmarshal(call(12, "model.list", `{"workspaceRoot":"/owner-only"}`), &wrongWorkspace); err != nil ||
					wrongWorkspace.Error == nil || wrongWorkspace.Error.Code != -32602 {
					t.Fatalf("accepted a phone-supplied host path: %+v %v", wrongWorkspace, err)
				}
				for i, params := range []string{`{"cursor":"owner-native-cursor"}`, `{"workspaceRootHash":null}`, `{"workspaceRootHash":""}`} {
					var rejection mobileResponse
					if err := json.Unmarshal(call(byte(8+i), "session.list", params), &rejection); err != nil ||
						rejection.Error == nil || rejection.Error.Code != -32602 || rejection.Result != nil {
						t.Fatalf("invalid scope reached the encrypted directory: %+v %v", rejection, err)
					}
				}
				for i, method := range []string{"submit", "session.create_and_submit"} {
					var rejection mobileResponse
					if err := json.Unmarshal(call(byte(6+i), method, `{"message":"keep this draft"}`), &rejection); err != nil ||
						rejection.Error == nil || rejection.Error.Code != -32602 || !strings.Contains(rejection.Error.Message, "read-only") {
						t.Fatalf("%s response did not confirm a pre-write rejection: %+v %v", method, rejection, err)
					}
				}
				if restricted {
					policyRevoked.Store(true)
					send(15, "workspace.list", `{}`)
				} else {
					cancel()
				}
			}
			if !paired || restricted {
				ws.SetReadDeadline(time.Now().Add(time.Second))
				_, _, err := ws.ReadMessage()
				var timeout net.Error
				if err == nil || errors.As(err, &timeout) && timeout.Timeout() {
					t.Fatalf("a failed handshake did not close the link: %v", err)
				}
			}
			select {
			case <-closed:
			case <-time.After(time.Second):
				t.Fatal("relay did not close after cancellation or unsuccessful admission")
			}
			wantChecked, wantOpened := int32(0), int32(0)
			switch name {
			case iosStorePolicy:
				wantOpened, wantChecked = 2, 2
			case "paired", "re-paired during hello", "cancelled during final authorization":
				wantOpened = 1
				wantChecked = 2
			case "incompatible App Server", "incomplete restricted App Server":
				wantOpened = 1
				wantChecked = 1
			case "revoked", "ineligible before hello":
				wantChecked = 1
			}
			if checked.Load() != wantChecked || opened.Load() != wantOpened || (promoted.Load() == 1) != paired {
				t.Fatal("unexpected grant or App Server access")
			}
			for range wantOpened {
				select {
				case err := <-backendClosed:
					if err != nil {
						t.Fatal(err)
					}
				case <-time.After(time.Second):
					t.Fatal("relay did not release its App Server connection")
				}
			}
		})
	}
}

func mobileHex(t *testing.T, value string) []byte {
	t.Helper()
	data, err := hex.DecodeString(value)
	if err != nil {
		t.Fatal(err)
	}
	return data
}

func mobileFixtureBackend(t *testing.T, conn net.Conn, name string, closed chan<- error, duringHello, duringCatalog func()) {
	t.Helper()
	defer conn.Close()
	decoder := json.NewDecoder(conn)
	var hello struct {
		ID     int
		Method string
		Params struct {
			ProtocolVersion         int
			ClientKind              string
			SubmissionAuthorization *v4ExecutionAuthorization
		}
	}
	if err := decoder.Decode(&hello); err != nil || hello.ID != 1 || hello.Method != "hello" || hello.Params.ProtocolVersion != 4 || hello.Params.ClientKind != "other" {
		closed <- errors.New("expected a separate App Server v4 hello")
		return
	}
	if name == iosStorePolicy && (hello.Params.SubmissionAuthorization == nil || hello.Params.SubmissionAuthorization.Claims.ClientPolicy.Name != iosStorePolicy) ||
		(name == "paired" || name == "discovery") && hello.Params.SubmissionAuthorization != nil {
		closed <- errors.New("local connection did not match the approved policy")
		return
	}
	duringHello()
	reply := `{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":4,"instanceId":"local","features":["provider.models.query"]}}`
	if knownIOSPolicy(name) {
		reply = strings.Replace(reply, `["provider.models.query"]`, `["provider.models.query","session.history.display.portable","session.catalog","session.catalog.sessionIds","session.workspace.summaries","session.attach.expectedCwd"]`, 1)
	}
	if name == iosStorePolicy {
		reply = strings.Replace(reply, `"session.attach.expectedCwd"]`, `"session.attach.expectedCwd","session.create","session.submit","session.input_lookup"]`, 1)
	}
	if name == "discovery" || knownIOSPolicy(name) {
		reply = strings.Replace(reply, "provider.models.query", `session.submit.authorization.binding","provider.models.query`, 1)
	}
	if name == "incompatible App Server" {
		reply = strings.Replace(reply, `"protocolVersion":4`, `"protocolVersion":3`, 1)
	}
	if _, err := conn.Write([]byte(reply + "\n")); err != nil {
		closed <- err
		return
	}
	workspace, err := filepath.Abs("fixture-project")
	if err != nil {
		closed <- err
		return
	}
	paired := name == "paired" || knownIOSPolicy(name)
	for {
		var request struct {
			ID     int
			Method string
			Params struct {
				Cwd            string
				SelectableOnly bool
				Limit          int
				After          *mobileModelTarget
			}
		}
		if err := decoder.Decode(&request); err != nil {
			closed <- nil
			return
		}
		var result string
		switch {
		case paired && request.Method == "session.workspace.summaries" && request.ID == 2:
			result = fmt.Sprintf(`{"workspaces":[{"cwd":%q,"nonAcpSessionCount":1}]}`, workspace)
		case paired && request.Method == "session.catalog" && request.ID == 3 && request.Params.Cwd == workspace:
			duringCatalog()
			result = fmt.Sprintf(`{"sessions":[{"sessionId":"session-fixture","cwd":%q,"createdAt":1720000000000,"updatedAt":1720000000000,"closed":false,"running":false,"pendingApprovalCount":0,"pendingQuestionCount":0}]}`, workspace)
		case paired && request.Method == mobileModelQuery && request.Params.SelectableOnly && request.Params.Limit == 128 && request.ID == 4 && request.Params.After == nil:
			result = `{"models":[{"providerId":"dimcode-api-oauth","providerName":"Fixture","model":{"id":"m1","name":"Model 1","config":{"internal":"owner-only"}}}],"next":{"providerId":"dimcode-api-oauth","modelId":"m1"}}`
		case paired && request.Method == mobileModelQuery && request.Params.SelectableOnly && request.Params.Limit == 128 && request.ID == 5 &&
			request.Params.After != nil && *request.Params.After == (mobileModelTarget{"dimcode-api-oauth", "m1"}):
			result = `{"models":[{"providerId":"dimcode-api-oauth","providerName":"Fixture","model":{"id":"m2","name":"Model 2"}},{"providerId":"other","providerName":"Other","model":{"id":"m1","name":"Other 1"}}],"next":null}`
		default:
			closed <- errors.New("unexpected method reached the private App Server")
			return
		}
		if _, err := fmt.Fprintf(conn, `{"jsonrpc":"2.0","id":%d,"result":%s}`+"\n", request.ID, result); err != nil {
			closed <- err
			return
		}
	}
}

func TestMobileReadCapabilitiesRequireTheFullNativeReadContract(t *testing.T) {
	features := []string{"session.history.display.portable", "session.catalog", "session.catalog.sessionIds", "session.workspace.summaries", "session.attach.expectedCwd"}
	for i, missing := range features {
		t.Run(missing, func(t *testing.T) {
			partial := append(append([]string{}, features[:i]...), features[i+1:]...)
			ping := mobileBusinessPing(mobileBackendCanRead(partial), false, false)
			if len(ping.Capabilities) != 1 || ping.Capabilities[0] != "dim.app-server.v4" {
				t.Fatalf("missing %s, but ping enabled reads: %v", missing, ping.Capabilities)
			}
		})
	}
	ping := mobileBusinessPing(mobileBackendCanRead(features), false, false)
	if strings.Join(ping.Capabilities, ",") != "dim.app-server.v4,workspace_catalog_v1,workspace_catalog_page_v1,workspace_terminal_sessions_v1,session_catalog_page_v1,session_load_summary_v1,workspace_root_path_v1" {
		t.Fatalf("unexpected capabilities for a ready read-only host: %v", ping.Capabilities)
	}
}
func TestMobileCancelledOpenReleasesLateConnection(t *testing.T) {
	ctx, stop := context.WithTimeout(t.Context(), 5*time.Second)
	defer stop()
	hostPipe, bridge := net.Pipe()
	defer hostPipe.Close()
	defer bridge.Close()
	deadline, _ := ctx.Deadline()
	_ = bridge.SetDeadline(deadline)
	host := &mobileHostProcess{
		writer: json.NewEncoder(hostPipe), done: make(chan struct{}),
		pending: make(map[uint64]chan mobileRuntimeMessage),
		grants:  make(map[string]func(context.Context, bool) (mobileAdmissionReply, error)),
	}
	go func() {
		defer close(host.done)
		host.read(ctx, hostPipe, nil)
	}()
	closed := make(chan error, 2)
	var backend net.Conn
	plugin := &mobilePlugin{
		ctx: ctx, cancel: stop, active: make(map[string]*mobilePluginConnection),
		admission: mobileAdmissionService{Check: func(context.Context, mobileAdmissionRequest) (mobileAdmissionReply, error) {
			return mobileAdmissionReply{}, nil
		}},
		dial: func(context.Context) (io.ReadWriteCloser, error) {
			local, app := net.Pipe()
			backend = app
			go mobileFixtureBackend(t, app, "paired", closed, func() {}, func() {})
			return local, nil
		},
	}
	defer plugin.shutdown(t.Context())
	decoder := json.NewDecoder(bridge)
	request := mobilePluginOpen{Source: ordinarySource, AccountID: "account", ComputerID: "host", DeviceID: "phone", GrantID: "grant", Generation: "g1"}
	open, cancel := context.WithCancel(ctx)
	defer cancel()
	failed := make(chan error, 1)
	go func() {
		_, err := host.open(open, ctx, request, func(context.Context, bool) (mobileAdmissionReply, error) { return mobileAdmissionReply{}, nil })
		failed <- err
	}()
	var call struct {
		ID      uint64           `json:"id"`
		Method  string           `json:"method"`
		Request mobilePluginOpen `json:"request"`
	}
	if err := decoder.Decode(&call); err != nil || call.Method != "open" {
		t.Fatalf("open: %v %+v", err, call)
	}
	opened, err := plugin.Open(ctx, call.Request)
	if err != nil {
		t.Fatal(err)
	}
	cancel()
	select {
	case err := <-failed:
		if !errors.Is(err, context.Canceled) {
			t.Fatalf("abandoned open: %v", err)
		}
	case <-ctx.Done():
		t.Fatal("host waited for an abandoned open")
	}
	result, _ := json.Marshal(opened)
	if err := json.NewEncoder(bridge).Encode(mobileRuntimeMessage{Type: "reply", ID: call.ID, OK: true, Result: result}); err != nil {
		t.Fatal(err)
	}
	var release struct {
		Method  string                   `json:"method"`
		Request mobilePluginConnectionID `json:"request"`
	}
	if err := decoder.Decode(&release); err != nil || release.Method != "close" || release.Request.ID != opened.ID {
		t.Fatalf("late open was not reclaimed: %v %+v", err, release)
	}
	if err := plugin.Close(ctx, release.Request); err != nil {
		t.Fatal(err)
	}
	select {
	case err := <-closed:
		if err != nil {
			t.Fatal(err)
		}
	case <-ctx.Done():
		t.Fatal("abandoned backend stayed open")
	}
	if plugin.connection(opened.ID) != nil {
		t.Fatal("abandoned open retained its slot")
	}
	request.AdmissionID = "next"
	next, err := plugin.Open(ctx, request)
	if err != nil {
		t.Fatal(err)
	}
	active := plugin.connection(next.ID)
	if err := backend.Close(); err != nil {
		t.Fatal(err)
	}
	select {
	case <-active.done:
		if plugin.connection(next.ID) != nil {
			t.Fatal("disconnected backend retained its slot")
		}
	case <-ctx.Done():
		t.Fatal("worker outlived the backend")
	}
}
