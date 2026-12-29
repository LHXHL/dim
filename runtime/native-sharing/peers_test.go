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
	"testing"
	"time"

	"github.com/arcships/rutis-network/link/tcp"
)

type testLANServer struct {
	dir        string
	settings   settings
	serverCert tls.Certificate
	ca         lanIssuer
	ln         net.Listener
	peers      *peerSessionRegistry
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
	cfg := terminalSessionConfig{
		Link:        "lan",
		SettingsDir: dir,
		Generation:  gen,
	}
	srv := &testLANServer{
		dir:        dir,
		settings:   st,
		serverCert: serverCert,
		ca:         ca,
		ln:         ln,
		peers:      peers,
		cancel:     cancel,
	}
	srv.wg.Add(1)
	go func() {
		defer srv.wg.Done()
		for {
			raw, err := ln.Accept()
			if err != nil {
				return
			}
			srv.wg.Add(1)
			go func() {
				defer srv.wg.Done()
				connCtx, connCancel := context.WithCancel(ctx)
				defer connCancel()
				stopClose := context.AfterFunc(connCtx, func() { _ = raw.Close() })
				defer stopClose()

				var peerID string
				tlsCfg := &tls.Config{
					MinVersion:             tls.VersionTLS13,
					NextProtos:             []string{lanAdmissionALPN},
					SessionTicketsDisabled: true,
					Certificates:           []tls.Certificate{serverCert},
					ClientCAs:              caPool,
					ClientAuth:             tls.RequireAndVerifyClientCert,
					VerifyConnection: func(cs tls.ConnectionState) error {
						if cs.NegotiatedProtocol != lanAdmissionALPN || len(cs.VerifiedChains) == 0 || len(cs.PeerCertificates) == 0 {
							return errCredential
						}
						id := peerIDFromCertificate(cs.PeerCertificates[0])
						latest, err := readSettings(dir)
						if err != nil || latest.admissionError(gen, "lan") != "" || !latest.peerAllowed(id) {
							return errCredential
						}
						peerID = id
						return nil
					},
				}
				secure := tls.Server(raw, tlsCfg)
				if err := secure.HandshakeContext(connCtx); err != nil {
					_ = secure.Close()
					return
				}
				if err := confirmLANAdmission(secure, cfg, peerID); err != nil {
					_ = secure.Close()
					return
				}
				connID, ok := peers.track(peerID, connCancel)
				if !ok {
					_ = secure.Close()
					return
				}
				defer peers.untrack(peerID, connID)
				buf := make([]byte, 256)
				for {
					n, err := secure.Read(buf)
					if err != nil {
						return
					}
					if _, err := secure.Write(buf[:n]); err != nil {
						return
					}
				}
			}()
		}
	}()
	t.Cleanup(func() {
		cancel()
		_ = ln.Close()
		peers.close()
		srv.wg.Wait()
	})
	return srv
}

func (s *testLANServer) dialWithCert(leafDER []byte, key ed25519.PrivateKey) (*tls.Conn, error) {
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
	return conn, nil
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
	defer connA.Close()

	connB, err := srv.dialWithCert(leafB, keyB)
	if err != nil {
		t.Fatalf("dial B failed: %v", err)
	}
	defer connB.Close()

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
		var b [16]byte
		_, err := connA.Read(b[:])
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

	if _, err := connB.Write([]byte("ping")); err != nil {
		t.Fatalf("other peer LAN connection was interrupted on write: %v", err)
	}
	replyBuf := make([]byte, 4)
	if _, err := io.ReadFull(connB, replyBuf); err != nil || string(replyBuf) != "ping" {
		t.Fatalf("other peer LAN connection was interrupted on read: %q %v", replyBuf, err)
	}

	if badConn, err := srv.dialWithCert(leafA, keyA); err == nil {
		_ = badConn.Close()
		t.Fatal("removed peer reconnected with revoked LAN leaf certificate")
	}
	if _, _, enrollAgain := enrollLANLeafInTests(t, dir, credA.Secret, srv.ca.cert.Raw); enrollAgain.Error != "admission-denied" {
		t.Fatalf("removed peer re-enrolled with revoked secret: %+v", enrollAgain)
	}

	connB2, err := srv.dialWithCert(leafB, keyB)
	if err != nil {
		t.Fatalf("other peer failed to reconnect with existing leaf cert: %v", err)
	}
	_ = connB2.Close()

	credA2 := pairPeerInTests(t, dir, "lan", "Laptop-A")
	leafA2, keyA2, replyA2 := enrollLANLeafInTests(t, dir, credA2.Secret, srv.ca.cert.Raw)
	if replyA2.Error != "" || len(leafA2) == 0 {
		t.Fatalf("re-paired peer A failed to enroll: %+v", replyA2)
	}
	connA2, err := srv.dialWithCert(leafA2, keyA2)
	if err != nil {
		t.Fatalf("re-paired peer A failed to connect: %v", err)
	}
	_ = connA2.Close()

	finalPeers, err := listPairedPeers(dir)
	if err != nil || len(finalPeers) != 2 {
		t.Fatalf("expected 2 peers after re-pairing, got %+v (err=%v)", finalPeers, err)
	}
}

