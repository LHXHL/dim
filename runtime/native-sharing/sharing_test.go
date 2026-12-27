package main

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"crypto/x509"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"testing"
	"testing/synctest"
	"time"

	"github.com/arcships/rutis-network/link/tcp"
)

func TestPairingSurvivesRouteAndNameChangesButNotTokenReset(t *testing.T) {
	server, client := t.TempDir(), t.TempDir()
	initial, err := readSettings(server)
	if err != nil || initial.Enabled {
		t.Fatal("a new installation must be off", err)
	}
	before, err := mutate(server, "enable", "")
	if err != nil {
		t.Fatal(err)
	}
	proof := before.Identity.credential()
	for _, endpoint := range []string{"office.local:7443", "office.test:7443"} {
		if err = (known{}).remember(client, route{"lan", endpoint}, "Office", devicePairing{Credential: proof}); err != nil {
			t.Fatal(err)
		}
	}
	saved, err := readKnown(client)
	if err != nil || len(saved.Devices) != 1 || len(saved.Devices[encoding.EncodeToString(proof.Pin)].Routes) != 2 {
		t.Fatal("two verified routes must share one credential", err)
	}
	renamed, err := mutate(server, "rename", "Desk")
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(renamed.Identity.Secret, proof.Secret) {
		t.Fatal("renaming changed the credential")
	}
	reset, err := mutate(server, "reset", "")
	if err != nil {
		t.Fatal(err)
	}
	newCred := reset.Identity.credential()
	if !bytes.Equal(proof.Pin, newCred.Pin) || bytes.Equal(proof.Secret, newCred.Secret) {
		t.Fatal("reset must rotate the secret and retain the identity", err)
	}
}

func TestLANRoutesNameTheInterfaceThatOwnsThem(t *testing.T) {
	owners := map[string]map[string]bool{}
	ifaces, err := net.Interfaces()
	if err != nil {
		t.Fatal(err)
	}
	for _, i := range ifaces {
		addrs, _ := i.Addrs()
		for _, a := range addrs {
			if ip, _, err := net.ParseCIDR(a.String()); err == nil {
				if owners[ip.String()] == nil {
					owners[ip.String()] = map[string]bool{}
				}
				owners[ip.String()][i.Name] = true
			}
		}
	}
	routes := addresses(&net.TCPAddr{IP: net.IPv4zero, Port: 7443})
	if len(routes) == 0 {
		t.Skip("no interface publishes a global unicast address")
	}
	for _, route := range routes {
		host, port, err := net.SplitHostPort(route.Address)
		if err != nil || port != "7443" {
			t.Fatalf("route %q is not host:port", route.Address)
		}
		if route.Interface == "" || !owners[host][route.Interface] {
			t.Fatalf("route %q names %q, which owns it: %v", route.Address, route.Interface, owners[host])
		}
	}
	loopback := addresses(&net.TCPAddr{IP: net.IPv4(127, 0, 0, 1), Port: 7443})
	if len(loopback) != 1 || loopback[0].Address != "127.0.0.1:7443" || loopback[0].Interface != "" {
		t.Fatalf("a bound loopback address must stay unnamed: %+v", loopback)
	}
}

func TestReassignedAddressResolvesToItsCurrentComputer(t *testing.T) {
	dir := t.TempDir()
	r := route{"lan", "desk:7443"}
	pair := func(k known) devicePairing {
		t.Helper()
		id, err := newIdentity()
		if err != nil {
			t.Fatal(err)
		}
		p := devicePairing{Credential: id.credential()}
		if err := k.remember(dir, r, "Desk", p); err != nil {
			t.Fatal(err)
		}
		return p
	}
	original := pair(known{})
	before, err := readKnown(dir)
	if err != nil {
		t.Fatal(err)
	}
	if err := forget(dir, "desk:7443"); err != nil {
		t.Fatal(err)
	}
	if err := before.remember(dir, r, "Desk", original); err == nil {
		t.Fatal("an in-flight reconnect restored a forgotten computer")
	}
	replacement := pair(known{})
	if err := before.remember(dir, r, "Desk", original); err == nil {
		t.Fatal("a stale connection replaced the new association")
	}
	k, err := readKnown(dir)
	if err != nil {
		t.Fatal(err)
	}
	pin, _, err := resolveTarget("Desk", savedDevices(k), "")
	if err != nil || pin != encoding.EncodeToString(replacement.Credential.Pin) || len(k.Devices) != 1 {
		t.Fatalf("name must select the current address owner: %q, %v", pin, err)
	}
}

