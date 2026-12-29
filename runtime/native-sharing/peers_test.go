package main

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"encoding/binary"
	"encoding/json"
	"errors"
	"io"
	"net"
	"os"
	"path/filepath"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arcships/rutis-network/link/tcp"
	"github.com/arcships/rutis/go/rutis"
	"github.com/gofrs/flock"
)

func writeTestFrame(w io.Writer, body []byte) error {
	var header [4]byte
	binary.BigEndian.PutUint32(header[:], uint32(len(body)))
	if _, err := w.Write(header[:]); err != nil {
		return err
	}
	if len(body) == 0 {
		return nil
	}
	_, err := w.Write(body)
	return err
}

func readTestFrame(r io.Reader) ([]byte, error) {
	var header [4]byte
	if _, err := io.ReadFull(r, header[:]); err != nil {
		return nil, err
	}
	size := binary.BigEndian.Uint32(header[:])
	body := make([]byte, size)
	if _, err := io.ReadFull(r, body); err != nil {
		return nil, err
	}
	return body, nil
}

type testTerminalController struct {
	mu           sync.Mutex
	admitted     int
	nextGate     chan struct{}
	nextCanceled chan struct{}
}

func (c *testTerminalController) admittedCount() int {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.admitted
}

func (c *testTerminalController) holdNextSettled() (canceled <-chan struct{}, release func()) {
	gate := make(chan struct{})
	cancelCh := make(chan struct{})
	c.mu.Lock()
	c.nextGate = gate
	c.nextCanceled = cancelCh
	c.mu.Unlock()
	var once sync.Once
	return cancelCh, func() { once.Do(func() { close(gate) }) }
}

func (c *testTerminalController) starter() terminalPeerStarter {
	return func(_ *rutis.Ctx, ctx context.Context, cancel context.CancelFunc, far tcp.Far, _ int, _ bool, _ ...string) (func(context.Context, []byte) error, <-chan struct{}, error) {
		c.mu.Lock()
		c.admitted++
		gate := c.nextGate
		cancelCh := c.nextCanceled
		c.nextGate = nil
		c.nextCanceled = nil
		c.mu.Unlock()

		settled := make(chan struct{})
		go func() {
			<-ctx.Done()
			if cancelCh != nil {
				close(cancelCh)
			}
			if gate != nil {
				<-gate
			}
			close(settled)
			far.Close(tcp.CloseReason{Kind: "done"})
		}()

		deliver := func(_ context.Context, frame []byte) error {
			if ctx.Err() != nil {
				return ctx.Err()
			}
			reply := append([]byte("rpc:"), frame...)
			return far.Send(reply)
		}
		return deliver, settled, nil
	}
}

type testFramedPeer struct {
	conn   net.Conn
	target targetInfo
}

func openTestTerminalClient(conn net.Conn) (*testFramedPeer, error) {
	frame, err := readTestFrame(conn)
	if err != nil {
		_ = conn.Close()
		return nil, err
	}
	var decision terminalAdmission
	if err := json.Unmarshal(frame, &decision); err != nil {
		_ = conn.Close()
		return nil, err
	}
	if decision.Error != "" {
		_ = conn.Close()
		return nil, admissionRefusal(decision.Error)
	}
	if decision.Target == nil {
		_ = conn.Close()
		return nil, errors.New("missing target info")
	}
	return &testFramedPeer{conn: conn, target: *decision.Target}, nil
}

func (p *testFramedPeer) rpc(payload string) (string, error) {
	if err := writeTestFrame(p.conn, []byte(payload)); err != nil {
		return "", err
	}
	reply, err := readTestFrame(p.conn)
	if err != nil {
		return "", err
	}
	return string(reply), nil
}

func (p *testFramedPeer) close() {
	_ = p.conn.Close()
}

type testLANServer struct {
	dir        string
	settings   settings
	serverCert tls.Certificate
	ca         lanIssuer
	ln         net.Listener
	peers      *peerSessionRegistry
	terminal   *testTerminalController
	cancel     context.CancelFunc
	wg         sync.WaitGroup
}

func startTestLANServer(t *testing.T, dir string) *testLANServer {
	t.Helper()
	st, err := readSettings(dir)
	if err != nil {
		t.Fatal(err)
	}
	serverCert, err := st.Identity.certificate()
	if err != nil {
		t.Fatal(err)
	}
	ca, err := st.Identity.lanIssuer()
	if err != nil {
		t.Fatal(err)
	}
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(t.Context())
	gen := st.Identity.generation()
	peers, err := newPeerSessionRegistry(ctx, dir, "lan", gen)
	if err != nil {
		cancel()
		_ = ln.Close()
		t.Fatal(err)
	}
	caPool := x509.NewCertPool()
	caPool.AddCert(ca.cert)
	ctrl := &testTerminalController{}
	cfg := terminalSessionConfig{
		Link:             "lan",
		Endpoint:         "test-endpoint",
		SettingsDir:      dir,
		WorkingDirectory: dir,
		Generation:       gen,
	}
	sessions := &terminalSessions{
		ctx:       ctx,
		config:    cfg,
		startPeer: ctrl.starter(),
	}
	srv := &testLANServer{
		dir:        dir,
		settings:   st,
		serverCert: serverCert,
		ca:         ca,
		ln:         ln,
		peers:      peers,
		terminal:   ctrl,
		cancel:     cancel,
	}
	srv.wg.Add(1)
	go func() {
		defer srv.wg.Done()
		serveLANTerminal(ctx, ctx, ln, caPool, serverCert, cfg, sessions, peers, newLANTerminalControl(ctx))
	}()
	t.Cleanup(func() {
		cancel()
		_ = ln.Close()
		peers.close()
		srv.wg.Wait()
		<-peers.settledDone
	})
	return srv
}

func (s *testLANServer) dialWithCert(leafDER []byte, key ed25519.PrivateKey) (*testFramedPeer, error) {
	serverPool := x509.NewCertPool()
	serverX509, err := x509.ParseCertificate(s.serverCert.Certificate[0])
	if err != nil {
		return nil, err
	}
	serverPool.AddCert(serverX509)
	clientCert := tls.Certificate{Certificate: [][]byte{leafDER}, PrivateKey: key}
	conn, err := tls.DialWithDialer(&net.Dialer{Timeout: 3 * time.Second}, "tcp", s.ln.Addr().String(), &tls.Config{
		MinVersion:   tls.VersionTLS13,
		NextProtos:   []string{lanAdmissionALPN},
		RootCAs:      serverPool,
		ServerName:   lanServerName(s.settings.Identity.credential().Pin),
		Certificates: []tls.Certificate{clientCert},
	})
	if err != nil {
		return nil, err
	}
	if err := writeLANAdmissionRecord(conn, lanAdmissionOpenTag, nil); err != nil {
		_ = conn.Close()
		return nil, err
	}
	var hdr [4]byte
	if _, err := io.ReadFull(conn, hdr[:]); err != nil {
		_ = conn.Close()
		return nil, err
	}
	size := binary.BigEndian.Uint32(hdr[:])
	body := make([]byte, size)
	if _, err := io.ReadFull(conn, body); err != nil {
		_ = conn.Close()
		return nil, err
	}
	if len(body) != 1 || body[0] != lanAdmissionReadyTag {
		_ = conn.Close()
		return nil, errCredential
	}
	return openTestTerminalClient(conn)
}

func pairPeerInTests(t *testing.T, dir, link, deviceName string) credential {
	t.Helper()
	st, err := readSettings(dir)
	if err != nil {
		t.Fatal(err)
	}
	code, err := issuePairingCode(dir)
	if err != nil {
		t.Fatal(err)
	}
	offer, pending, err := offerPairing(dir, st.Identity.generation(), link)
	if err != nil || offer.Error != "" {
		t.Fatalf("offerPairing failed: %s %v", offer.Error, err)
	}
	proof, seal, err := (pairInput{Code: code.Code, DeviceName: deviceName}).answer(offer)
	if err != nil {
		t.Fatal(err)
	}
	reply, err := pending.redeem(proof)
	if err != nil || reply.Error != "" {
		t.Fatalf("redeem failed: %s %v", reply.Error, err)
	}
	cred, err := openPairReply(reply, seal, offer.Pin)
	if err != nil {
		t.Fatal(err)
	}
	return cred
}