type testTailnetPeer struct {
	conn *tls.Conn
	cred credential
}

func startTestTailnetServer(t *testing.T, dir string) (*tailnetSessions, func(net.Conn)) {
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
	srv := &tailnetSessions{
		terminal: terminalSessions{
			config: terminalSessionConfig{
				Link:        "tailscale",
				SettingsDir: dir,
				Generation:  gen,
			},
		},
		tls: &tls.Config{
			MinVersion:             tls.VersionTLS13,
			NextProtos:             []string{"dim-tailnet/1", "dim-tailnet-pair/1"},
			SessionTicketsDisabled: true,
			Certificates:           []tls.Certificate{cert},
		},
		peers: peers,
	}
	var wg sync.WaitGroup
	t.Cleanup(func() {
		cancel()
		peers.close()
		wg.Wait()
	})
	serveConn := func(raw net.Conn) {
		wg.Add(1)
		go func() {
			defer wg.Done()
			connCtx, connCancel := context.WithCancel(ctx)
			defer connCancel()
			stopClose := context.AfterFunc(connCtx, func() { _ = raw.Close() })
			defer stopClose()

			admitted, peerID, err := srv.admit(connCtx, raw)
			if err != nil {
				_ = raw.Close()
				return
			}
			connID, ok := peers.track(peerID, connCancel)
			if !ok {
				_ = admitted.Close()
				return
			}
			defer peers.untrack(peerID, connID)
			buf := make([]byte, 256)
			for {
				n, err := admitted.Read(buf)
				if err != nil {
					return
				}
				if _, err := admitted.Write(buf[:n]); err != nil {
					return
				}
			}
		}()
	}
	return srv, serveConn
}