func TestDiscoveredAddressesStaySeparateUntilPairing(t *testing.T) {
	candidates := []device{
		{Name: "office", Routes: []route{{"lan", "192.0.2.8:9100"}}},
		{Name: "office", Routes: []route{{"tailscale", "100.64.1.1"}}},
		{Name: "office-1", Routes: []route{{"lan", "192.0.2.9:9200"}}},
	}
	labelDevices(candidates)
	if candidates[0].Label != "office-2" || candidates[1].Label != "office-3" || candidates[2].Label != "office-1" {
		t.Fatal("numbered names must preserve the advertised name of the third computer")
	}
	pin, routes, err := resolveTarget("192.0.2.8", candidates, "")
	if err != nil || pin != "" || len(routes) != 1 || routes[0] != candidates[0].Routes[0] {
		t.Fatalf("manual IP must select only the discovered endpoint, without granting identity: %v %v", routes, err)
	}
	candidates = append(candidates, device{Name: "another", Routes: []route{{"lan", "192.0.2.8:9200"}}})
	if _, _, err = resolveTarget("192.0.2.8", candidates, ""); err == nil {
		t.Fatal("a shared IP selected one of two unpaired instances")
	}
}

func TestForgetRequiresOneSavedIdentityAcrossNamesAndMethods(t *testing.T) {
	home := t.TempDir()
	dir := filepath.Join(home, "sharing")
	if err := mkdirPrivate(dir); err != nil {
		t.Fatal(err)
	}
	remember := func(name string, r route) string {
		t.Helper()
		id, err := newIdentity()
		if err != nil {
			t.Fatal(err)
		}
		cred := id.credential()
		if err := (known{}).remember(dir, r, name, devicePairing{Credential: cred}); err != nil {
			t.Fatal(err)
		}
		return encoding.EncodeToString(cred.Pin)
	}
	first := remember("office", route{"lan", "192.0.2.1:9000"})
	second := remember("workstation", route{"lan", "office:7443"})
	saved, err := readKnown(dir)
	if err != nil {
		t.Fatal(err)
	}
	if err := saved.remember(dir, route{"example", "office"}, "workstation", saved.Devices[second].devicePairing); err != nil {
		t.Fatal(err)
	}
	store := filepath.Join(dir, "devices.json")
	before, err := os.ReadFile(store)
	if err != nil {
		t.Fatal(err)
	}
	for _, cmd := range []string{"forget", "connect"} {
		err := run(t.Context(), []string{"--home", home, cmd, "office"})
		if err == nil || !strings.Contains(err.Error(), "multiple computers match") || !strings.Contains(err.Error(), "workstation") || strings.Contains(err.Error(), ":9000") {
			t.Fatalf("%s: %v", cmd, err)
		}
	}
	after, err := os.ReadFile(store)
	if err != nil || !bytes.Equal(after, before) {
		t.Fatal("ambiguous selection modified a pairing", err)
	}
	if err := run(t.Context(), []string{"--home", home, "forget", "192.0.2.1"}); err != nil {
		t.Fatal(err)
	}
	k, err := readKnown(dir)
	if err != nil || len(k.Devices) != 1 || k.Devices[second].Name != "workstation" {
		t.Fatalf("forget by IP did not remove only %s: %v", first, err)
	}
	if err := run(t.Context(), []string{"--home", home, "forget", "example://office"}); err != nil {
		t.Fatal(err)
	}
}