func enrollLANLeafInTests(t *testing.T, dir string, secret, issuerDER []byte) ([]byte, ed25519.PrivateKey, enrollmentReply) {
	t.Helper()
	_, key, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	csr, err := x509.CreateCertificateRequest(rand.Reader, &x509.CertificateRequest{}, key)
	if err != nil {
		t.Fatal(err)
	}
	binding := &tcp.ChannelBinding{Type: "tls-exporter", Data: bytes.Repeat([]byte{0x42}, 32)}
	st, err := readSettings(dir)
	if err != nil {
		t.Fatal(err)
	}
	req := enrollmentRequest{
		Operation: boundEnrollment,
		CSR:       csr,
		Proof:     enrollmentProof(secret, csr, binding),
	}
	reply, _, err := st.enroll(req, issuerDER, binding)
	if err != nil {
		t.Fatal(err)
	}
	return reply.Certificate, key, reply
}

func waitForPeerConnections(t *testing.T, dir, id string, wantCount int) pairedPeerView {
	t.Helper()
	deadline := time.Now().Add(3 * time.Second)
	for time.Now().Before(deadline) {
		peers, err := listPairedPeers(dir)
		if err == nil {
			for _, peer := range peers {
				if peer.ID == id && peer.ActiveConnections == wantCount && peer.Connected == (wantCount > 0) {
					return peer
				}
			}
		}
		time.Sleep(15 * time.Millisecond)
	}
	peers, _ := listPairedPeers(dir)
	t.Fatalf("peer %q did not reach activeConnections=%d; peers=%+v", id, wantCount, peers)
	return pairedPeerView{}
}

func findPeerByName(t *testing.T, dir, name string) pairedPeerView {
	t.Helper()
	peers, err := listPairedPeers(dir)
	if err != nil {
		t.Fatal(err)
	}
	for _, p := range peers {
		if p.Name == name {
			return p
		}
	}
	t.Fatalf("peer %q not found in %+v", name, peers)
	return pairedPeerView{}
}

func TestLANPerPeerLifecycleAndRevocation(t *testing.T) {
	dir := t.TempDir()
	if _, err := mutate(dir, "enable", ""); err != nil {
		t.Fatal(err)
	}
	srv := startTestLANServer(t, dir)

	credA := pairPeerInTests(t, dir, "lan", "Laptop-A")
	credB := pairPeerInTests(t, dir, "lan", "Desktop-B")
	if bytes.Equal(credA.Secret, credB.Secret) {
		t.Fatal("each paired computer must receive an independent credential secret")
	}

	leafA, keyA, replyA := enrollLANLeafInTests(t, dir, credA.Secret, srv.ca.cert.Raw)
	if replyA.Error != "" || len(leafA) == 0 {
		t.Fatalf("enroll A failed: %+v", replyA)
	}
	leafB, keyB, replyB := enrollLANLeafInTests(t, dir, credB.Secret, srv.ca.cert.Raw)
	if replyB.Error != "" || len(leafB) == 0 {
		t.Fatalf("enroll B failed: %+v", replyB)
	}

	connA, err := srv.dialWithCert(leafA, keyA)
	if err != nil {
		t.Fatalf("dial A failed: %v", err)
	}
	defer connA.close()

	connB, err := srv.dialWithCert(leafB, keyB)
	if err != nil {
		t.Fatalf("dial B failed: %v", err)
	}
	defer connB.close()

	peers, err := listPairedPeers(dir)
	if err != nil || len(peers) != 2 {
		t.Fatalf("expected 2 paired peers, got %+v (err=%v)", peers, err)
	}
	byName := map[string]pairedPeerView{}
	for _, p := range peers {
		byName[p.Name] = p
	}
	peerA := waitForPeerConnections(t, dir, byName["Laptop-A"].ID, 1)
	peerB := waitForPeerConnections(t, dir, byName["Desktop-B"].ID, 1)
	for _, p := range []pairedPeerView{peerA, peerB} {
		if p.Transport != "lan" || p.PairedAt == nil || p.LastConnectedAt == nil || !p.Connected || p.ActiveConnections != 1 {
			t.Fatalf("unexpected peer metadata: %+v", p)
		}
	}

	droppedA := make(chan error, 1)
	go func() {
		_, err := readTestFrame(connA.conn)
		droppedA <- err
	}()

	revoked, err := revokePairedPeer(dir, peerA.ID)
	if err != nil || !revoked.Revoked || revoked.ID != peerA.ID || len(revoked.Peers) != 1 || revoked.Peers[0].ID != peerB.ID {
		t.Fatalf("unexpected revoke result: %+v, err=%v", revoked, err)
	}

	select {
	case err := <-droppedA:
		if err == nil {
			t.Fatal("revoked LAN connection must close with error/EOF")
		}
	case <-time.After(3 * time.Second):
		t.Fatal("revoked LAN connection did not disconnect immediately")
	}

	if got, err := connB.rpc("ping"); err != nil || got != "rpc:ping" {
		t.Fatalf("other peer LAN connection was interrupted: %q %v", got, err)
	}

	if badConn, err := srv.dialWithCert(leafA, keyA); err == nil {
		badConn.close()
		t.Fatal("removed peer reconnected with revoked LAN leaf certificate")
	}
	if _, _, enrollAgain := enrollLANLeafInTests(t, dir, credA.Secret, srv.ca.cert.Raw); enrollAgain.Error != "admission-denied" {
		t.Fatalf("removed peer re-enrolled with revoked secret: %+v", enrollAgain)
	}

	connB2, err := srv.dialWithCert(leafB, keyB)
	if err != nil {
		t.Fatalf("other peer failed to reconnect with existing leaf cert: %v", err)
	}
	connB2.close()

	credA2 := pairPeerInTests(t, dir, "lan", "Laptop-A")
	leafA2, keyA2, replyA2 := enrollLANLeafInTests(t, dir, credA2.Secret, srv.ca.cert.Raw)
	if replyA2.Error != "" || len(leafA2) == 0 {
		t.Fatalf("re-paired peer A failed to enroll: %+v", replyA2)
	}
	connA2, err := srv.dialWithCert(leafA2, keyA2)
	if err != nil {
		t.Fatalf("re-paired peer A failed to connect: %v", err)
	}
	connA2.close()

	finalPeers, err := listPairedPeers(dir)
	if err != nil || len(finalPeers) != 2 {
		t.Fatalf("expected 2 peers after re-pairing, got %+v (err=%v)", finalPeers, err)
	}
}

type testTailnetPeer struct {
	framed *testFramedPeer
	cred   credential
}

type testTailnetServer struct {
	sessions *tailnetSessions
	peers    *peerSessionRegistry
	terminal *testTerminalController
	cancel   context.CancelFunc
	serve    func(net.Conn)
}

func startTestTailnetServer(t *testing.T, dir string) *testTailnetServer {
	t.Helper()
	st, err := readSettings(dir)
	if err != nil {
		t.Fatal(err)
	}
	cert, err := st.Identity.certificate()
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(t.Context())
	gen := st.Identity.generation()
	peers, err := newPeerSessionRegistry(ctx, dir, "tailscale", gen)
	if err != nil {
		cancel()
		t.Fatal(err)
	}
	ctrl := &testTerminalController{}
	var wg sync.WaitGroup
	srv := &tailnetSessions{
		terminal: terminalSessions{
			ctx: ctx,
			config: terminalSessionConfig{
				Link:             "tailscale",
				Endpoint:         "test-endpoint",
				SettingsDir:      dir,
				WorkingDirectory: dir,
				Generation:       gen,
			},
			startPeer: ctrl.starter(),
		},
		tls: &tls.Config{
			MinVersion:             tls.VersionTLS13,
			NextProtos:             []string{"dim-tailnet/1", "dim-tailnet-pair/1"},
			SessionTicketsDisabled: true,
			Certificates:           []tls.Certificate{cert},
		},
		peers: peers,
		goFn: func(fn func(context.Context) error) {
			wg.Add(1)
			go func() {
				defer wg.Done()
				_ = fn(ctx)
			}()
		},
	}
	t.Cleanup(func() {
		cancel()
		peers.close()
		wg.Wait()
		<-peers.settledDone
	})
	serveConn := func(raw net.Conn) {
		wg.Add(1)
		go func() {
			defer wg.Done()
			defer raw.Close()
			var closeOnce sync.Once
			closeRaw := func() { closeOnce.Do(func() { _ = raw.Close() }) }
			near, err := srv.Open(ctx, tcp.Far{
				Send: func(b []byte) error {
					_, err := raw.Write(b)
					return err
				},
				Close: func(tcp.CloseReason) {
					closeRaw()
				},
			})
			if err != nil {
				return
			}
			buf := make([]byte, 32<<10)
			for {
				n, err := raw.Read(buf)
				if err != nil {
					_ = near.End(ctx, tcp.CloseReason{Kind: "done"})
					return
				}
				if err := near.Receive(ctx, buf[:n]); err != nil {
					_ = near.End(ctx, tcp.CloseReason{Kind: "error", Reason: err.Error()})
					return
				}
			}
		}()
	}
	return &testTailnetServer{
		sessions: srv,
		peers:    peers,
		terminal: ctrl,
		cancel:   cancel,
		serve:    serveConn,
	}
}

