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
	mu      sync.Mutex
	seq     uint64
	status  lanControlStatus
	changed chan struct{}
}

func newLANTerminalControl() *lanTerminalControl {
	return &lanTerminalControl{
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
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.status, nil
}

func (c *lanTerminalControl) WaitForChange(ctx context.Context, cursor string) (lanControlStatus, error) {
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
		case <-ch:
		}
	}
}

var lanTerminalRow = rutis.Define(rutis.Plugin[lanTerminalConfig]{
	Name:     "dim-lan-terminal",
	Provides: rutis.Provides{"lanControl": rutis.MethodsOf[*lanTerminalControl]()},
	Apply: func(row *rutis.Ctx, cfg lanTerminalConfig) error {
		if cfg.Terminal.TLS == nil || cfg.Terminal.SettingsDir == "" || cfg.Terminal.Endpoint == "" {
			return errors.New("lan terminal listener requires TLS material, settings directory, and endpoint")
		}
		caPEM, err := os.ReadFile(cfg.Terminal.TLS.CA)
		if err != nil {
			return err
		}
		caPool := x509.NewCertPool()
		if !caPool.AppendCertsFromPEM(caPEM) {
			return errors.New("invalid LAN client issuer certificate")
		}
		serverCert, err := tls.LoadX509KeyPair(cfg.Terminal.TLS.Cert, cfg.Terminal.TLS.Key)
		if err != nil {
			return err
		}
		bindHost := cfg.BindHost
		if bindHost == "" {
			bindHost = "0.0.0.0"
		}
		ln, err := (&net.ListenConfig{}).Listen(row, "tcp", net.JoinHostPort(bindHost, strconv.Itoa(cfg.Port)))
		if err != nil {
			return err
		}
		peers, err := newPeerSessionRegistry(row, cfg.Terminal.SettingsDir, cfg.Terminal.Link, cfg.Terminal.Generation)
		if err != nil {
			_ = ln.Close()
			return err
		}
		ctrl := newLANTerminalControl()
		ctrl.set("listening", ln.Addr().String(), "")
		serviceName := cfg.ControlService
		if serviceName == "" {
			serviceName = "lanControl"
		}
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
	row *rutis.Ctx,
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
				ctrl.set("failed", "", err.Error())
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
			handleLANTerminalConn(ctx, row, raw, caPool, serverCert, cfg, sessions, peers)
		}()
	}
}

func handleLANTerminalConn(
	ctx context.Context,
	row *rutis.Ctx,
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
	if err := confirmLANAdmission(secure, cfg, peerID); err != nil {
		_ = secure.Close()
		return
	}
	if err := secure.SetDeadline(time.Time{}); err != nil {
		_ = secure.Close()
		return
	}
	connID, ok := peers.track(peerID, cancel)
	if !ok {
		_ = secure.Close()
		return
	}
	defer peers.untrack(peerID, connID)

	done, err := tcp.OpenManaged(connCtx, row, secure, tcp.Sessions{Open: sessions.Open})
	if err != nil {
		_ = secure.Close()
		return
	}
	<-done
}

func confirmLANAdmission(conn net.Conn, cfg terminalSessionConfig, peerID string) error {
	var header [4]byte
	if _, err := io.ReadFull(conn, header[:]); err != nil {
		return err
	}
	size := binary.BigEndian.Uint32(header[:])
	if size == 0 || size > 65536 {
		_ = writeLANAdmissionRecord(conn, lanAdmissionRejectTag, []byte{4})
		return errors.New("admission-malformed")
	}
	payload := make([]byte, size)
	if _, err := io.ReadFull(conn, payload); err != nil {
		return err
	}
	if payload[0] != lanAdmissionOpenTag || len(payload) != 1 {
		_ = writeLANAdmissionRecord(conn, lanAdmissionRejectTag, []byte{4})
		return errors.New("admission-malformed")
	}
	st, err := readSettings(cfg.SettingsDir)
	if err != nil || st.admissionError(cfg.Generation, cfg.Link) != "" || !st.peerAllowed(peerID) {
		_ = writeLANAdmissionRecord(conn, lanAdmissionRejectTag, []byte{1})
		return errCredential
	}
	return writeLANAdmissionRecord(conn, lanAdmissionReadyTag, nil)
}

func writeLANAdmissionRecord(w io.Writer, tag byte, data []byte) error {
	buf := make([]byte, 5+len(data))
	binary.BigEndian.PutUint32(buf, uint32(1+len(data)))
	buf[4] = tag
	copy(buf[5:], data)
	_, err := w.Write(buf)
	return err
}
