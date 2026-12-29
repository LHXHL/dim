package main

import (
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/binary"
	"errors"
	"io"
	"net"
	"os"
	"strconv"
	"sync"
	"time"

	"github.com/arcships/rutis-network/link/tcp"
	"github.com/arcships/rutis/go/rutis"
)

const (
	lanAdmissionALPN      = "rutis-admit/1"
	lanAdmissionOpenTag   = byte(1)
	lanAdmissionReadyTag  = byte(0x81)
	lanAdmissionRejectTag = byte(0xff)
	lanHandshakeTimeout   = 10 * time.Second
	lanMaxPending         = 64
)

type lanTerminalConfig struct {
	BindHost       string                `json:"bindHost,omitempty"`
	Port           int                   `json:"port"`
	ControlService string                `json:"controlService"`
	Terminal       terminalSessionConfig `json:"terminal"`
}

type lanControlStatus struct {
	Cursor       string `json:"cursor"`
	Phase        string `json:"phase"`
	LocalAddress string `json:"localAddress,omitempty"`
	LastError    string `json:"lastError,omitempty"`
}

type lanTerminalControl struct {
	row     context.Context
	mu      sync.Mutex
	seq     uint64
	status  lanControlStatus
	changed chan struct{}
}

func newLANTerminalControl(row context.Context) *lanTerminalControl {
	return &lanTerminalControl{
		row:     row,
		status:  lanControlStatus{Cursor: "0", Phase: "starting"},
		changed: make(chan struct{}),
	}
}

func (c *lanTerminalControl) set(phase, localAddress, lastError string) {
	c.mu.Lock()
	c.seq++
	c.status = lanControlStatus{
		Cursor:       strconv.FormatUint(c.seq, 10),
		Phase:        phase,
		LocalAddress: localAddress,
		LastError:    lastError,
	}
	close(c.changed)
	c.changed = make(chan struct{})
	c.mu.Unlock()
}