func dialTailnetInTests(t *testing.T, serveConn func(net.Conn), _ string, pair *pairInput, token *credential) (testTailnetPeer, error) {
	t.Helper()
	clientRaw, serverRaw := net.Pipe()
	serveConn(serverRaw)

	readyDir := t.TempDir()
	clientSession := &tailnetSessions{
		terminal: terminalSessions{
			ctx:    t.Context(),
			config: terminalSessionConfig{Ready: filepath.Join(readyDir, "ready")},
		},
		pair:  pair,
		token: token,
		tls: &tls.Config{
			MinVersion:             tls.VersionTLS13,
			NextProtos:             []string{"dim-tailnet/1"},
			SessionTicketsDisabled: true,
			InsecureSkipVerify:     true,
		},
	}
	if pair != nil {
		clientSession.token = &credential{}
		clientSession.tls.NextProtos = []string{"dim-tailnet-pair/1"}
	}
	admitted, _, err := clientSession.admit(t.Context(), clientRaw, func() {})
	if err != nil {
		_ = clientRaw.Close()
		return testTailnetPeer{}, err
	}
	framed, err := openTestTerminalClient(admitted)
	if err != nil {
		return testTailnetPeer{}, err
	}
	return testTailnetPeer{framed: framed, cred: *clientSession.token}, nil
}

func TestTailscalePerPeerLifecycleAndRevocation(t *testing.T) {
	dir := t.TempDir()
	if _, err := mutate(dir, "enable", ""); err != nil {
		t.Fatal(err)
	}
	tsSrv := startTestTailnetServer(t, dir)

	codeA, err := issuePairingCode(dir)
	if err != nil {
		t.Fatal(err)
	}
	peerConnA, err := dialTailnetInTests(t, tsSrv.serve, dir, &pairInput{Code: codeA.Code, DeviceName: "Mac-TS"}, nil)
	if err != nil {
		t.Fatalf("pair/connect Mac-TS failed: %v", err)
	}
	defer peerConnA.framed.close()

	codeB, err := issuePairingCode(dir)
	if err != nil {
		t.Fatal(err)
	}
	peerConnB, err := dialTailnetInTests(t, tsSrv.serve, dir, &pairInput{Code: codeB.Code, DeviceName: "Linux-TS"}, nil)
	if err != nil {
		t.Fatalf("pair/connect Linux-TS failed: %v", err)
	}
	defer peerConnB.framed.close()

	if bytes.Equal(peerConnA.cred.Secret, peerConnB.cred.Secret) {
		t.Fatal("Tailscale peers must receive independent secrets")
	}

	peers, err := listPairedPeers(dir)
	if err != nil || len(peers) != 2 {
		t.Fatalf("expected 2 Tailscale peers, got %+v (err=%v)", peers, err)
	}
	byName := map[string]pairedPeerView{}
	for _, p := range peers {
		byName[p.Name] = p
	}
	peerA := waitForPeerConnections(t, dir, byName["Mac-TS"].ID, 1)
	peerB := waitForPeerConnections(t, dir, byName["Linux-TS"].ID, 1)
	for _, p := range []pairedPeerView{peerA, peerB} {
		if p.Transport != "tailscale" || p.PairedAt == nil || p.LastConnectedAt == nil || !p.Connected {
			t.Fatalf("unexpected Tailscale peer metadata: %+v", p)
		}
	}

	droppedA := make(chan error, 1)
	go func() {
		_, err := readTestFrame(peerConnA.framed.conn)
		droppedA <- err
	}()

	if _, err := revokePairedPeer(dir, peerA.ID); err != nil {
		t.Fatalf("revoke Tailscale peer A failed: %v", err)
	}

	select {
	case err := <-droppedA:
		if err == nil {
			t.Fatal("revoked Tailscale connection must close")
		}
	case <-time.After(3 * time.Second):
		t.Fatal("revoked Tailscale connection did not disconnect immediately")
	}

	if got, err := peerConnB.framed.rpc("pong"); err != nil || got != "rpc:pong" {
		t.Fatalf("other Tailscale peer rpc failed: %q %v", got, err)
	}

	if _, err := dialTailnetInTests(t, tsSrv.serve, dir, nil, &peerConnA.cred); err == nil {
		t.Fatal("removed Tailscale peer reconnected with revoked secret")
	}

	peerConnB2, err := dialTailnetInTests(t, tsSrv.serve, dir, nil, &peerConnB.cred)
	if err != nil {
		t.Fatalf("other Tailscale peer failed to reconnect: %v", err)
	}
	peerConnB2.framed.close()

	codeA2, err := issuePairingCode(dir)
	if err != nil {
		t.Fatal(err)
	}
	peerConnA2, err := dialTailnetInTests(t, tsSrv.serve, dir, &pairInput{Code: codeA2.Code, DeviceName: "Mac-TS"}, nil)
	if err != nil {
		t.Fatalf("removed Tailscale peer failed to re-pair: %v", err)
	}
	peerConnA2.framed.close()
}