func dialTailnetInTests(t *testing.T, serveConn func(net.Conn), dir string, pair *pairInput, token *credential) (testTailnetPeer, error) {
	t.Helper()
	clientRaw, serverRaw := net.Pipe()
	serveConn(serverRaw)

	readyDir := t.TempDir()
	clientSession := &tailnetSessions{
		terminal: terminalSessions{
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
	admitted, _, err := clientSession.admit(t.Context(), clientRaw)
	if err != nil {
		_ = clientRaw.Close()
		return testTailnetPeer{}, err
	}
	return testTailnetPeer{conn: admitted.(*tls.Conn), cred: *clientSession.token}, nil
}

func TestTailscalePerPeerLifecycleAndRevocation(t *testing.T) {
	dir := t.TempDir()
	if _, err := mutate(dir, "enable", ""); err != nil {
		t.Fatal(err)
	}
	_, serveConn := startTestTailnetServer(t, dir)

	codeA, err := issuePairingCode(dir)
	if err != nil {
		t.Fatal(err)
	}
	peerConnA, err := dialTailnetInTests(t, serveConn, dir, &pairInput{Code: codeA.Code, DeviceName: "Mac-TS"}, nil)
	if err != nil {
		t.Fatalf("pair/connect Mac-TS failed: %v", err)
	}
	defer peerConnA.conn.Close()

	codeB, err := issuePairingCode(dir)
	if err != nil {
		t.Fatal(err)
	}
	peerConnB, err := dialTailnetInTests(t, serveConn, dir, &pairInput{Code: codeB.Code, DeviceName: "Linux-TS"}, nil)
	if err != nil {
		t.Fatalf("pair/connect Linux-TS failed: %v", err)
	}
	defer peerConnB.conn.Close()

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
		var b [16]byte
		_, err := peerConnA.conn.Read(b[:])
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

	if _, err := peerConnB.conn.Write([]byte("pong")); err != nil {
		t.Fatalf("other Tailscale peer write failed: %v", err)
	}
	buf := make([]byte, 4)
	if _, err := io.ReadFull(peerConnB.conn, buf); err != nil || string(buf) != "pong" {
		t.Fatalf("other Tailscale peer read failed: %q %v", buf, err)
	}

	if _, err := dialTailnetInTests(t, serveConn, dir, nil, &peerConnA.cred); err == nil {
		t.Fatal("removed Tailscale peer reconnected with revoked secret")
	}

	peerConnB2, err := dialTailnetInTests(t, serveConn, dir, nil, &peerConnB.cred)
	if err != nil {
		t.Fatalf("other Tailscale peer failed to reconnect: %v", err)
	}
	_ = peerConnB2.conn.Close()

	codeA2, err := issuePairingCode(dir)
	if err != nil {
		t.Fatal(err)
	}
	peerConnA2, err := dialTailnetInTests(t, serveConn, dir, &pairInput{Code: codeA2.Code, DeviceName: "Mac-TS"}, nil)
	if err != nil {
		t.Fatalf("removed Tailscale peer failed to re-pair: %v", err)
	}
	_ = peerConnA2.conn.Close()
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
	_, serveTailnet := startTestTailnetServer(t, dir)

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
	defer legacyLANConn.Close()

	legacyCred := id.credential()
	legacyTSConn, err := dialTailnetInTests(t, serveTailnet, dir, nil, &legacyCred)
	if err != nil {
		t.Fatalf("pre-upgrade Tailscale shared secret must still connect: %v", err)
	}
	defer legacyTSConn.conn.Close()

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
	defer modernConn.Close()

	bothPeers, err := listPairedPeers(dir)
	if err != nil || len(bothPeers) != 2 {
		t.Fatalf("expected both modern and legacy peers, got %+v (err=%v)", bothPeers, err)
	}

	droppedLAN := make(chan error, 1)
	go func() {
		var b [8]byte
		_, err := legacyLANConn.Read(b[:])
		droppedLAN <- err
	}()
	droppedTS := make(chan error, 1)
	go func() {
		var b [8]byte
		_, err := legacyTSConn.conn.Read(b[:])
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

	if _, err := modernConn.Write([]byte("ok")); err != nil {
		t.Fatalf("modern peer connection was interrupted by legacy removal: %v", err)
	}
	echo := make([]byte, 2)
	if _, err := io.ReadFull(modernConn, echo); err != nil || string(echo) != "ok" {
		t.Fatalf("modern peer echo failed after legacy removal: %q %v", echo, err)
	}

	if bad, err := lanSrv.dialWithCert(legacyLeaf, legacyKey); err == nil {
		_ = bad.Close()
		t.Fatal("removed legacy LAN cert was still accepted")
	}
	if _, _, rep := enrollLANLeafInTests(t, dir, id.Secret, lanSrv.ca.cert.Raw); rep.Error != "admission-denied" {
		t.Fatalf("removed legacy shared secret still enrolled: %+v", rep)
	}
	if _, err := dialTailnetInTests(t, serveTailnet, dir, nil, &legacyCred); err == nil {
		t.Fatal("removed legacy shared secret still connected over Tailscale")
	}

	modernConn2, err := lanSrv.dialWithCert(modernLeaf, modernKey)
	if err != nil {
		t.Fatalf("modern peer failed to reconnect after legacy removal: %v", err)
	}
	_ = modernConn2.Close()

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
	if err := os.MkdirAll(activeDir, 0700); err != nil {
		t.Fatal(err)
	}
	if err := save(filepath.Join(activeDir, "lan-dead.json"), activeConnectionsFile{
		Link:  "lan",
		Peers: map[string]int{peers[0].ID: 3},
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
