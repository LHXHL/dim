package main

import (
	"context"
	"crypto/ed25519"
	"crypto/tls"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"path/filepath"
	"sync/atomic"
	"time"

	"github.com/arcships/rutis-network/link/tcp"
	"github.com/arcships/rutis/go/rutis"
)

const tailnetAdmissionTimeout = 10 * time.Second

type tailnetSessionConfig struct {
	Pair     *pairInput            `json:"pair,omitempty"`
	Terminal terminalSessionConfig `json:"terminal"`
	Token    *credential           `json:"token,omitempty"`
}

type tailnetSessions struct {
	terminal terminalSessions
	tls      *tls.Config
	pair     *pairInput
	token    *credential
	peers    *peerSessionRegistry
	dialed   atomic.Bool
	ended    chan struct{}
	goFn     func(func(context.Context) error)
}

func (s *tailnetSessions) spawn(fn func(context.Context) error) {
	if s.goFn != nil {
		s.goFn(fn)
		return
	}
	s.terminal.row.Go(fn)
}

type tailnetSessionEnd struct{ done <-chan struct{} }

func (e *tailnetSessionEnd) Wait(ctx context.Context) error {
	select {
	case <-e.done:
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}

var tailnetSessionRow = rutis.Define(rutis.Plugin[tailnetSessionConfig]{
	Name:     "dim-tailnet-sessions",
	Provides: rutis.Provides{"rutis/sessions": rutis.MethodsOf[*tailnetSessions](), "tailnetSession": rutis.MethodsOf[*tailnetSessionEnd]()},
	Apply: func(row *rutis.Ctx, cfg tailnetSessionConfig) error {
		s := &tailnetSessions{terminal: terminalSessions{row: row, config: cfg.Terminal}, token: cfg.Token, pair: cfg.Pair, ended: make(chan struct{}), tls: &tls.Config{MinVersion: tls.VersionTLS13, NextProtos: []string{"dim-tailnet/1"}, SessionTicketsDisabled: true}}
		if cfg.Token == nil && cfg.Pair == nil {
			st, err := readSettings(cfg.Terminal.SettingsDir)
			if err != nil {
				return err
			}
			cert, err := st.Identity.certificate()
			if err != nil {
				return err
			}
			s.tls.Certificates = []tls.Certificate{cert}
			s.tls.NextProtos = append(s.tls.NextProtos, "dim-tailnet-pair/1")
			peers, err := newPeerSessionRegistry(row, cfg.Terminal.SettingsDir, cfg.Terminal.Link, cfg.Terminal.Generation)
			if err != nil {
				return err
			}
			s.peers = peers
			row.Effect(func(context.Context) error {
				peers.close()
				return nil
			})
		} else {
			if cfg.Pair != nil {
				s.token = &credential{}
				s.tls.NextProtos = []string{"dim-tailnet-pair/1"}
			}
			s.tls.InsecureSkipVerify = true
			s.tls.VerifyConnection = func(state tls.ConnectionState) error {
				if len(state.PeerCertificates) != 1 {
					return errPinMismatch
				}
				public := state.PeerCertificates[0].PublicKey
				if cfg.Pair != nil {
					if len(cfg.Pair.Expected) == 0 {
						if _, ok := public.(ed25519.PublicKey); !ok {
							return errPinMismatch
						}
						return nil
					}
					return verifyInstanceKey(public, cfg.Pair.Expected)
				}
				return verifyInstanceKey(public, cfg.Token.Pin)
			}
		}
		row.Provide("tailnetSession", &tailnetSessionEnd{s.ended})
		row.Provide("rutis/sessions", s)
		return nil
	},
})

func (s *tailnetSessions) Open(_ context.Context, far tcp.Far) (tcp.Near, error) {
	if s.token != nil && !s.dialed.CompareAndSwap(false, true) {
		return tcp.Near{}, net.ErrClosed
	}
	raw, bridge := net.Pipe()
	rowCtx := s.terminal.context()
	ctx, cancel := context.WithCancel(rowCtx)
	stop := context.AfterFunc(ctx, func() { raw.Close(); bridge.Close() })
	sent := make(chan struct{})
	s.spawn(func(context.Context) error {
		defer close(sent)
		defer bridge.Close()
		buf := make([]byte, 32<<10)
		for {
			n, err := bridge.Read(buf)
			if err != nil || far.Send(buf[:n]) != nil {
				return nil
			}
		}
	})
	s.spawn(func(context.Context) error {
		defer func() {
			raw.Close()
			select {
			case <-sent:
			case <-ctx.Done():
			case <-time.After(tailnetAdmissionTimeout):
			}
			cancel()
			stop()
			bridge.Close()
			far.Close(tcp.CloseReason{Kind: "done"})
			if s.token != nil {
				close(s.ended)
			}
		}()
		conn, lease, err := s.admit(ctx, raw, cancel)
		if err != nil {
			if s.token != nil {
				reason := err.Error()
				if errors.Is(err, errPairingCode) || errors.Is(err, errCredential) {
					reason = pairingErrorCode(err)
				}
				if errors.Is(err, errPinMismatch) {
					reason = "pin-mismatch"
				}
				if errors.Is(err, errTailnetIncompatible) {
					reason = "tailscale-incompatible"
				}
				if e := save(filepath.Join(filepath.Dir(s.terminal.config.Ready), "target.json"), terminalAdmission{Error: reason}); e != nil {
					return e
				}
			}
			return nil
		}
		if lease != nil {
			defer func() {
				cancel()
				_ = conn.Close()
				lease.finish()
			}()
		}
		if ctx.Err() != nil {
			return nil
		}
		openFn := s.terminal.Open
		if lease != nil {
			openFn = s.terminal.openForPeer(ctx, lease)
		}
		done, err := tcp.OpenManaged(ctx, rowCtx, conn, tcp.Sessions{Open: openFn})
		if err == nil {
			<-done
		}
		return nil
	})
	return tcp.Near{Receive: func(_ context.Context, frame []byte) error { _, err := bridge.Write(frame); return err }, End: func(context.Context, tcp.CloseReason) error { cancel(); return nil }}, nil
}

func (s *tailnetSessions) admit(ctx context.Context, raw net.Conn, cancel context.CancelFunc) (net.Conn, *peerSessionLease, error) {
	if err := raw.SetDeadline(time.Now().Add(tailnetAdmissionTimeout)); err != nil {
		return nil, nil, err
	}
	var conn *tls.Conn
	if s.token == nil {
		conn = tls.Server(raw, s.tls)
	} else {
		conn = tls.Client(raw, s.tls)
	}
	if err := conn.HandshakeContext(ctx); err != nil {
		return nil, nil, err
	}
	switch conn.ConnectionState().NegotiatedProtocol {
	case "dim-tailnet-pair/1":
		if err := s.pairOverTLS(conn); err != nil {
			return nil, nil, err
		}
	case "dim-tailnet/1":
		if s.pair != nil {
			return nil, nil, fmt.Errorf("%w: pairing protocol is unavailable", errTailnetIncompatible)
		}
	default:
		return nil, nil, errTailnetIncompatible
	}
	var lease *peerSessionLease
	if s.token == nil {
		var proof [secretSize]byte
		if _, err := io.ReadFull(conn, proof[:]); err != nil {
			return nil, nil, err
		}
		var code byte
		if s.peers != nil {
			var err error
			lease, code, err = s.peers.admitSecret(proof[:], cancel)
			if err != nil {
				if lease != nil {
					lease.finish()
				}
				return nil, nil, err
			}
		} else {
			st, err := readSettings(s.terminal.config.SettingsDir)
			if err != nil {
				return nil, nil, err
			}
			code = 1
			switch {
			case !st.methodEnabled(s.terminal.config.Link):
				code = 2
			case st.Identity.generation() != s.terminal.config.Generation:
				code = 3
			default:
				if _, matched := st.matchSecret(proof[:]); !matched {
					code = 4
				}
			}
		}
		if code == 1 && ctx.Err() != nil {
			if lease != nil {
				lease.finish()
			}
			return nil, nil, errCredential
		}
		if _, err := conn.Write([]byte{code}); err != nil {
			if lease != nil {
				lease.finish()
			}
			return nil, nil, err
		}
		if code != 1 {
			if lease != nil {
				lease.finish()
			}
			return nil, nil, errCredential
		}
	} else {
		if _, err := conn.Write(s.token.Secret); err != nil {
			return nil, nil, err
		}
		var ack [1]byte
		if _, err := io.ReadFull(conn, ack[:]); err != nil {
			return nil, nil, err
		}
		switch ack[0] {
		case 1:
		case 2:
			return nil, nil, errors.New("sharing-disabled")
		case 3:
			return nil, nil, errors.New("revoked")
		case 4:
			return nil, nil, errors.New("admission-denied")
		default:
			return nil, nil, errors.New("admission-malformed")
		}
	}
	if err := raw.SetDeadline(time.Time{}); err != nil {
		if lease != nil {
			lease.finish()
		}
		return nil, nil, err
	}
	return conn, lease, nil
}

func (s *tailnetSessions) pairOverTLS(conn *tls.Conn) error {
	out := json.NewEncoder(conn)
	in := json.NewDecoder(io.LimitReader(conn, 2048))
	if s.token == nil {
		offer, pending, err := offerPairing(s.terminal.config.SettingsDir, s.terminal.config.Generation, s.terminal.config.Link)
		if err != nil {
			return err
		}
		if err = out.Encode(offer); err != nil {
			return err
		}
		if pending == nil {
			return pairRefusal(offer.Error)
		}
		var proof pairProof
		if err = in.Decode(&proof); err != nil {
			return err
		}
		reply, err := pending.redeem(proof)
		if err != nil {
			return err
		}
		if err = out.Encode(reply); err != nil {
			return err
		}
		if reply.Error != "" {
			return pairRefusal(reply.Error)
		}
		return nil
	}
	var offer pairOffer
	if err := in.Decode(&offer); err != nil {
		return err
	}
	if offer.Error != "" {
		return pairRefusal(offer.Error)
	}
	if err := verifyInstanceKey(conn.ConnectionState().PeerCertificates[0].PublicKey, offer.Pin); err != nil {
		return err
	}
	proof, seal, err := s.pair.answer(offer)
	if err != nil {
		return err
	}
	if err = out.Encode(proof); err != nil {
		return err
	}
	var reply pairReply
	if err = in.Decode(&reply); err != nil {
		return err
	}
	cred, err := openPairReply(reply, seal, offer.Pin)
	if err != nil {
		return err
	}
	*s.token = cred
	return save(filepath.Join(filepath.Dir(s.terminal.config.Ready), "paired.json"), cred)
}