func TestLANRevocationAuthorizationFence(t *testing.T) {
	dir := t.TempDir()
	if _, err := mutate(dir, "enable", ""); err != nil {
		t.Fatal(err)
	}
	srv := startTestLANServer(t, dir)

	credB := pairPeerInTests(t, dir, "lan", "Desktop-B")
	leafB, keyB, replyB := enrollLANLeafInTests(t, dir, credB.Secret, srv.ca.cert.Raw)
	if replyB.Error != "" {
		t.Fatalf("enroll B failed: %+v", replyB)
	}
	connB, err := srv.dialWithCert(leafB, keyB)
	if err != nil {
		t.Fatalf("dial B failed: %v", err)
	}
	defer connB.close()
	if got, err := connB.rpc("steady-0"); err != nil || got != "rpc:steady-0" {
		t.Fatalf("peer B initial rpc failed: %q %v", got, err)
	}

	type barrierPhase struct {
		name      string
		install   func(targetPeerID string, entered chan struct{}, release <-chan struct{})
		clear     func()
		revokeBlk bool
	}

	phases := []barrierPhase{
		{
			name: "before-admit",
			install: func(targetPeerID string, entered chan struct{}, release <-chan struct{}) {
				var once sync.Once
				srv.peers.beforeAdmit = func(id string) {
					if id == targetPeerID {
						once.Do(func() {
							close(entered)
							<-release
						})
					}
				}
			},
			clear:     func() { srv.peers.beforeAdmit = nil },
			revokeBlk: false,
		},
		{
			name: "after-admit-before-terminal",
			install: func(targetPeerID string, entered chan struct{}, release <-chan struct{}) {
				var once sync.Once
				srv.peers.afterAdmit = func(id string) {
					if id == targetPeerID {
						once.Do(func() {
							close(entered)
							<-release
						})
					}
				}
			},
			clear:     func() { srv.peers.afterAdmit = nil },
			revokeBlk: true,
		},
		{
			name: "before-terminal-open",
			install: func(targetPeerID string, entered chan struct{}, release <-chan struct{}) {
				var once sync.Once
				srv.peers.beforeTerminalOpen = func(id string) {
					if id == targetPeerID {
						once.Do(func() {
							close(entered)
							<-release
						})
					}
				}
			},
			clear:     func() { srv.peers.beforeTerminalOpen = nil },
			revokeBlk: true,
		},
	}

	for _, phase := range phases {
		t.Run(phase.name, func(t *testing.T) {
			peerName := "Laptop-" + phase.name
			credA := pairPeerInTests(t, dir, "lan", peerName)
			peerA := findPeerByName(t, dir, peerName)
			leafA, keyA, replyA := enrollLANLeafInTests(t, dir, credA.Secret, srv.ca.cert.Raw)
			if replyA.Error != "" {
				t.Fatalf("enroll A failed: %+v", replyA)
			}

			admittedBefore := srv.terminal.admittedCount()
			entered := make(chan struct{})
			release := make(chan struct{})
			phase.install(peerA.ID, entered, release)
			defer phase.clear()

			type dialResult struct {
				peer *testFramedPeer
				err  error
			}
			dialDone := make(chan dialResult, 1)
			go func() {
				peer, err := srv.dialWithCert(leafA, keyA)
				dialDone <- dialResult{peer, err}
			}()

			select {
			case <-entered:
			case <-time.After(3 * time.Second):
				t.Fatalf("%s: connection did not reach barrier", phase.name)
			}

			type revokeOutcome struct {
				res revokePeerResult
				err error
			}
			revokeDone := make(chan revokeOutcome, 1)
			go func() {
				res, err := revokePairedPeer(dir, peerA.ID)
				revokeDone <- revokeOutcome{res, err}
			}()

			if phase.revokeBlk {
				select {
				case out := <-revokeDone:
					t.Fatalf("%s: revoke returned before paused peer settled: %+v err=%v", phase.name, out.res, out.err)
				case <-time.After(80 * time.Millisecond):
				}
				close(release)
				select {
				case out := <-revokeDone:
					if out.err != nil || !out.res.Revoked {
						t.Fatalf("%s: revoke failed after barrier release: %+v err=%v", phase.name, out.res, out.err)
					}
				case <-time.After(3 * time.Second):
					t.Fatalf("%s: revoke did not finish after barrier release", phase.name)
				}
			} else {
				select {
				case out := <-revokeDone:
					if out.err != nil || !out.res.Revoked {
						t.Fatalf("%s: revoke failed while paused before admit: %+v err=%v", phase.name, out.res, out.err)
					}
				case <-time.After(3 * time.Second):
					t.Fatalf("%s: revoke timed out while paused before admit", phase.name)
				}
				close(release)
			}

			select {
			case res := <-dialDone:
				if res.err == nil {
					_, rpcErr := res.peer.rpc("must-fail")
					res.peer.close()
					if rpcErr == nil {
						t.Fatalf("%s: revoked LAN peer completed RPC after barrier release", phase.name)
					}
					t.Fatalf("%s: revoked LAN peer unexpectedly passed terminal admission", phase.name)
				}
			case <-time.After(3 * time.Second):
				t.Fatalf("%s: dial did not fail after revocation", phase.name)
			}

			if got := srv.terminal.admittedCount(); got != admittedBefore {
				t.Fatalf("%s: post-revoke terminal admission occurred (before=%d after=%d)", phase.name, admittedBefore, got)
			}

			if got, err := connB.rpc("steady-" + phase.name); err != nil || got != "rpc:steady-"+phase.name {
				t.Fatalf("%s: other LAN device was disrupted: %q %v", phase.name, got, err)
			}
		})
	}

	t.Run("revoke-waits-for-terminal-settled", func(t *testing.T) {
		credA := pairPeerInTests(t, dir, "lan", "Laptop-Active")
		peerA := findPeerByName(t, dir, "Laptop-Active")
		leafA, keyA, replyA := enrollLANLeafInTests(t, dir, credA.Secret, srv.ca.cert.Raw)
		if replyA.Error != "" {
			t.Fatalf("enroll A failed: %+v", replyA)
		}
		canceled, releaseSettled := srv.terminal.holdNextSettled()
		defer releaseSettled()

		connA, err := srv.dialWithCert(leafA, keyA)
		if err != nil {
			t.Fatalf("dial A failed: %v", err)
		}
		defer connA.close()
		if got, err := connA.rpc("before-revoke"); err != nil || got != "rpc:before-revoke" {
			t.Fatalf("peer A initial rpc failed: %q %v", got, err)
		}

		revokeDone := make(chan error, 1)
		go func() {
			_, err := revokePairedPeer(dir, peerA.ID)
			revokeDone <- err
		}()

		select {
		case <-canceled:
		case <-time.After(3 * time.Second):
			t.Fatal("revoked LAN terminal was not canceled immediately")
		}
		select {
		case err := <-revokeDone:
			t.Fatalf("revoke returned before terminal settled (err=%v)", err)
		case <-time.After(80 * time.Millisecond):
		}

		releaseSettled()
		select {
		case err := <-revokeDone:
			if err != nil {
				t.Fatalf("revoke failed after terminal settled: %v", err)
			}
		case <-time.After(3 * time.Second):
			t.Fatal("revoke did not finish after terminal settled")
		}

		if _, err := connA.rpc("after-revoke"); err == nil {
			t.Fatal("revoked LAN peer continued RPC after revoke completed")
		}
		if got, err := connB.rpc("steady-final"); err != nil || got != "rpc:steady-final" {
			t.Fatalf("other LAN device was disrupted after active revoke: %q %v", got, err)
		}
	})
}

func TestTailscaleRevocationAuthorizationFence(t *testing.T) {
	dir := t.TempDir()
	if _, err := mutate(dir, "enable", ""); err != nil {
		t.Fatal(err)
	}
	tsSrv := startTestTailnetServer(t, dir)

	codeB, err := issuePairingCode(dir)
	if err != nil {
		t.Fatal(err)
	}
	peerConnB, err := dialTailnetInTests(t, tsSrv.serve, dir, &pairInput{Code: codeB.Code, DeviceName: "Linux-TS"}, nil)
	if err != nil {
		t.Fatalf("pair/connect B failed: %v", err)
	}
	defer peerConnB.framed.close()
	if got, err := peerConnB.framed.rpc("steady-0"); err != nil || got != "rpc:steady-0" {
		t.Fatalf("peer B initial rpc failed: %q %v", got, err)
	}

	type barrierPhase struct {
		name      string
		install   func(targetPeerID string, entered chan struct{}, release <-chan struct{})
		clear     func()
		revokeBlk bool
	}

	phases := []barrierPhase{
		{
			name: "before-admit",
			install: func(targetPeerID string, entered chan struct{}, release <-chan struct{}) {
				var once sync.Once
				tsSrv.peers.beforeAdmit = func(id string) {
					if id == targetPeerID {
						once.Do(func() {
							close(entered)
							<-release
						})
					}
				}
			},
			clear:     func() { tsSrv.peers.beforeAdmit = nil },
			revokeBlk: false,
		},
		{
			name: "after-admit-before-terminal",
			install: func(targetPeerID string, entered chan struct{}, release <-chan struct{}) {
				var once sync.Once
				tsSrv.peers.afterAdmit = func(id string) {
					if id == targetPeerID {
						once.Do(func() {
							close(entered)
							<-release
						})
					}
				}
			},
			clear:     func() { tsSrv.peers.afterAdmit = nil },
			revokeBlk: true,
		},
		{
			name: "before-terminal-open",
			install: func(targetPeerID string, entered chan struct{}, release <-chan struct{}) {
				var once sync.Once
				tsSrv.peers.beforeTerminalOpen = func(id string) {
					if id == targetPeerID {
						once.Do(func() {
							close(entered)
							<-release
						})
					}
				}
			},
			clear:     func() { tsSrv.peers.beforeTerminalOpen = nil },
			revokeBlk: true,
		},
	}

	for _, phase := range phases {
		t.Run(phase.name, func(t *testing.T) {
			peerName := "Mac-" + phase.name
			credA := pairPeerInTests(t, dir, "tailscale", peerName)
			peerA := findPeerByName(t, dir, peerName)

			admittedBefore := tsSrv.terminal.admittedCount()
			entered := make(chan struct{})
			release := make(chan struct{})
			phase.install(peerA.ID, entered, release)
			defer phase.clear()

			type dialResult struct {
				peer testTailnetPeer
				err  error
			}
			dialDone := make(chan dialResult, 1)
			go func() {
				peer, err := dialTailnetInTests(t, tsSrv.serve, dir, nil, &credA)
				dialDone <- dialResult{peer, err}
			}()

			select {
			case <-entered:
			case <-time.After(3 * time.Second):
				t.Fatalf("%s: tailnet connection did not reach barrier", phase.name)
			}

			type revokeOutcome struct {
				res revokePeerResult
				err error
			}
			revokeDone := make(chan revokeOutcome, 1)
			go func() {
				res, err := revokePairedPeer(dir, peerA.ID)
				revokeDone <- revokeOutcome{res, err}
			}()

			if phase.revokeBlk {
				select {
				case out := <-revokeDone:
					t.Fatalf("%s: revoke returned before paused tailnet peer settled: %+v err=%v", phase.name, out.res, out.err)
				case <-time.After(80 * time.Millisecond):
				}
				close(release)
				select {
				case out := <-revokeDone:
					if out.err != nil || !out.res.Revoked {
						t.Fatalf("%s: revoke failed after barrier release: %+v err=%v", phase.name, out.res, out.err)
					}
				case <-time.After(3 * time.Second):
					t.Fatalf("%s: revoke did not finish after barrier release", phase.name)
				}
			} else {
				select {
				case out := <-revokeDone:
					if out.err != nil || !out.res.Revoked {
						t.Fatalf("%s: revoke failed while paused before admit: %+v err=%v", phase.name, out.res, out.err)
					}
				case <-time.After(3 * time.Second):
					t.Fatalf("%s: revoke timed out while paused before admit", phase.name)
				}
				close(release)
			}

			select {
			case res := <-dialDone:
				if res.err == nil {
					_, rpcErr := res.peer.framed.rpc("must-fail")
					res.peer.framed.close()
					if rpcErr == nil {
						t.Fatalf("%s: revoked Tailscale peer completed RPC after barrier release", phase.name)
					}
					t.Fatalf("%s: revoked Tailscale peer unexpectedly passed terminal admission", phase.name)
				}
			case <-time.After(3 * time.Second):
				t.Fatalf("%s: tailnet dial did not fail after revocation", phase.name)
			}

			if got := tsSrv.terminal.admittedCount(); got != admittedBefore {
				t.Fatalf("%s: post-revoke Tailscale terminal admission occurred (before=%d after=%d)", phase.name, admittedBefore, got)
			}

			if got, err := peerConnB.framed.rpc("steady-" + phase.name); err != nil || got != "rpc:steady-"+phase.name {
				t.Fatalf("%s: other Tailscale device was disrupted: %q %v", phase.name, got, err)
			}
		})
	}

	t.Run("revoke-waits-for-terminal-settled", func(t *testing.T) {
		credA := pairPeerInTests(t, dir, "tailscale", "Mac-Active")
		peerA := findPeerByName(t, dir, "Mac-Active")
		canceled, releaseSettled := tsSrv.terminal.holdNextSettled()
		defer releaseSettled()

		connA, err := dialTailnetInTests(t, tsSrv.serve, dir, nil, &credA)
		if err != nil {
			t.Fatalf("dial tailnet A failed: %v", err)
		}
		defer connA.framed.close()
		if got, err := connA.framed.rpc("before-revoke"); err != nil || got != "rpc:before-revoke" {
			t.Fatalf("tailnet peer A initial rpc failed: %q %v", got, err)
		}

		revokeDone := make(chan error, 1)
		go func() {
			_, err := revokePairedPeer(dir, peerA.ID)
			revokeDone <- err
		}()

		select {
		case <-canceled:
		case <-time.After(3 * time.Second):
			t.Fatal("revoked Tailscale terminal was not canceled immediately")
		}
		select {
		case err := <-revokeDone:
			t.Fatalf("revoke returned before Tailscale terminal settled (err=%v)", err)
		case <-time.After(80 * time.Millisecond):
		}

		releaseSettled()
		select {
		case err := <-revokeDone:
			if err != nil {
				t.Fatalf("revoke failed after Tailscale terminal settled: %v", err)
			}
		case <-time.After(3 * time.Second):
			t.Fatal("revoke did not finish after Tailscale terminal settled")
		}

		if _, err := connA.framed.rpc("after-revoke"); err == nil {
			t.Fatal("revoked Tailscale peer continued RPC after revoke completed")
		}
		if got, err := peerConnB.framed.rpc("steady-final"); err != nil || got != "rpc:steady-final" {
			t.Fatalf("other Tailscale device was disrupted after active revoke: %q %v", got, err)
		}
	})
}