func TestAmbiguousOrUnrecognizedRememberedDevicesCannotBeUsedOrOverwritten(t *testing.T) {
	id, err := newIdentity()
	if err != nil {
		t.Fatal(err)
	}
	c := id.credential()
	wire, err := json.Marshal(c)
	if err != nil {
		t.Fatal(err)
	}
	for label, data := range map[string]string{
		"repeated route":      fmt.Sprintf(`{"version":3,"devices":{%q:{"name":"Desk","credential":%s,"routes":[{"type":"lan","endpoint":"desk:7443"},{"type":"lan","endpoint":"desk:7443"}]}}}`, encoding.EncodeToString(c.Pin), wire),
		"wrong stored pin":    fmt.Sprintf(`{"version":3,"devices":{"wrong":{"name":"Desk","credential":%s}}}`, wire),
		"unsupported version": `{"version":4,"devices":{}}`,
	} {
		t.Run(label, func(t *testing.T) {
			home := t.TempDir()
			dir := filepath.Join(home, "sharing")
			if err := os.Mkdir(dir, 0700); err != nil {
				t.Fatal(err)
			}
			path := filepath.Join(dir, "devices.json")
			if err := os.WriteFile(path, []byte(data), 0600); err != nil {
				t.Fatal(err)
			}
			if err := run(t.Context(), []string{"--home", home, "known"}); err == nil {
				t.Fatal("invalid stored identities became available")
			}
			if err := (known{}).remember(dir, route{"lan", "desk:7443"}, "Desk", devicePairing{Credential: c}); err == nil {
				t.Fatal("a new pairing overwrote an unreadable store")
			}
			after, err := os.ReadFile(path)
			if err != nil || string(after) != data {
				t.Fatal("invalid stored identities were modified", err)
			}
		})
	}
}

func TestPairingCodesExpireAndCanBeRedeemedOnceAcrossConnections(t *testing.T) {
	dir := t.TempDir()
	s, err := mutate(dir, "enable", "")
	if err != nil {
		t.Fatal(err)
	}
	gen := s.Identity.generation()
	start := func(code string) (*pairOfferState, pairProof) {
		t.Helper()
		offer, session, err := offerPairing(dir, gen, "lan")
		if err != nil || offer.Error != "" {
			t.Fatalf("offer: %s %v", offer.Error, err)
		}
		proof, _, err := (pairInput{Code: code}).answer(offer)
		if err != nil {
			t.Fatal(err)
		}
		return session, proof
	}
	issue := func() string {
		t.Helper()
		c, err := issuePairingCode(dir)
		if err != nil {
			t.Fatal(err)
		}
		return c.Code
	}
	old, oldProof := start(issue())
	code := issue()
	if r, err := old.redeem(oldProof); err != nil || r.Error != "pairing-code-invalid" {
		t.Fatal("replaced offer remained valid", err)
	}
	first, p1 := start(code)
	second, p2 := start(code)
	observed := make(chan error, 1)
	started := make(chan struct{})
	go func() {
		close(started)
		for range 32 {
			settings, err := readSettings(dir)
			if err != nil {
				observed <- err
				return
			}
			if settings.Grant != nil && settings.Grant.Code != code {
				observed <- errors.New("observed a different grant during redemption")
				return
			}
		}
		observed <- nil
	}()
	<-started
	results := make(chan pairReply, 2)
	for pending, proof := range map[*pairOfferState]pairProof{first: p1, second: p2} {
		go func() {
			reply, err := pending.redeem(proof)
			if err != nil {
				t.Error(err)
			}
			results <- reply
		}()
	}
	a, b := <-results, <-results
	if (len(a.Sealed) > 0) == (len(b.Sealed) > 0) {
		t.Fatal("exactly one of two clients must claim the code")
	}
	if err := <-observed; err != nil {
		t.Fatal("reading settings during redemption", err)
	}
	stored, err := readSettings(dir)
	if err != nil || stored.Grant != nil {
		t.Fatal("a new reader must see that the pairing code was spent", err)
	}
	t.Run("a failed directory sync does not release the credential", func(t *testing.T) {
		if runtime.GOOS == "windows" || os.Geteuid() == 0 {
			t.Skip("requires unprivileged Unix directory permissions")
		}
		pending, proof := start(issue())
		if err := os.Chmod(dir, 0300); err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() {
			if err := os.Chmod(dir, 0700); err != nil {
				t.Error(err)
			}
		})
		reply, err := pending.redeem(proof)
		if !errors.Is(err, os.ErrPermission) || len(reply.Sealed) != 0 {
			t.Fatal("redemption must withhold the credential when persistence fails", err)
		}
		stored, err := readSettings(dir)
		if err != nil || stored.Grant != nil {
			t.Fatal("expected the spent state to have been renamed before the sync failed", err)
		}
	})
	synctest.Test(t, func(t *testing.T) {
		expired, proof := start(issue())
		time.Sleep(time.Until(expired.grant.ExpiresAt))
		if r, err := expired.redeem(proof); err != nil || r.Error != "pairing-code-invalid" {
			t.Fatal("expired exchange was accepted", err)
		}
		if o, _, err := offerPairing(dir, gen, "lan"); err != nil || o.Error != "pairing-code-invalid" {
			t.Fatal("expired code started a new exchange", err)
		}
	})
	code = issue()
	normalized, port, err := parsePairingCode(strings.ToLower(strings.ReplaceAll(code, "-", "")))
	if err != nil || normalized != code || port != 0 {
		t.Fatal("typed code must accept lowercase and optional separators")
	}
	wrong := "0000-0000-0000"
	if code == wrong {
		wrong = "1111-1111-1111"
	}
	for range 8 {
		pending, proof := start(wrong)
		r, err := pending.redeem(proof)
		if err != nil || r.Error != "pairing-code-invalid" {
			t.Fatal("invalid code was accepted", err)
		}
	}
	if o, _, err := offerPairing(dir, gen, "lan"); err != nil || o.Error != "pairing-code-invalid" {
		t.Fatal("attempt limit did not invalidate code", err)
	}
}

