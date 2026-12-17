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

func TestMobileRestrictedHostNegotiation(t *testing.T) {
	const common = `"provider.models.query","session.catalog","session.catalog.sessionIds","session.workspace.summaries","session.attach.expectedCwd","session.create","session.submit","session.input_lookup","session.methods","native.uploadSessionFile"`
	const current = `"session.history.display.portable","session.submit.authorization.binding"`
	const legacy = `"session.history.mobile"`
	const store = legacy + `,"session.submit.store"`
	const writable = current + `,"session.submit.authorization"`
	authorization := (&accountIOSEligibility{ProviderID: "dimcode-api-oauth", Owner: "owner", ClientPolicy: accountIOSPolicy{Name: iosStorePolicy, Issuer: "issuer", Subject: "subject"}}).authorization()
	for _, tc := range []struct {
		name, offer, bound    string
		reject, write, upload bool
	}{
		{"old read only", legacy, "", false, false, false},
		{"old Store", store, "", false, true, false},
		{"old Store attachments", store + `,"session.submit.store.attachments"`, "", false, true, true},
		{"ordinary submit alone", `"session.history.display.portable"`, "", true, false, false},
		{"mixed without binding", store + `,"session.history.display.portable"`, "", true, false, false},
		{"binding rejected", current, "reject", true, false, false},
		{"missing binding confirmation", current, store, true, false, false},
		{"changed instance", current, "restart", true, false, false},
		{"new read only", current, current, false, false, false},
		{"new authorized", current, writable, false, true, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var links []*mobileHelloFixture
			dial := func(context.Context) (io.ReadWriteCloser, error) {
				instance, features := "host", tc.offer
				if len(links) > 0 {
					if len(links) > 1 || tc.bound == "" {
						t.Fatal("unexpected fallback connection")
					}
					features = tc.bound
					if tc.bound == "restart" {
						instance, features = "other", writable
					}
				}
				reply := fmt.Sprintf(`{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":4,"instanceId":%q,"features":[%s,%s]}}`, instance, common, features)
				if features == "reject" {
					reply = `{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"rejected"}}`
				}
				link := &mobileHelloFixture{ReadCloser: io.NopCloser(strings.NewReader(reply + "\n"))}
				links = append(links, link)
				return link, nil
			}
			b, err := openMobileBackend(t.Context(), dial, authorization)
			if (err != nil) != tc.reject || (len(links) == 2) != (tc.bound != "") {
				t.Fatalf("opened %d links: %v", len(links), err)
			}
			for i, link := range links {
				var request struct {
					Method string
					Params struct {
						Features                []string
						SubmissionAuthorization *v4ExecutionAuthorization
					}
				}
				if json.Unmarshal(link.Bytes(), &request) != nil || request.Method != "hello" || !slices.Contains(request.Params.Features, mobileBindingFeature) {
					t.Fatalf("unexpected handshake or business request: %s", link.Bytes())
				}
				auth := request.Params.SubmissionAuthorization
				if i == 0 && auth != nil || i == 1 && (auth == nil || *auth != *authorization) {
					t.Fatal("incorrect grant binding")
				}
			}
			if err != nil {
				return
			}
			defer b.conn.Close()
			if b.authorization != authorization || !b.mobileRead || b.iosInput != tc.write {
				t.Fatal("unexpected restricted access")
			}
			controls := negotiateMobileControls([]string{mobileAttachmentCapability, mobileModelSelectCapability}, b.features, &authorization.Claims.ClientPolicy, b.mobileInput && b.iosInput)
			if slices.Contains(controls, mobileAttachmentCapability) != tc.upload || slices.Contains(controls, mobileModelSelectCapability) {
				t.Fatalf("unexpected controls: %v", controls)
			}
		})
	}
}

func TestMobileLegacyTransferRequiresStoreAttachmentSupportOnBothConnections(t *testing.T) {
	auth := (&accountIOSEligibility{ProviderID: "dimcode-api-oauth", Owner: "owner", ClientPolicy: accountIOSPolicy{Name: iosStorePolicy, Issuer: "issuer", Subject: "subject"}}).authorization()
	backend := mobileBackend{instanceID: "host", legacy: true, authorization: auth, iosInput: true, features: []string{mobileNativeUploadMethod, legacyStoreAttachments}}
	const reply = `{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":4,"instanceId":"host","features":["session.history.mobile","session.submit.store","native.uploadSessionFile"]}}`
	channel := &mobileHelloFixture{ReadCloser: io.NopCloser(strings.NewReader(reply + "\n"))}
	upload := backend.importFile(func(context.Context) (io.ReadWriteCloser, error) { return channel, nil })
	_, sent, err := upload(t.Context(), mobileNativeUploadHeader{"s", "test.txt", 1, false}, strings.NewReader("x"), func(context.Context) error { return nil })
	var request mobileInputTestRequest
	if err == nil || sent || json.Unmarshal(channel.Bytes(), &request) != nil || request.Method != "hello" {
		t.Fatalf("expected rejection before upload header, got %s, %v", channel.Bytes(), err)
	}
}