func TestRevokeDistinguishesPendingAndFailedDisconnect(t *testing.T) {
	t.Run("pending-disconnect-timeout", func(t *testing.T) {
		dir := t.TempDir()
		if _, err := mutate(dir, "enable", ""); err != nil {
			t.Fatal(err)
		}
		srv := startTestLANServer(t, dir)

		credA := pairPeerInTests(t, dir, "lan", "Stuck-A")
		credB := pairPeerInTests(t, dir, "lan", "Healthy-B")
		peerA := findPeerByName(t, dir, "Stuck-A")

		leafA, keyA, _ := enrollLANLeafInTests(t, dir, credA.Secret, srv.ca.cert.Raw)
		leafB, keyB, _ := enrollLANLeafInTests(t, dir, credB.Secret, srv.ca.cert.Raw)

		connB, err := srv.dialWithCert(leafB, keyB)
		if err != nil {
			t.Fatalf("dial B failed: %v", err)
		}
		defer connB.close()

		canceled, releaseSettled := srv.terminal.holdNextSettled()
		defer releaseSettled()

		connA, err := srv.dialWithCert(leafA, keyA)
		if err != nil {
			t.Fatalf("dial A failed: %v", err)
		}
		defer connA.close()
		if got, err := connA.rpc("hello"); err != nil || got != "rpc:hello" {
			t.Fatalf("peer A initial rpc failed: %q %v", got, err)
		}

		res, err := revokePairedPeerWithTimeout(dir, peerA.ID, 120*time.Millisecond)
		if err == nil || res.Revoked {
			t.Fatalf("revoke must fail when active disconnect is still pending: res=%+v err=%v", res, err)
		}
		if !errors.Is(err, errPeerDisconnectIncomplete) {
			t.Fatalf("expected errPeerDisconnectIncomplete, got %v", err)
		}
		var discErr *peerRevokeDisconnectError
		if !errors.As(err, &discErr) || discErr.PendingConnections != 1 {
			t.Fatalf("expected PendingConnections=1, got %+v (%v)", discErr, err)
		}

		select {
		case <-canceled:
		case <-time.After(time.Second):
			t.Fatal("stuck peer terminal was not canceled during revoke")
		}

		stAfterFirst, err := readSettings(dir)
		if err != nil || stAfterFirst.peerAllowed(peerA.ID) {
			t.Fatalf("credential must stay revoked while disconnect is pending: err=%v allowed=%v", err, stAfterFirst.peerAllowed(peerA.ID))
		}
		pendingView := findPeerByName(t, dir, "Stuck-A")
		if !pendingView.Revoking || !pendingView.Connected || pendingView.ActiveConnections != 1 {
			t.Fatalf("pending revoke must remain visible in peer list: %+v", pendingView)
		}
		if retryRes, retryErr := revokePairedPeerWithTimeout(dir, peerA.ID, 80*time.Millisecond); retryErr == nil || retryRes.Revoked || !errors.Is(retryErr, errPeerDisconnectIncomplete) {
			t.Fatalf("retrying revoke while still pending must fail closed (not not-found): res=%+v err=%v", retryRes, retryErr)
		}

		if bad, dialErr := srv.dialWithCert(leafA, keyA); dialErr == nil {
			bad.close()
			t.Fatal("credential must already be revoked even when active disconnect timed out")
		}
		if got, rpcErr := connB.rpc("still-alive"); rpcErr != nil || got != "rpc:still-alive" {
			t.Fatalf("healthy peer B was disrupted: %q %v", got, rpcErr)
		}

		releaseSettled()
		finalRes, finalErr := revokePairedPeer(dir, peerA.ID)
		if finalErr != nil || !finalRes.Revoked || finalRes.ID != peerA.ID || len(finalRes.Peers) != 1 || finalRes.Peers[0].Name != "Healthy-B" {
			t.Fatalf("idempotent revoke retry must succeed once terminal settles: res=%+v err=%v", finalRes, finalErr)
		}
		if _, againErr := revokePairedPeer(dir, peerA.ID); !errors.Is(againErr, errPeerNotFound) {
			t.Fatalf("revoking already-settled peer again must return not found, got %v", againErr)
		}
		if bad, dialErr := srv.dialWithCert(leafA, keyA); dialErr == nil {
			bad.close()
			t.Fatal("revoked credential must never be reinstated after retry")
		}
		if got, rpcErr := connB.rpc("still-alive-after-retry"); rpcErr != nil || got != "rpc:still-alive-after-retry" {
			t.Fatalf("healthy peer B was disrupted after retry: %q %v", got, rpcErr)
		}
	})

	t.Run("corrupt-live-registry-metadata-fails-closed", func(t *testing.T) {
		dir := t.TempDir()
		if _, err := mutate(dir, "enable", ""); err != nil {
			t.Fatal(err)
		}
		_ = pairPeerInTests(t, dir, "lan", "Peer-Corrupt")
		peer := findPeerByName(t, dir, "Peer-Corrupt")

		activeDir := activeConnectionsDir(dir)
		if err := ensurePrivateDir(activeDir); err != nil {
			t.Fatal(err)
		}
		lockPath := filepath.Join(activeDir, "lan-corrupt.lock")
		filePath := filepath.Join(activeDir, "lan-corrupt.json")
		lock := flock.New(lockPath)
		if err := lock.Lock(); err != nil {
			t.Fatal(err)
		}
		cleanupFake := sync.OnceFunc(func() {
			_ = lock.Unlock()
			_ = os.Remove(filePath)
			_ = os.Remove(lockPath)
		})
		defer cleanupFake()
		if err := os.WriteFile(filePath, []byte("{not-json"), 0600); err != nil {
			t.Fatal(err)
		}

		res, err := revokePairedPeerWithTimeout(dir, peer.ID, 200*time.Millisecond)
		if err == nil || res.Revoked || !errors.Is(err, errPeerDisconnectIncomplete) {
			t.Fatalf("corrupt live registry metadata must fail disconnect verification: res=%+v err=%v", res, err)
		}
		pendingView := findPeerByName(t, dir, "Peer-Corrupt")
		if !pendingView.Revoking {
			t.Fatalf("failed revoke must remain visible as revoking: %+v", pendingView)
		}
		cleanupFake()
		retryRes, retryErr := revokePairedPeer(dir, peer.ID)
		if retryErr != nil || !retryRes.Revoked || len(retryRes.Peers) != 0 {
			t.Fatalf("retry after clearing corrupt registry must complete revocation: res=%+v err=%v", retryRes, retryErr)
		}
	})

	t.Run("unreachable-live-registry-control-fails-closed", func(t *testing.T) {
		dir := t.TempDir()
		if _, err := mutate(dir, "enable", ""); err != nil {
			t.Fatal(err)
		}
		_ = pairPeerInTests(t, dir, "lan", "Peer-Unreachable")
		peer := findPeerByName(t, dir, "Peer-Unreachable")

		deadLn, err := net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			t.Fatal(err)
		}
		deadAddr := deadLn.Addr().String()
		_ = deadLn.Close()

		activeDir := activeConnectionsDir(dir)
		if err := ensurePrivateDir(activeDir); err != nil {
			t.Fatal(err)
		}
		lockPath := filepath.Join(activeDir, "lan-unreachable.lock")
		filePath := filepath.Join(activeDir, "lan-unreachable.json")
		lock := flock.New(lockPath)
		if err := lock.Lock(); err != nil {
			t.Fatal(err)
		}
		cleanupFake := sync.OnceFunc(func() {
			_ = lock.Unlock()
			_ = os.Remove(filePath)
			_ = os.Remove(lockPath)
		})
		defer cleanupFake()
		if err := save(filePath, activeRegistryFile{
			Link:           "lan",
			ControlAddress: deadAddr,
			ControlToken:   "0123456789abcdef",
		}); err != nil {
			t.Fatal(err)
		}

		res, err := revokePairedPeerWithTimeout(dir, peer.ID, 250*time.Millisecond)
		if err == nil || res.Revoked || !errors.Is(err, errPeerDisconnectIncomplete) {
			t.Fatalf("unreachable live registry control must fail disconnect verification: res=%+v err=%v", res, err)
		}
		pendingView := findPeerByName(t, dir, "Peer-Unreachable")
		if !pendingView.Revoking {
			t.Fatalf("failed revoke must remain visible as revoking: %+v", pendingView)
		}
		cleanupFake()
		retryRes, retryErr := revokePairedPeer(dir, peer.ID)
		if retryErr != nil || !retryRes.Revoked || len(retryRes.Peers) != 0 {
			t.Fatalf("retry after unreachable registry exits must complete revocation: res=%+v err=%v", retryRes, retryErr)
		}
	})
}