func TestMethodSwitchPreservesTheOtherListenerAndFencesOldReaders(t *testing.T) {
	dir := t.TempDir()
	old, err := mutate(dir, "enable", "")
	if err != nil || old.Version != 2 {
		t.Fatal("expected a legacy shared switch")
	}
	generation := old.Identity.generation()
	if _, err = issuePairingCode(dir); err != nil {
		t.Fatal(err)
	}
	updated, err := mutate(dir, "method-off", "lan")
	if err != nil || updated.Version != 3 || updated.admissionError(generation, "lan") != "sharing-disabled" || updated.admissionError(generation, "tailscale") != "" {
		t.Fatal("method switch did not preserve Tailscale access")
	}
	offer, _, err := offerPairing(dir, generation, "lan")
	if err != nil || offer.Error != "sharing-disabled" {
		t.Fatal("disabled LAN accepted enrollment")
	}
	offer, _, err = offerPairing(dir, generation, "tailscale")
	if err != nil || offer.Error != "" {
		t.Fatal("enabled Tailscale lost the pending pairing")
	}
}

func TestUpgradingSharingRequiresFreshPairingAndKeepsTheComputerIdentity(t *testing.T) {
	dir := t.TempDir()
	old, err := newIdentity()
	if err != nil {
		t.Fatal(err)
	}
	legacy := struct {
		Identity identity `json:"identity"`
		Enabled  bool     `json:"enabled"`
		Name     string   `json:"name"`
	}{old, true, "Office"}
	if err = save(filepath.Join(dir, "sharing.json"), legacy); err != nil {
		t.Fatal(err)
	}
	before := old.credential()
	token := "DIM1-" + encoding.EncodeToString(before.Pin) + "-" + encoding.EncodeToString(before.Secret)
	if _, _, err = parsePairingCode(token); !errors.Is(err, errCredential) {
		t.Fatal("legacy token must prompt for a new pairing code", err)
	}
	if err = os.WriteFile(filepath.Join(dir, "devices.json"), []byte(`{"version":2,"devices":{"old":{"token":"DIM1-legacy"}}}`), 0600); err != nil {
		t.Fatal(err)
	}
	devices, err := readKnown(dir)
	if err != nil || len(devices.Devices) != 0 {
		t.Fatal("legacy devices must be rediscovered", err)
	}
	if _, err = os.Stat(filepath.Join(dir, "devices.json")); !errors.Is(err, os.ErrNotExist) {
		t.Fatal("legacy credentials still on disk", err)
	}
	s, err := readSettings(dir)
	if err != nil {
		t.Fatal(err)
	}
	after := s.Identity.credential()
	if !bytes.Equal(before.Pin, after.Pin) || bytes.Equal(before.Secret, after.Secret) || !s.Enabled || s.Name != "Office" {
		t.Fatal("upgrade must preserve the computer and revoke its old credential")
	}
	reloaded, err := readSettings(dir)
	if err != nil || !bytes.Equal(reloaded.Identity.Secret, after.Secret) {
		t.Fatal("upgrade must rotate the credential once", err)
	}
}