func (c *lanTerminalControl) Status(_ context.Context) (lanControlStatus, error) {
	if c.row != nil {
		if err := c.row.Err(); err != nil {
			return lanControlStatus{}, err
		}
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.status, nil
}

func (c *lanTerminalControl) WaitForChange(ctx context.Context, cursor string) (lanControlStatus, error) {
	var rowDone <-chan struct{}
	if c.row != nil {
		if err := c.row.Err(); err != nil {
			return lanControlStatus{}, err
		}
		rowDone = c.row.Done()
	}
	for {
		c.mu.Lock()
		if c.status.Cursor != cursor {
			st := c.status
			c.mu.Unlock()
			return st, nil
		}
		ch := c.changed
		c.mu.Unlock()
		select {
		case <-ctx.Done():
			return lanControlStatus{}, ctx.Err()
		case <-rowDone:
			return lanControlStatus{}, c.row.Err()
		case <-ch:
		}
	}
}

func lanTerminalError(err error) string {
	if code := tcp.TransportErrorCode(err); code != "connection-failed" {
		return code
	}
	return err.Error()
}

var lanTerminalRow = rutis.Define(rutis.Plugin[lanTerminalConfig]{
	Name:     "dim-lan-terminal",
	Provides: rutis.Provides{"lanControl": rutis.MethodsOf[*lanTerminalControl]()},
	Apply: func(row *rutis.Ctx, cfg lanTerminalConfig) error {
		serviceName := cfg.ControlService
		if serviceName == "" {
			serviceName = "lanControl"
		}
		ctrl := newLANTerminalControl(row)
		fail := func(detail string) error {
			ctrl.set("failed", "", detail)
			row.Provide(serviceName, ctrl)
			return nil
		}
		if cfg.Terminal.TLS == nil || cfg.Terminal.SettingsDir == "" || cfg.Terminal.Endpoint == "" {
			return fail("lan terminal listener requires TLS material, settings directory, and endpoint")
		}
		caPEM, err := os.ReadFile(cfg.Terminal.TLS.CA)
		if err != nil {
			return fail(err.Error())
		}
		caPool := x509.NewCertPool()
		if !caPool.AppendCertsFromPEM(caPEM) {
			return fail("invalid LAN client issuer certificate")
		}
		serverCert, err := tls.LoadX509KeyPair(cfg.Terminal.TLS.Cert, cfg.Terminal.TLS.Key)
		if err != nil {
			return fail(err.Error())
		}
		bindHost := cfg.BindHost
		if bindHost == "" {
			bindHost = "0.0.0.0"
		}
		ln, err := (&net.ListenConfig{}).Listen(row, "tcp", net.JoinHostPort(bindHost, strconv.Itoa(cfg.Port)))
		if err != nil {
			return fail(lanTerminalError(err))
		}
		peers, err := newPeerSessionRegistry(row, cfg.Terminal.SettingsDir, cfg.Terminal.Link, cfg.Terminal.Generation)
		if err != nil {
			_ = ln.Close()
			return fail(err.Error())
		}
		ctrl.set("listening", ln.Addr().String(), "")
		row.Provide(serviceName, ctrl)
		row.Effect(func(context.Context) error {
			_ = ln.Close()
			peers.close()
			return nil
		})
		sessions := &terminalSessions{row: row, config: cfg.Terminal}
		row.Go(func(ctx context.Context) error {
			serveLANTerminal(ctx, row, ln, caPool, serverCert, cfg.Terminal, sessions, peers, ctrl)
			return nil
		})
		return nil
	},
})

func serveLANTerminal(
	ctx context.Context,
	rowCtx context.Context,
	ln net.Listener,
	caPool *x509.CertPool,
	serverCert tls.Certificate,
	cfg terminalSessionConfig,
	sessions *terminalSessions,
	peers *peerSessionRegistry,
	ctrl *lanTerminalControl,
) {
	defer ln.Close()
	stop := context.AfterFunc(ctx, func() { _ = ln.Close() })
	defer stop()
	slots := make(chan struct{}, lanMaxPending)
	var wg sync.WaitGroup
	defer wg.Wait()
	for ctx.Err() == nil {
		raw, err := ln.Accept()
		if err != nil {
			if ctx.Err() == nil {
				ctrl.set("failed", "", lanTerminalError(err))
			}
			return
		}
		select {
		case slots <- struct{}{}:
		default:
			_ = raw.Close()
			continue
		}
		wg.Add(1)
		go func() {
			defer wg.Done()
			defer func() { <-slots }()
			handleLANTerminalConn(ctx, rowCtx, raw, caPool, serverCert, cfg, sessions, peers)
		}()
	}
}

func handleLANTerminalConn(
	ctx context.Context,
	rowCtx context.Context,
	raw net.Conn,
	caPool *x509.CertPool,
	serverCert tls.Certificate,
	cfg terminalSessionConfig,
	sessions *terminalSessions,
	peers *peerSessionRegistry,
) {
	connCtx, cancel := context.WithCancel(ctx)
	defer cancel()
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
		GetConfigForClient: func(*tls.ClientHelloInfo) (*tls.Config, error) {
			st, err := readSettings(cfg.SettingsDir)
			if err != nil {
				return nil, err
			}
			if reason := st.admissionError(cfg.Generation, cfg.Link); reason != "" {
				return nil, errors.New(reason)
			}
			return nil, nil
		},
		VerifyConnection: func(cs tls.ConnectionState) error {
			if cs.NegotiatedProtocol != lanAdmissionALPN {
				return errors.New("incompatible-admission")
			}
			if len(cs.VerifiedChains) == 0 || len(cs.PeerCertificates) == 0 {
				return errCredential
			}
			id := peerIDFromCertificate(cs.PeerCertificates[0])
			st, err := readSettings(cfg.SettingsDir)
			if err != nil {
				return err
			}
			if reason := st.admissionError(cfg.Generation, cfg.Link); reason != "" {
				return errors.New(reason)
			}
			if !st.peerAllowed(id) {
				return errCredential
			}
			peerID = id
			return nil
		},
	}

	secure := tls.Server(raw, tlsCfg)
	handshakeCtx, stopHandshake := context.WithTimeout(connCtx, lanHandshakeTimeout)
	err := secure.HandshakeContext(handshakeCtx)
	stopHandshake()
	if err != nil {
		_ = secure.Close()
		return
	}
	if err := secure.SetDeadline(time.Now().Add(lanHandshakeTimeout)); err != nil {
		_ = secure.Close()
		return
	}
	lease, err := confirmLANAdmission(connCtx, secure, peerID, cancel, peers)
	if err != nil {
		_ = secure.Close()
		return
	}
	defer func() {
		cancel()
		_ = secure.Close()
		lease.finish()
	}()
	if err := secure.SetDeadline(time.Time{}); err != nil {
		return
	}
	if connCtx.Err() != nil {
		return
	}

	done, err := tcp.OpenManaged(connCtx, rowCtx, secure, tcp.Sessions{Open: sessions.openForPeer(connCtx, lease)})
	if err != nil {
		return
	}
	<-done
}

func confirmLANAdmission(ctx context.Context, conn net.Conn, peerID string, cancel context.CancelFunc, peers *peerSessionRegistry) (*peerSessionLease, error) {
	var header [4]byte
	if _, err := io.ReadFull(conn, header[:]); err != nil {
		return nil, err
	}
	size := binary.BigEndian.Uint32(header[:])
	if size == 0 || size > 65536 {
		_ = writeLANAdmissionRecord(conn, lanAdmissionRejectTag, []byte{4})
		return nil, errors.New("admission-malformed")
	}
	payload := make([]byte, size)
	if _, err := io.ReadFull(conn, payload); err != nil {
		return nil, err
	}
	if payload[0] != lanAdmissionOpenTag || len(payload) != 1 {
		_ = writeLANAdmissionRecord(conn, lanAdmissionRejectTag, []byte{4})
		return nil, errors.New("admission-malformed")
	}
	lease, err := peers.admitPeer(peerID, cancel)
	if err != nil {
		_ = writeLANAdmissionRecord(conn, lanAdmissionRejectTag, []byte{1})
		return nil, err
	}
	if ctx.Err() != nil {
		_ = writeLANAdmissionRecord(conn, lanAdmissionRejectTag, []byte{1})
		lease.finish()
		return nil, errCredential
	}
	if err := writeLANAdmissionRecord(conn, lanAdmissionReadyTag, nil); err != nil {
		lease.finish()
		return nil, err
	}
	return lease, nil
}

func writeLANAdmissionRecord(w io.Writer, tag byte, data []byte) error {
	buf := make([]byte, 5+len(data))
	binary.BigEndian.PutUint32(buf, uint32(1+len(data)))
	buf[4] = tag
	copy(buf[5:], data)
	_, err := w.Write(buf)
	return err
}