func TestListenerCloseRetainsOutstandingLeaseUntilSettled(t *testing.T) {
	t.Run("lan", func(t *testing.T) {
		dir := t.TempDir()
		if _, err := mutate(dir, "enable", ""); err != nil {
			t.Fatal(err)
		}
		srv := startTestLANServer(t, dir)
		srv.peers.closeWait = 50 * time.Millisecond

		credA := pairPeerInTests(t, dir, "lan", "Closing-LAN-A")
		peerA := findPeerByName(t, dir, "Closing-LAN-A")
		leafA, keyA, replyA := enrollLANLeafInTests(t, dir, credA.Secret, srv.ca.cert.Raw)
		if replyA.Error != "" {
			t.Fatalf("enroll A failed: %+v", replyA)
		}

		canceled, releaseSettled := srv.terminal.holdNextSettled()
		defer releaseSettled()

		connA, err := srv.dialWithCert(leafA, keyA)
		if err != nil {
			t.Fatalf("dial A failed: %v", err)
		}
		defer connA.close()
		if got, err := connA.rpc("before-close"); err != nil || got != "rpc:before-close" {
			t.Fatalf("initial rpc failed: %q %v", got, err)
		}

		srv.cancel()
		_ = srv.ln.Close()
		srv.peers.close()

		select {
		case <-canceled:
		case <-time.After(time.Second):
			t.Fatal("closing listener did not cancel active LAN terminal")
		}

		select {
		case <-srv.peers.settledDone:
			t.Fatal("closing listener must not drop registry while terminal lease is unsettled")
		default:
		}

		beforeRevoke := findPeerByName(t, dir, "Closing-LAN-A")
		if !beforeRevoke.Connected || beforeRevoke.ActiveConnections != 1 {
			t.Fatalf("outstanding lease must remain visible after close window expires: %+v", beforeRevoke)
		}

		res, err := revokePairedPeerWithTimeout(dir, peerA.ID, 120*time.Millisecond)
		if err == nil || res.Revoked || !errors.Is(err, errPeerDisconnectIncomplete) {
			t.Fatalf("revoke must fail closed while closed listener still holds unsettled lease: res=%+v err=%v", res, err)
		}
		var discErr *peerRevokeDisconnectError
		if !errors.As(err, &discErr) || discErr.PendingConnections != 1 {
			t.Fatalf("expected PendingConnections=1, got %+v (%v)", discErr, err)
		}
		pendingView := findPeerByName(t, dir, "Closing-LAN-A")
		if !pendingView.Revoking || !pendingView.Connected || pendingView.ActiveConnections != 1 {
			t.Fatalf("pending revoke must remain visible while unsettled: %+v", pendingView)
		}

		if retryRes, retryErr := revokePairedPeerWithTimeout(dir, peerA.ID, 80*time.Millisecond); retryErr == nil || retryRes.Revoked || !errors.Is(retryErr, errPeerDisconnectIncomplete) {
			t.Fatalf("retry before settlement must still fail closed: res=%+v err=%v", retryRes, retryErr)
		}

		releaseSettled()
		select {
		case <-srv.peers.settledDone:
		case <-time.After(3 * time.Second):
			t.Fatal("closing listener registry did not clean up after terminal settled")
		}

		finalRes, finalErr := revokePairedPeer(dir, peerA.ID)
		if finalErr != nil || !finalRes.Revoked || finalRes.ID != peerA.ID || len(finalRes.Peers) != 0 {
			t.Fatalf("idempotent revoke retry must succeed after closed listener settles: res=%+v err=%v", finalRes, finalErr)
		}
		st, err := readSettings(dir)
		if err != nil || st.peerAllowed(peerA.ID) {
			t.Fatalf("credential must remain revoked after retry: err=%v allowed=%v", err, st.peerAllowed(peerA.ID))
		}
		if _, againErr := revokePairedPeer(dir, peerA.ID); !errors.Is(againErr, errPeerNotFound) {
			t.Fatalf("second revoke after completion must return not found, got %v", againErr)
		}
	})

	t.Run("tailscale", func(t *testing.T) {
		dir := t.TempDir()
		if _, err := mutate(dir, "enable", ""); err != nil {
			t.Fatal(err)
		}
		tsSrv := startTestTailnetServer(t, dir)
		tsSrv.peers.closeWait = 50 * time.Millisecond

		credA := pairPeerInTests(t, dir, "tailscale", "Closing-TS-A")
		peerA := findPeerByName(t, dir, "Closing-TS-A")

		canceled, releaseSettled := tsSrv.terminal.holdNextSettled()
		defer releaseSettled()

		connA, err := dialTailnetInTests(t, tsSrv.serve, dir, nil, &credA)
		if err != nil {
			t.Fatalf("dial tailnet A failed: %v", err)
		}
		defer connA.framed.close()
		if got, err := connA.framed.rpc("before-close"); err != nil || got != "rpc:before-close" {
			t.Fatalf("initial tailnet rpc failed: %q %v", got, err)
		}

		tsSrv.cancel()
		tsSrv.peers.close()

		select {
		case <-canceled:
		case <-time.After(time.Second):
			t.Fatal("closing listener did not cancel active Tailscale terminal")
		}

		select {
		case <-tsSrv.peers.settledDone:
			t.Fatal("closing Tailscale listener must not drop registry while terminal lease is unsettled")
		default:
		}

		res, err := revokePairedPeerWithTimeout(dir, peerA.ID, 120*time.Millisecond)
		if err == nil || res.Revoked || !errors.Is(err, errPeerDisconnectIncomplete) {
			t.Fatalf("revoke must fail closed while closed Tailscale listener still holds unsettled lease: res=%+v err=%v", res, err)
		}
		pendingView := findPeerByName(t, dir, "Closing-TS-A")
		if !pendingView.Revoking || !pendingView.Connected || pendingView.ActiveConnections != 1 {
			t.Fatalf("pending Tailscale revoke must remain visible while unsettled: %+v", pendingView)
		}

		releaseSettled()
		select {
		case <-tsSrv.peers.settledDone:
		case <-time.After(3 * time.Second):
			t.Fatal("closing Tailscale registry did not clean up after terminal settled")
		}

		finalRes, finalErr := revokePairedPeer(dir, peerA.ID)
		if finalErr != nil || !finalRes.Revoked || finalRes.ID != peerA.ID || len(finalRes.Peers) != 0 {
			t.Fatalf("idempotent Tailscale revoke retry must succeed after settlement: res=%+v err=%v", finalRes, finalErr)
		}
	})
}