func TestLANEnrollmentChecksProofKeyIssuerAndReset(t *testing.T) {
	server := t.TempDir()
	s, err := mutate(server, "enable", "")
	if err != nil {
		t.Fatal(err)
	}
	ca, err := s.Identity.lanIssuer()
	if err != nil {
		t.Fatal(err)
	}
	_, key, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	csr, err := x509.CreateCertificateRequest(rand.Reader, &x509.CertificateRequest{}, key)
	if err != nil {
		t.Fatal(err)
	}
	request := enrollmentRequest{Operation: "enroll", Secret: s.Identity.Secret, CSR: csr}
	var binding *tcp.ChannelBinding
	issue := func(r enrollmentRequest) enrollmentReply {
		t.Helper()
		reply, err := s.Identity.enroll(r, ca.cert.Raw, binding)
		if err != nil {
			t.Fatal(err)
		}
		return reply
	}
	reply := issue(request)
	client := lanCertificate{Issuer: reply.Issuer, Leaf: reply.Certificate, Seed: key.Seed()}
	if err := client.validate(); err != nil {
		t.Fatal(err)
	}
	other := client
	other.Seed = make([]byte, ed25519.SeedSize)
	if other.validate() == nil {
		t.Fatal("client accepted a certificate for another key")
	}
	damaged := request
	damaged.CSR = bytes.Clone(csr)
	damaged.CSR[len(csr)-1] ^= 1
	if issue(damaged).Error != "admission-malformed" {
		t.Fatal("invalid CSR was accepted")
	}
	bound := enrollmentRequest{Operation: boundEnrollment, CSR: csr}
	dir := t.TempDir()
	dial := registrationSessions{row: t.Context(), cfg: registrationConfig{ExchangeDir: dir}}
	pending := enrollmentRequest{Operation: boundEnrollment, Secret: s.Identity.Secret, CSR: csr}
	for _, binding = range []*tcp.ChannelBinding{nil, {Type: "other", Data: make([]byte, 32)}, {Type: "tls-exporter", Data: make([]byte, 31)}} {
		if err := save(filepath.Join(dir, "request.json"), pending); err != nil {
			t.Fatal(err)
		}
		if _, err := dial.Open(t.Context(), tcp.Far{ChannelBinding: binding}); !errors.Is(err, admissionRefusal("channel-binding-unavailable")) {
			t.Fatalf("client opened bound enrollment without a usable exporter: %v", err)
		}
		if issue(bound).Error != "channel-binding-unavailable" {
			t.Fatal("bound enrollment requires the RFC 9266 exporter")
		}
	}
	binding = &tcp.ChannelBinding{Type: "tls-exporter", Data: make([]byte, 32)}
	if err := save(filepath.Join(dir, "request.json"), pending); err != nil {
		t.Fatal(err)
	}
	bound = enrollmentRequest{}
	near, err := dial.Open(t.Context(), tcp.Far{ChannelBinding: binding, Send: func(frame []byte) error {
		return json.Unmarshal(frame, &bound)
	}, Close: func(tcp.CloseReason) {}})
	if err != nil {
		t.Fatal(err)
	}
	defer near.End(t.Context(), tcp.CloseReason{})
	if bound.Operation != boundEnrollment || len(bound.Secret) != 0 || len(issue(bound).Certificate) == 0 {
		t.Fatal("client must authorize the CSR with a connection proof alone")
	}
	bound.CSR = damaged.CSR
	if issue(bound).Error != "admission-denied" {
		t.Fatal("enrollment proof must cover the submitted CSR")
	}
	bound.CSR = csr
	bound.Secret = s.Identity.Secret
	if issue(bound).Error != "admission-denied" {
		t.Fatal("bound enrollment accepted a reusable secret")
	}
	s, err = mutate(server, "reset", "")
	if err != nil {
		t.Fatal(err)
	}
	ca, err = s.Identity.lanIssuer()
	if err != nil {
		t.Fatal(err)
	}
	if issue(request).Error != "admission-denied" {
		t.Fatal("old credential could still enroll")
	}
	client.Issuer = ca.cert.Raw
	if client.validate() == nil {
		t.Fatal("new issuer accepted an old certificate")
	}
}

func TestTerminalHandoffRejectsPublishedEndpointAfterExitOrDeadline(t *testing.T) {
	dir := t.TempDir()
	if err := save(filepath.Join(dir, "target.json"), terminalAdmission{Target: &targetInfo{Name: "Desk", WorkingDirectory: dir}}); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "ready"), nil, 0600); err != nil {
		t.Fatal(err)
	}
	h := linkHost{dir: dir, done: make(chan struct{})}
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	if _, err := h.waitForTerminal(ctx, dir); !errors.Is(err, context.Canceled) {
		t.Fatalf("expired route accepted: %v", err)
	}
	close(h.done)
	if _, err := h.waitForTerminal(t.Context(), dir); !errors.Is(err, net.ErrClosed) {
		t.Fatalf("closed route accepted: %v", err)
	}
}

