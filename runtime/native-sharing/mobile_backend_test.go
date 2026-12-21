package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"slices"
	"strings"
	"testing"
)

type mobileHelloFixture struct {
	io.ReadCloser
	bytes.Buffer
}

func (f *mobileHelloFixture) Read(p []byte) (int, error) { return f.ReadCloser.Read(p) }

func TestMobileRestrictedLinkBindsOnItsOnlyHello(t *testing.T) {
	const ordinary = `"session.history","session.history.latestTurn","session.catalog","session.catalog.sessionIds","session.workspace.summaries","session.attach.expectedCwd","session.create","session.submit","session.input_lookup","session.methods","native.uploadSessionFile"`
	const bound = ordinary + `,"session.submit.authorization.binding"`
	const writable = bound + `,"session.submit.authorization"`
	for _, tc := range []struct {
		name, features          string
		readOnly, reject, write bool
	}{
		{"binding rejected", "", false, true, false},
		{"missing confirmation", ordinary, false, true, false},
		{"read only cannot gain writes", writable, true, true, false},
		{"read only confirmed", bound, true, false, false},
		{"provider unavailable", bound, false, false, false},
		{"authorized", writable, false, false, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			auth := (&accountIOSEligibility{ProviderID: iosProviderID, Owner: "owner", ClientPolicy: accountIOSPolicy{Name: iosStorePolicy, Issuer: "issuer", Subject: "subject"}}).authorization()
			auth.ReadOnly = tc.readOnly
			reply := fmt.Sprintf(`{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":4,"instanceId":"host","features":[%s]}}`, tc.features)
			if tc.features == "" {
				reply = `{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"rejected"}}`
			}
			link := &mobileHelloFixture{ReadCloser: io.NopCloser(strings.NewReader(reply + "\n"))}
			dial := func(context.Context) (io.ReadWriteCloser, error) {
				if link.Len() != 0 {
					t.Fatal("unexpected second connection")
				}
				return link, nil
			}
			b, err := openMobileBackend(t.Context(), dial, auth)
			if (err != nil) != tc.reject {
				t.Fatalf("unexpected handshake result: %v", err)
			}
			var request struct {
				Method string
				Params struct {
					Features                []string
					SubmissionAuthorization *v4ExecutionAuthorization
				}
			}
			if json.Unmarshal(link.Bytes(), &request) != nil || request.Method != "hello" || !slices.Contains(request.Params.Features, mobileBindingFeature) ||
				request.Params.SubmissionAuthorization == nil || *request.Params.SubmissionAuthorization != *auth {
				t.Fatalf("expected a single bound handshake: %s", link.Bytes())
			}
			if err != nil {
				return
			}
			defer b.conn.Close()
			if b.authorization != auth || !b.mobileRead || b.iosInput != tc.write {
				t.Fatal("unexpected restricted access")
			}
			controls := negotiateMobileControls([]string{mobileAttachmentCapability, mobileModelSelectCapability}, b.features, &auth.Claims.ClientPolicy, b.mobileInput && b.iosInput)
			if slices.Contains(controls, mobileAttachmentCapability) != tc.write || slices.Contains(controls, mobileModelSelectCapability) {
				t.Fatalf("unexpected controls: %v", controls)
			}
		})
	}
}

func TestMobileRestrictedUploadRejectsAChangedInstanceBeforeSendingHeader(t *testing.T) {
	auth := &v4ExecutionAuthorization{ProviderID: iosProviderID}
	backend := mobileBackend{instanceID: "host", authorization: auth, iosInput: true, features: []string{mobileNativeUploadMethod}}
	const reply = `{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":4,"instanceId":"replacement","features":["session.submit.authorization.binding","session.submit.authorization","native.uploadSessionFile"]}}`
	channel := &mobileHelloFixture{ReadCloser: io.NopCloser(strings.NewReader(reply + "\n"))}
	upload := backend.importFile(func(context.Context) (io.ReadWriteCloser, error) { return channel, nil })
	_, sent, err := upload(t.Context(), mobileNativeUploadHeader{"s", "test.txt", 1, false}, strings.NewReader("x"), func(context.Context) error { return nil })
	var request mobileInputTestRequest
	if err == nil || sent || json.Unmarshal(channel.Bytes(), &request) != nil || request.Method != "hello" {
		t.Fatalf("expected rejection before upload header, got %s, %v", channel.Bytes(), err)
	}
}