func TestPolicyWatcherUsesConsistentCutForNewlyPairedPeers(t *testing.T) {
	t.Run("lan", func(t *testing.T) {
		dir := t.TempDir()
		if _, err := mutate(dir, "enable", ""); err != nil {
			t.Fatal(err)
		}
		srv := startTestLANServer(t, dir)

		entered := make(chan struct{})
		release := make(chan struct{})
		var once sync.Once
		srv.peers.setBeforePolicyEval(func() {
			once.Do(func() {
				close(entered)
				<-release
			})
		})
		defer srv.peers.setBeforePolicyEval(nil)

		policyDone := make(chan struct{})
		go func() {
			defer close(policyDone)
			srv.peers.enforcePolicy()
		}()

		select {
		case <-entered:
		case <-time.After(3 * time.Second):
			t.Fatal("enforcePolicy did not reach consistent-cut barrier")
		}

		type dialResult struct {
			peer *testFramedPeer
			err  error
		}
		dialDone := make(chan dialResult, 1)
		go func() {
			cred := pairPeerInTests(t, dir, "lan", "Fresh-LAN")
			leaf, key, reply := enrollLANLeafInTests(t, dir, cred.Secret, srv.ca.cert.Raw)
			if reply.Error != "" {
				dialDone <- dialResult{nil, errors.New(reply.Error)}
				return
			}
			conn, err := srv.dialWithCert(leaf, key)
			dialDone <- dialResult{conn, err}
		}()

		select {
		case res := <-dialDone:
			if res.peer != nil {
				res.peer.close()
			}
			t.Fatalf("new peer admission must serialize with enforcePolicy consistent cut: err=%v", res.err)
		case <-time.After(80 * time.Millisecond):
		}

		close(release)
		select {
		case <-policyDone:
		case <-time.After(3 * time.Second):
			t.Fatal("enforcePolicy did not finish after barrier release")
		}

		var fresh *testFramedPeer
		select {
		case res := <-dialDone:
			if res.err != nil {
				t.Fatalf("newly paired LAN peer failed to connect: %v", res.err)
			}
			fresh = res.peer
		case <-time.After(3 * time.Second):
			t.Fatal("newly paired LAN peer did not finish connecting")
		}
		defer fresh.close()

		if got, err := fresh.rpc("alive-after-cut"); err != nil || got != "rpc:alive-after-cut" {
			t.Fatalf("newly paired LAN peer was disrupted by stale policy snapshot: %q %v", got, err)
		}
		srv.peers.setBeforePolicyEval(nil)
		srv.peers.enforcePolicy()
		if got, err := fresh.rpc("alive-after-recheck"); err != nil || got != "rpc:alive-after-recheck" {
			t.Fatalf("newly paired LAN peer failed subsequent rpc: %q %v", got, err)
		}
	})

	t.Run("tailscale", func(t *testing.T) {
		dir := t.TempDir()
		if _, err := mutate(dir, "enable", ""); err != nil {
			t.Fatal(err)
		}
		tsSrv := startTestTailnetServer(t, dir)

		entered := make(chan struct{})
		release := make(chan struct{})
		var once sync.Once
		tsSrv.peers.setBeforePolicyEval(func() {
			once.Do(func() {
				close(entered)
				<-release
			})
		})
		defer tsSrv.peers.setBeforePolicyEval(nil)

		policyDone := make(chan struct{})
		go func() {
			defer close(policyDone)
			tsSrv.peers.enforcePolicy()
		}()

		select {
		case <-entered:
		case <-time.After(3 * time.Second):
			t.Fatal("enforcePolicy did not reach consistent-cut barrier")
		}

		type dialResult struct {
			peer testTailnetPeer
			err  error
		}
		dialDone := make(chan dialResult, 1)
		go func() {
			cred := pairPeerInTests(t, dir, "tailscale", "Fresh-TS")
			peer, err := dialTailnetInTests(t, tsSrv.serve, dir, nil, &cred)
			dialDone <- dialResult{peer, err}
		}()

		select {
		case res := <-dialDone:
			if res.peer.framed != nil {
				res.peer.framed.close()
			}
			t.Fatalf("new Tailscale peer admission must serialize with enforcePolicy consistent cut: err=%v", res.err)
		case <-time.After(80 * time.Millisecond):
		}

		close(release)
		select {
		case <-policyDone:
		case <-time.After(3 * time.Second):
			t.Fatal("enforcePolicy did not finish after barrier release")
		}

		var fresh testTailnetPeer
		select {
		case res := <-dialDone:
			if res.err != nil {
				t.Fatalf("newly paired Tailscale peer failed to connect: %v", res.err)
			}
			fresh = res.peer
		case <-time.After(3 * time.Second):
			t.Fatal("newly paired Tailscale peer did not finish connecting")
		}
		defer fresh.framed.close()

		if got, err := fresh.framed.rpc("alive-after-cut"); err != nil || got != "rpc:alive-after-cut" {
			t.Fatalf("newly paired Tailscale peer was disrupted by stale policy snapshot: %q %v", got, err)
		}
		tsSrv.peers.setBeforePolicyEval(nil)
		tsSrv.peers.enforcePolicy()
		if got, err := fresh.framed.rpc("alive-after-recheck"); err != nil || got != "rpc:alive-after-recheck" {
			t.Fatalf("newly paired Tailscale peer failed subsequent rpc: %q %v", got, err)
		}
	})
}