type liveRegistrationRow struct {
	context.Context
	done chan struct{}
}

func (row liveRegistrationRow) Done() <-chan struct{} { return row.done }

func TestRegistrationSessionsReleaseResourcesWhileTheRowRemainsLive(t *testing.T) {
	dir := t.TempDir()
	st, err := mutate(dir, "enable", "")
	if err != nil {
		t.Fatal(err)
	}
	synctest.Test(t, func(t *testing.T) {
		row := liveRegistrationRow{context.Background(), make(chan struct{})}
		s := registrationSessions{row: row, cfg: registrationConfig{Method: "lan", SettingsDir: dir, Generation: st.Identity.generation(), Port: 7444}, pending: make(map[*registrationPeer]struct{})}
		open := func() (net.Conn, <-chan error) {
			t.Helper()
			peer, listener := net.Pipe()
			done, err := tcp.Open(row, listener, tcp.Sessions{Open: s.Open})
			if err != nil {
				t.Fatal(err)
			}
			return peer, done
		}
		exchange := func(peer net.Conn, request enrollmentRequest) enrollmentReply {
			t.Helper()
			frame, err := json.Marshal(request)
			if err != nil {
				t.Fatal(err)
			}
			if _, err = peer.Write(binary.BigEndian.AppendUint32(nil, uint32(len(frame)))); err != nil {
				t.Fatal(err)
			}
			if _, err = peer.Write(frame); err != nil {
				t.Fatal(err)
			}
			var size uint32
			if err := binary.Read(peer, binary.BigEndian, &size); err != nil {
				t.Fatal(err)
			}
			reply := enrollmentReply{}
			if err := json.NewDecoder(io.LimitReader(peer, int64(size))).Decode(&reply); err != nil {
				t.Fatal(err)
			}
			return reply
		}
		idle, expired := open()
		defer idle.Close()
		left, ended := open()
		left.Close()
		if err := <-ended; err != nil {
			t.Fatal(err)
		}
		rejected, ended := open()
		if reply := exchange(rejected, enrollmentRequest{Operation: "enroll"}); reply.Error != "admission-denied" || reply.Port != 0 {
			t.Fatalf("unexpected enrollment refusal: %+v", reply)
		}
		rejected.Close()
		if err := <-ended; err != nil {
			t.Fatal(err)
		}
		time.Sleep(9 * time.Second)
		other, ended := open()
		time.Sleep(2 * time.Second)
		select {
		case err := <-expired:
			if err != nil {
				t.Fatal(err)
			}
		default:
			t.Fatal("idle enrollment stayed open after its deadline")
		}
		if reply := exchange(other, enrollmentRequest{Operation: "locate"}); reply.Error != "" || reply.Port != 7444 {
			t.Fatalf("another enrollment was interrupted: %+v", reply)
		}
		other.Close()
		if err := <-ended; err != nil {
			t.Fatal(err)
		}
	})
}

func TestConcurrentLoadAndReplaceSucceeds(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "state.json")
	missing := filepath.Join(dir, "missing.json")
	var absent struct{ Seq int }
	if err := load(missing, &absent); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("missing file must report os.ErrNotExist, got %v", err)
	}
	type payload struct {
		Seq int `json:"seq"`
	}
	if err := save(path, payload{Seq: 1}); err != nil {
		t.Fatal(err)
	}
	const iterations = 120
	errCh := make(chan error, 8)
	var wg sync.WaitGroup
	wg.Add(1)
	go func() {
		defer wg.Done()
		for i := 1; i <= iterations; i++ {
			var err error
			if i%2 == 0 {
				err = writeJSON(path, payload{Seq: i}, replaceDurably)
			} else {
				err = save(path, payload{Seq: i})
			}
			if err != nil {
				errCh <- fmt.Errorf("write %d: %w", i, err)
				return
			}
		}
	}()
	for range 4 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for i := 0; i < iterations; i++ {
				var got payload
				if err := load(path, &got); err != nil {
					errCh <- fmt.Errorf("read %d: %w", i, err)
					return
				}
				if got.Seq < 1 || got.Seq > iterations {
					errCh <- fmt.Errorf("unexpected decoded seq %d", got.Seq)
					return
				}
			}
		}()
	}
	wg.Wait()
	close(errCh)
	for err := range errCh {
		t.Fatal(err)
	}
}