func TestLegacySharedCredentialCompatibilityAndRemoval(t *testing.T) {
	dir := t.TempDir()
	id, err := newIdentity()
	if err != nil {
		t.Fatal(err)
	}
	preUpgrade := struct {
		Version  int      `json:"version"`
		Name     string   `json:"name"`
		Enabled  bool     `json:"enabled"`
		Identity identity `json:"identity"`
		Revision uint64   `json:"revision"`
	}{
		Version:  2,
		Name:     "Host-PreUpgrade",
		Enabled:  true,
		Identity: id,
		Revision: 1,
	}
	if err := save(filepath.Join(dir, "sharing.json"), preUpgrade); err != nil {
		t.Fatal(err)
	}

	initialPeers, err := listPairedPeers(dir)
	if err != nil || len(initialPeers) != 1 || !initialPeers[0].Legacy || initialPeers[0].ID != legacyPeerID {
		t.Fatalf("expected single legacy peer entry, got %+v (err=%v)", initialPeers, err)
	}

	lanSrv := startTestLANServer(t, dir)
	tsSrv := startTestTailnetServer(t, dir)

	_, legacyKey, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	legacyLeaf, err := lanSrv.ca.issue(legacyKey.Public().(ed25519.PublicKey))
	if err != nil {
		t.Fatal(err)
	}
	legacyLANConn, err := lanSrv.dialWithCert(legacyLeaf, legacyKey)
	if err != nil {
		t.Fatalf("pre-upgrade LAN leaf cert must still connect: %v", err)
	}
	defer legacyLANConn.close()

	legacyCred := id.credential()
	legacyTSConn, err := dialTailnetInTests(t, tsSrv.serve, dir, nil, &legacyCred)
	if err != nil {
		t.Fatalf("pre-upgrade Tailscale shared secret must still connect: %v", err)
	}
	defer legacyTSConn.framed.close()

	legacyView := waitForPeerConnections(t, dir, legacyPeerID, 2)
	if legacyView.LastConnectedAt == nil || legacyView.ActiveConnections != 2 {
		t.Fatalf("expected legacy peer online with 2 connections, got %+v", legacyView)
	}

	modernCred := pairPeerInTests(t, dir, "lan", "Modern-Mac")
	modernLeaf, modernKey, modernReply := enrollLANLeafInTests(t, dir, modernCred.Secret, lanSrv.ca.cert.Raw)
	if modernReply.Error != "" {
		t.Fatalf("modern peer enroll failed: %+v", modernReply)
	}
	modernConn, err := lanSrv.dialWithCert(modernLeaf, modernKey)
	if err != nil {
		t.Fatalf("modern peer connect failed: %v", err)
	}
	defer modernConn.close()

	bothPeers, err := listPairedPeers(dir)
	if err != nil || len(bothPeers) != 2 {
		t.Fatalf("expected both modern and legacy peers, got %+v (err=%v)", bothPeers, err)
	}

	droppedLAN := make(chan error, 1)
	go func() {
		_, err := readTestFrame(legacyLANConn.conn)
		droppedLAN <- err
	}()
	droppedTS := make(chan error, 1)
	go func() {
		_, err := readTestFrame(legacyTSConn.framed.conn)
		droppedTS <- err
	}()

	revoked, err := revokePairedPeer(dir, legacyPeerID)
	if err != nil || !revoked.Revoked || !revoked.Legacy || len(revoked.Peers) != 1 || revoked.Peers[0].Name != "Modern-Mac" {
		t.Fatalf("unexpected legacy revoke result: %+v (err=%v)", revoked, err)
	}

	for name, ch := range map[string]chan error{"LAN": droppedLAN, "Tailscale": droppedTS} {
		select {
		case err := <-ch:
			if err == nil {
				t.Fatalf("legacy %s connection must close on removal", name)
			}
		case <-time.After(3 * time.Second):
			t.Fatalf("legacy %s connection did not disconnect immediately", name)
		}
	}

	if got, err := modernConn.rpc("ok"); err != nil || got != "rpc:ok" {
		t.Fatalf("modern peer rpc failed after legacy removal: %q %v", got, err)
	}

	if bad, err := lanSrv.dialWithCert(legacyLeaf, legacyKey); err == nil {
		bad.close()
		t.Fatal("removed legacy LAN cert was still accepted")
	}
	if _, _, rep := enrollLANLeafInTests(t, dir, id.Secret, lanSrv.ca.cert.Raw); rep.Error != "admission-denied" {
		t.Fatalf("removed legacy shared secret still enrolled: %+v", rep)
	}
	if _, err := dialTailnetInTests(t, tsSrv.serve, dir, nil, &legacyCred); err == nil {
		t.Fatal("removed legacy shared secret still connected over Tailscale")
	}

	modernConn2, err := lanSrv.dialWithCert(modernLeaf, modernKey)
	if err != nil {
		t.Fatalf("modern peer failed to reconnect after legacy removal: %v", err)
	}
	modernConn2.close()

	if _, err := revokePairedPeer(dir, legacyPeerID); !errors.Is(err, errPeerNotFound) {
		t.Fatalf("revoking legacy twice must report not found, got %v", err)
	}
}

func TestOldClientWithoutDeviceNamePairsWithDefaultPlaceholder(t *testing.T) {
	dir := t.TempDir()
	st, err := mutate(dir, "enable", "")
	if err != nil {
		t.Fatal(err)
	}
	code, err := issuePairingCode(dir)
	if err != nil {
		t.Fatal(err)
	}
	offer, pending, err := offerPairing(dir, st.Identity.generation(), "lan")
	if err != nil || offer.Error != "" {
		t.Fatalf("offer failed: %s %v", offer.Error, err)
	}
	proof, seal, err := (pairInput{Code: code.Code}).answer(offer)
	if err != nil {
		t.Fatal(err)
	}
	rawWire, err := json.Marshal(struct {
		Share []byte `json:"share"`
		Proof []byte `json:"proof"`
	}{proof.Share, proof.Proof})
	if err != nil {
		t.Fatal(err)
	}
	var decoded pairProof
	if err := json.Unmarshal(rawWire, &decoded); err != nil {
		t.Fatal(err)
	}
	reply, err := pending.redeem(decoded)
	if err != nil || reply.Error != "" {
		t.Fatalf("redeem without deviceName failed: %s %v", reply.Error, err)
	}
	cred, err := openPairReply(reply, seal, offer.Pin)
	if err != nil {
		t.Fatal(err)
	}
	peers, err := listPairedPeers(dir)
	if err != nil || len(peers) != 1 || peers[0].Name != defaultPairedPeerName || peers[0].Transport != "lan" {
		t.Fatalf("unexpected peer for old client: %+v (err=%v)", peers, err)
	}
	reloaded, err := readSettings(dir)
	if err != nil {
		t.Fatal(err)
	}
	if matchedID, ok := reloaded.matchSecret(cred.Secret); !ok || matchedID != peers[0].ID {
		t.Fatalf("old client secret did not match created peer %s", peers[0].ID)
	}
}

func TestResetRevokesAllIndividualAndLegacyPeers(t *testing.T) {
	dir := t.TempDir()
	id, err := newIdentity()
	if err != nil {
		t.Fatal(err)
	}
	preUpgrade := struct {
		Version  int      `json:"version"`
		Name     string   `json:"name"`
		Enabled  bool     `json:"enabled"`
		Identity identity `json:"identity"`
		Revision uint64   `json:"revision"`
	}{
		Version:  2,
		Name:     "Host-Reset",
		Enabled:  true,
		Identity: id,
		Revision: 1,
	}
	if err := save(filepath.Join(dir, "sharing.json"), preUpgrade); err != nil {
		t.Fatal(err)
	}
	credA := pairPeerInTests(t, dir, "lan", "One")
	credB := pairPeerInTests(t, dir, "tailscale", "Two")
	before, err := listPairedPeers(dir)
	if err != nil || len(before) != 3 {
		t.Fatalf("expected 3 peers (2 individual + 1 legacy), got %+v (err=%v)", before, err)
	}

	reset, err := mutate(dir, "reset", "")
	if err != nil {
		t.Fatal(err)
	}
	after, err := listPairedPeers(dir)
	if err != nil || len(after) != 0 {
		t.Fatalf("reset must remove all peers including legacy, got %+v (err=%v)", after, err)
	}
	for label, secret := range map[string][]byte{"legacy": id.Secret, "peerA": credA.Secret, "peerB": credB.Secret} {
		if _, ok := reset.matchSecret(secret); ok {
			t.Fatalf("%s secret remained valid after reset", label)
		}
	}
}

func TestStaleActiveConnectionFileIgnoredWhenLockReleased(t *testing.T) {
	dir := t.TempDir()
	if _, err := mutate(dir, "enable", ""); err != nil {
		t.Fatal(err)
	}
	_ = pairPeerInTests(t, dir, "lan", "Ghost")
	peers, err := listPairedPeers(dir)
	if err != nil || len(peers) != 1 {
		t.Fatalf("expected 1 peer, got %+v (err=%v)", peers, err)
	}
	activeDir := activeConnectionsDir(dir)
	if err := ensurePrivateDir(activeDir); err != nil {
		t.Fatal(err)
	}
	if err := save(filepath.Join(activeDir, "lan-dead.json"), activeRegistryFile{
		Link:           "lan",
		ControlAddress: "127.0.0.1:1",
		ControlToken:   "stale",
	}); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(activeDir, "lan-dead.lock"), nil, 0600); err != nil {
		t.Fatal(err)
	}
	got, err := listPairedPeers(dir)
	if err != nil || len(got) != 1 || got[0].Connected || got[0].ActiveConnections != 0 {
		t.Fatalf("unlocked stale connection file must not mark peer online: %+v (err=%v)", got, err)
	}
}

func TestEnsurePrivateDirAndConcurrentRegistries(t *testing.T) {
	dir := t.TempDir()
	if _, err := mutate(dir, "enable", ""); err != nil {
		t.Fatal(err)
	}
	activeDir := activeConnectionsDir(dir)
	if err := ensurePrivateDir(activeDir); err != nil {
		t.Fatalf("first ensurePrivateDir failed: %v", err)
	}
	if err := ensurePrivateDir(activeDir); err != nil {
		t.Fatalf("second ensurePrivateDir failed: %v", err)
	}
	st, err := readSettings(dir)
	if err != nil {
		t.Fatal(err)
	}
	var opened atomic.Int32
	reg1, err := newPeerSessionRegistry(t.Context(), dir, "lan", st.Identity.generation())
	if err != nil {
		t.Fatalf("first registry failed: %v", err)
	}
	opened.Add(1)
	defer reg1.close()
	reg2, err := newPeerSessionRegistry(t.Context(), dir, "tailscale", st.Identity.generation())
	if err != nil {
		t.Fatalf("second registry failed: %v", err)
	}
	opened.Add(1)
	defer reg2.close()
	if opened.Load() != 2 {
		t.Fatalf("expected 2 live registries, got %d", opened.Load())
	}
}