func TestAvailableDevicesKeepsTailscaleWithReasonWhenUnavailable(t *testing.T) {
	t.Setenv("TS_AUTHKEY", "")
	t.Setenv("TS_AUTH_KEY", "")
	dir := t.TempDir()
	st := settings{}
	st.Tailnet.Node = "picker"
	result, err := availableDevices(t.Context(), dir, st, nil, false)
	if err != nil {
		t.Fatal(err)
	}
	var tailscale *methodState
	var lan *methodState
	for i := range result.MethodStates {
		switch result.MethodStates[i].ID {
		case "tailscale":
			tailscale = &result.MethodStates[i]
		case "lan":
			lan = &result.MethodStates[i]
		}
	}
	if tailscale == nil {
		t.Fatalf("tailscale must remain in methodStates when unavailable: %+v", result)
	}
	if tailscale.Available || tailscale.Reason != "tsnet-auth-required" {
		t.Fatalf("unexpected tailscale method state: %+v", *tailscale)
	}
	if lan == nil || !lan.Available || lan.Reason != "" {
		t.Fatalf("unexpected lan method state: %+v", lan)
	}
	foundMethod := false
	for _, id := range result.Methods {
		if id == "tailscale" {
			foundMethod = true
		}
	}
	if !foundMethod {
		t.Fatalf("tailscale must remain in methods when unavailable: %+v", result.Methods)
	}
}

func TestTunnelErrorReasonMapsFixedTokens(t *testing.T) {
	cases := []struct {
		name string
		err  error
		want string
	}{
		{"tailscaled", errTailscaledUnavailable, "tailscaled-unavailable"},
		{"expired", errNodeKeyExpired, "node-key-expired"},
		{"not-ready", errTailnetNotReady, "tailnet-not-ready"},
		{"tsnet-auth", errTsnetAuthRequired, "tsnet-auth-required"},
		{"ipv6", errTailnetIPv6, "tailscale-ipv6-unsupported"},
		{"invalid-address", errTailnetAddress, "tailscale-invalid-address"},
		{"needs-config", errTailnetAllow, "needs-config"},
		{"pin-mismatch", errPinMismatch, "pin-mismatch"},
		{"incompatible", fmt.Errorf("%w: pairing protocol is unavailable", errTailnetIncompatible), "tailscale-incompatible"},
		{"sharing-disabled", admissionRefusal("sharing-disabled"), "sharing-disabled"},
		{"dns", classifyTailnetLinkError("lookup missing.ts.net: no such host", nil), "tailscale-host-not-found"},
		{"unreachable", classifyTailnetLinkError("ECONNREFUSED", nil), "tailscale-unreachable"},
		{"joined", errors.Join(errors.New("other"), errTailscaledUnavailable), "tailscaled-unavailable"},
		{"unknown", errors.New("unexpected failure"), ""},
	}
	for _, tc := range cases {
		if got := tunnelErrorReason(tc.err); got != tc.want {
			t.Fatalf("%s: got reason %q, want %q", tc.name, got, tc.want)
		}
	}
}

func TestTunnelConnectReturnsStructuredTailscaleReason(t *testing.T) {
	t.Setenv("TS_AUTHKEY", "")
	t.Setenv("TS_AUTH_KEY", "")
	dir := t.TempDir()
	if _, err := mutate(dir, "tailscale-backend", "picker"); err != nil {
		t.Fatal(err)
	}
	err := connect(t.Context(), dir, "tailscale://office.ts.net", false, true, nil, &tunnelRequest{Code: "2345-6789-ABCD", StructuredError: true})
	if !errors.Is(err, errTsnetAuthRequired) {
		t.Fatalf("expected errTsnetAuthRequired, got %v", err)
	}
	if got := tunnelErrorReason(err); got != "tsnet-auth-required" {
		t.Fatalf("got reason %q, want tsnet-auth-required", got)
	}
	ipv6Err := connect(t.Context(), dir, "tailscale://[fd7a:115c:a1e0::1]", false, false, nil, &tunnelRequest{StructuredError: true})
	if !errors.Is(ipv6Err, errTailnetIPv6) {
		t.Fatalf("expected errTailnetIPv6, got %v", ipv6Err)
	}
	if got := tunnelErrorReason(ipv6Err); got != "tailscale-ipv6-unsupported" {
		t.Fatalf("got reason %q, want tailscale-ipv6-unsupported", got)
	}
}
