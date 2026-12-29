package main

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"crypto/x509"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"sync/atomic"
	"time"

	"github.com/arcships/rutis-network/link/tcp"
)

type tlsFiles struct {
	CA   string `json:"ca,omitempty"`
	Cert string `json:"cert,omitempty"`
	Key  string `json:"key,omitempty"`
}

type linkConfig struct {
	tlsFiles
	Host              string               `json:"host,omitempty"`
	BindHost          string               `json:"bindHost,omitempty"`
	Port              int                  `json:"port"`
	Security          *tcp.SecurityPolicy  `json:"security,omitempty"`
	ServerName        string               `json:"servername,omitempty"`
	Admission         *tcp.AdmissionPolicy `json:"admission,omitempty"`
	CredentialService string               `json:"credentialService,omitempty"`
	ControlService    string               `json:"controlService"`
	Reconnect         *bool                `json:"reconnect,omitempty"`
}
type linkRow struct {
	ID      string            `json:"id"`
	Name    string            `json:"name"`
	Config  any               `json:"config"`
	Isolate map[string]string `json:"isolate"`
	Inject  []string          `json:"inject,omitempty"`
}

var draining atomic.Bool

type linkHost struct {
	readiness atomic.Pointer[listenerReadiness]
	endpoint  string
	dir       string
	bound     string
	stop      context.CancelFunc
	done      chan struct{}
	err       error
}

func (h *linkHost) close() {
	h.stop()
	<-h.done
	os.RemoveAll(h.dir)
}

type listenerReadiness struct {
	State  string `json:"state"`
	Reason string `json:"reason,omitempty"`
}

type rowStatus struct {
	Phase        string `json:"phase"`
	LocalAddress string `json:"localAddress"`
	LastError    string `json:"lastError"`
}

const defaultLANPort = 7443

type unreachableLAN string

func (e unreachableLAN) Error() string { return "LAN link: " + string(e) }

type admissionRefusal string

func (r admissionRefusal) Error() string {
	if r == "pairing-code-invalid" {
		return errPairingCode.Error()
	}
	if r.Unwrap() != nil {
		return errCredential.Error() + ": " + string(r)
	}
	return "sharing admission: " + string(r)
}

func (r admissionRefusal) Unwrap() error {
	switch r {
	case "pairing-code-invalid":
		return errPairingCode
	case "revoked", "admission-denied":
		return errCredential
	default:
		return nil
	}
}

func (h *linkHost) active(ctx context.Context) error {
	select {
	case <-h.done:
		return errors.Join(net.ErrClosed, h.err)
	default:
		return ctx.Err()
	}
}

func (h *linkHost) waitForTerminal(ctx context.Context, dir string) (targetInfo, error) {
	var decision terminalAdmission
	if err := h.waitFile(ctx, filepath.Join(dir, "target.json"), &decision); err != nil {
		return targetInfo{}, err
	}
	switch decision.Error {
	case "":
	case "pin-mismatch":
		return targetInfo{}, errPinMismatch
	case "tailscale-incompatible":
		return targetInfo{}, errTailnetIncompatible
	case "sharing-disabled", "revoked", "admission-denied", "pairing-code-invalid":
		return targetInfo{}, admissionRefusal(decision.Error)
	default:
		return targetInfo{}, fmt.Errorf("terminal connection: %s", decision.Error)
	}
	if err := h.active(ctx); err != nil {
		return targetInfo{}, err
	}
	if err := h.waitFile(ctx, filepath.Join(dir, "ready"), nil); err != nil {
		return targetInfo{}, err
	}
	return *decision.Target, h.active(ctx)
}

func (h *linkHost) waitFile(ctx context.Context, path string, value any) error {
	tick := time.NewTicker(20 * time.Millisecond)
	defer tick.Stop()
	for {
		ended := h.active(ctx)
		var err error
		if value == nil {
			_, err = os.Stat(path)
		} else {
			err = load(path, value)
		}
		if !errors.Is(err, os.ErrNotExist) {
			return err
		}
		if ended != nil {
			return ended
		}
		select {
		case <-ctx.Done():
		case <-h.done:
		case <-tick.C:
		}
	}
}

func mountLAN(ctx, startup context.Context, dir, name, provider string, link linkConfig, config any) (*linkHost, error) {
	link.ControlService = "lanControl"
	isolate := map[string]string{"rutis/sessions": "dim-terminal"}
	rows := []linkRow{{ID: "terminal", Name: provider, Config: config, Isolate: isolate}, {ID: "lan", Name: name, Config: link, Isolate: isolate}, {ID: "drain", Name: "go:dim-terminal-drain", Config: terminalDrainConfig{}}}
	if link.CredentialService != "" {
		isolate[link.CredentialService] = "dim-terminal"
		rows[1].Inject = []string{"rutis/sessions", link.CredentialService}
	}
	return mountLink(ctx, startup, dir, "link", rows, name == "go:link-tcp-listen", "")
}

func mountLink(ctx, startup context.Context, dir, mode string, rows []linkRow, listening bool, readinessService string) (*linkHost, error) {
	tmp, err := os.MkdirTemp(dir, ".link-")
	if err != nil {
		return nil, err
	}
	keep := false
	defer func() {
		if !keep {
			os.RemoveAll(tmp)
		}
	}()
	file := filepath.Join(tmp, "rutis.json")
	if err = save(file, manifest[linkRow]{"dim-sharing", map[string]goBinaries{"go": {[]string{sibling("dim-sharing")}}}, rows}); err != nil {
		return nil, err
	}
	run, stop := context.WithCancel(ctx)
	args := []string{mode, file}
	if readinessService != "" {
		args = append(args, readinessService)
	}
	cmd := exec.CommandContext(run, sibling("dim-terminal-transport"), args...)
	cmd.Dir = tmp
	if listening {
		cmd.Stderr = os.Stderr
	}
	output, err := cmd.StdoutPipe()
	if err != nil {
		stop()
		return nil, err
	}
	input, err := cmd.StdinPipe()
	if err != nil {
		stop()
		return nil, err
	}
	cmd.Cancel = func() error {
		if draining.Load() {
			_, _ = io.WriteString(input, "drain\n")
		}
		return input.Close()
	}
	cmd.WaitDelay = 3 * time.Second
	if err = cmd.Start(); err != nil {
		stop()
		return nil, err
	}
	h := &linkHost{dir: tmp, stop: stop, done: make(chan struct{})}
	ready := make(chan rowStatus, 1)
	go func() {
		var state rowStatus
		decoder := json.NewDecoder(output)
		decodeErr := decoder.Decode(&state)
		watch := readinessService != "" && state.Phase == "mounted"
		readReadiness := func() error {
			var snapshot listenerReadiness
			if err := decoder.Decode(&snapshot); err != nil {
				return err
			}
			h.readiness.Store(&snapshot)
			return nil
		}
		if watch {
			decodeErr = readReadiness()
		}
		if decodeErr != nil {
			state.Phase = "failed"
		}
		ready <- state
		for watch && decodeErr == nil {
			decodeErr = readReadiness()
		}
		h.err = errors.Join(decodeErr, cmd.Wait())
		close(h.done)
	}()
	deadline, cancel := context.WithTimeout(startup, 15*time.Second)
	defer cancel()
	select {
	case state := <-ready:
		if state.Phase == "listening" || state.Phase == "connected" || (mode != "link" && state.Phase == "mounted") {
			h.bound = state.LocalAddress
			keep = true
			return h, nil
		}
		stop()
		<-h.done

		if state.LastError == "certificate-rejected" || state.LastError == "admission-denied" || state.LastError == "revoked" {
			return nil, fmt.Errorf("%w: %s", errCredential, state.LastError)
		}
		if mode == "link" {
			switch state.LastError {
			case "ECONNREFUSED", "EHOSTUNREACH", "ENETUNREACH", "ETIMEDOUT":
				return nil, unreachableLAN(state.LastError)
			}
		}
		if state.LastError == "pin-mismatch" {
			return nil, errPinMismatch
		}
		if mode == "tailnet" {
			return nil, classifyTailnetLinkError(state.LastError, h.err)
		}
		name := "LAN link"
		if mode == "rcp" {
			name = "RCP link"
		}
		if state.LastError != "" {
			return nil, fmt.Errorf("%s: %s", name, state.LastError)
		}
		return nil, fmt.Errorf("%s failed to start: %w", name, errors.Join(h.err, net.ErrClosed))
	case <-deadline.Done():
		stop()
		<-h.done
		if mode == "tailnet" {
			return nil, tailnetLinkError{reason: "tailscale-unreachable", detail: "Tailscale link: " + deadline.Err().Error(), cause: deadline.Err()}
		}
		return nil, deadline.Err()
	}
}

func writeTLSFiles(dir string, ca, cert []byte, key ed25519.PrivateKey) (tlsFiles, error) {
	cfg := tlsFiles{
		CA: filepath.Join(dir, "ca.pem"), Cert: filepath.Join(dir, "cert.pem"),
		Key: filepath.Join(dir, "key.pem"),
	}
	private, err := privateKeyPEM(key)
	if err != nil {
		return tlsFiles{}, err
	}
	for path, data := range map[string][]byte{cfg.CA: certificatePEM(ca), cfg.Cert: certificatePEM(cert), cfg.Key: private} {
		if err := os.WriteFile(path, data, 0600); err != nil {
			return tlsFiles{}, err
		}
	}
	return cfg, nil
}

type lanListener struct {
	entry        *linkHost
	terminal     *linkHost
	dir          string
	terminalPort int
}

func (l *lanListener) close() {
	l.terminal.stop()
	l.entry.close()
	l.terminal.close()
	os.RemoveAll(l.dir)
}

func listenLAN(ctx context.Context, parent, address string, terminalPort int, terminal terminalSessionConfig, id identity) (*lanListener, error) {
	bound, err := net.ResolveTCPAddr("tcp", address)
	if err != nil {
		return nil, err
	}
	bind := "0.0.0.0"
	if bound.IP != nil {
		bind = bound.IP.String()
	}
	server, err := id.certificate()
	if err != nil {
		return nil, err
	}
	ca, err := id.lanIssuer()
	if err != nil {
		return nil, err
	}
	dir, err := os.MkdirTemp(parent, "listener-")
	if err != nil {
		return nil, err
	}
	keep := false
	defer func() {
		if !keep {
			os.RemoveAll(dir)
		}
	}()
	files, err := writeTLSFiles(dir, ca.cert.Raw, server.Certificate[0], server.PrivateKey.(ed25519.PrivateKey))
	if err != nil {
		return nil, err
	}
	terminal.TLS = &files
	entryTLS := &tcp.SecurityPolicy{Mode: "tls", ClientAuth: "none", Cert: files.Cert, Key: files.Key}
	dataPort := 0
	if terminalPort != 0 {
		dataPort = terminalPort
	} else if bound.Port == 65535 {
		dataPort = 65534
	} else if bound.Port != 0 {
		dataPort = bound.Port + 1
	}
	terminal.Generation = id.generation()
	dataRows := []linkRow{
		{
			ID:     "lan",
			Name:   "go:dim-lan-terminal",
			Config: lanTerminalConfig{BindHost: bind, Port: dataPort, ControlService: "lanControl", Terminal: terminal},
		},
		{ID: "drain", Name: "go:dim-terminal-drain", Config: terminalDrainConfig{}},
	}
	data, err := mountLink(ctx, ctx, dir, "link", dataRows, true, "")
	if err != nil {
		return nil, err
	}
	addr, err := net.ResolveTCPAddr("tcp", data.bound)
	if err != nil {
		data.close()
		return nil, err
	}
	reg := registrationConfig{
		SettingsDir: terminal.SettingsDir, Generation: terminal.Generation, Method: terminal.Link,
		Issuer: ca.cert.Raw, Port: addr.Port, ServerCert: server.Certificate[0],
	}
	cfg := linkConfig{BindHost: bind, Port: bound.Port, Security: entryTLS}
	entry, err := mountLAN(ctx, ctx, dir, "go:link-tcp-listen", "go:dim-lan-registration", cfg, reg)
	if err != nil {
		data.close()
		return nil, err
	}
	keep = true
	return &lanListener{entry, data, dir, addr.Port}, nil
}

func lanEndpoint(value string) (string, error) {
	if strings.ContainsAny(value, "/?#") {
		return "", errors.New("enter a LAN address")
	}
	if _, _, err := net.SplitHostPort(value); err == nil {
		return value, nil
	}
	return net.JoinHostPort(strings.Trim(value, "[]"), strconv.Itoa(defaultLANPort)), nil
}

func (reply enrollmentReply) serverCertificate(pin []byte) (*x509.Certificate, error) {
	if reply.Port <= 0 || reply.Port > 65535 {
		return nil, errors.New("invalid LAN service port")
	}
	server, err := x509.ParseCertificate(reply.ServerCert)
	if err != nil {
		return nil, err
	}
	if server.IsCA || verifyInstanceKey(server.PublicKey, pin) != nil {
		return nil, errPinMismatch
	}
	return server, nil
}

func openRegistration(ctx, startup context.Context, dir string, link linkConfig, request enrollmentRequest) (*linkHost, enrollmentReply, error) {
	if err := save(filepath.Join(dir, "request.json"), request); err != nil {
		return nil, enrollmentReply{}, err
	}
	entry, err := mountLAN(ctx, startup, dir, "go:link-tcp-dial", "go:dim-lan-registration", link, registrationConfig{ExchangeDir: dir})
	if err != nil {
		return nil, enrollmentReply{}, fmt.Errorf("LAN registration: %w", err)
	}
	var reply enrollmentReply
	if err := entry.waitFile(startup, filepath.Join(dir, "reply.json"), &reply); err != nil {
		entry.close()
		return nil, enrollmentReply{}, err
	}
	if reply.Error != "" {
		entry.close()
		return nil, enrollmentReply{}, admissionRefusal(reply.Error)
	}
	return entry, reply, nil
}

func connectLAN(ctx, startup context.Context, dir, address string, cfg terminalSessionConfig, pair *devicePairing) (*linkHost, targetInfo, error) {
	cert := pair.Certificate
	host, portText, err := net.SplitHostPort(address)
	if err != nil {
		return nil, targetInfo{}, err
	}
	port, err := strconv.Atoi(portText)
	if err != nil {
		return nil, targetInfo{}, err
	}
	attempt, err := os.MkdirTemp(dir, ".pair-")
	if err != nil {
		return nil, targetInfo{}, err
	}
	defer os.RemoveAll(attempt)
	retry := false
	if pair.Input != nil {
		security := tcp.SecurityPolicy{Mode: "tls", VerifyServer: "none"}
		if len(pair.Input.Expected) > 0 {
			security = tcp.SecurityPolicy{Mode: "tls", Pin: &tcp.ServerPin{Algorithm: "dim-ed25519-sha256-160", Hex: hex.EncodeToString(pair.Input.Expected)}}
		}
		bootstrap, err := mountLAN(ctx, startup, attempt, "go:link-tcp-dial", "go:dim-lan-registration",
			linkConfig{Host: host, Port: port, Reconnect: &retry, Security: &security}, registrationConfig{ExchangeDir: attempt, Pair: pair.Input})
		if err != nil {
			return nil, targetInfo{}, fmt.Errorf("pairing exchange: %w", err)
		}
		var result pairResult
		err = bootstrap.waitFile(startup, filepath.Join(attempt, "paired.json"), &result)
		bootstrap.close()
		if err != nil {
			return nil, targetInfo{}, err
		}
		if result.Error == "pin-mismatch" {
			return nil, targetInfo{}, errPinMismatch
		}
		if result.Error != "" {
			return nil, targetInfo{}, admissionRefusal(result.Error)
		}
		pair.Credential = result.Credential
		pair.Input = nil
	}
	cred := pair.Credential
	pin := tcp.ServerPin{Algorithm: "dim-ed25519-sha256-160", Hex: hex.EncodeToString(cred.Pin)}
	link := linkConfig{Host: host, Port: port, Reconnect: &retry, Security: &tcp.SecurityPolicy{Mode: "tls", Pin: &pin}}
	request := enrollmentRequest{Operation: "locate"}
	var seed []byte
	if cert == nil {
		seed, err = randomBytes(ed25519.SeedSize)
		if err != nil {
			return nil, targetInfo{}, err
		}
		request.CSR, err = x509.CreateCertificateRequest(rand.Reader, &x509.CertificateRequest{}, ed25519.NewKeyFromSeed(seed))
		if err != nil {
			return nil, targetInfo{}, err
		}
		queryDir, err := os.MkdirTemp(attempt, "capabilities-")
		if err != nil {
			return nil, targetInfo{}, err
		}
		query, capabilities, err := openRegistration(ctx, startup, queryDir, link, enrollmentRequest{Operation: "locate", QueryEnrollment: true})
		if err != nil {
			return nil, targetInfo{}, err
		}
		query.close()
		request.Operation = boundEnrollment
		if !capabilities.BoundEnrollment {
			if _, err := capabilities.serverCertificate(cred.Pin); err != nil {
				return nil, targetInfo{}, fmt.Errorf("LAN enrollment capability reply: %w", err)
			}
			request.Operation = "enroll"
		}
		request.Secret = cred.Secret
	}
	entry, reply, err := openRegistration(ctx, startup, attempt, link, request)
	if err != nil {
		return nil, targetInfo{}, err
	}
	defer entry.close()
	server, err := reply.serverCertificate(cred.Pin)
	if err != nil {
		return nil, targetInfo{}, err
	}
	if cert == nil {
		cert = &lanCertificate{Issuer: reply.Issuer, Leaf: reply.Certificate, Seed: seed}
	} else {
		current, err := x509.ParseCertificate(reply.Issuer)
		if err != nil {
			return nil, targetInfo{}, err
		}
		previous, err := x509.ParseCertificate(cert.Issuer)
		if err != nil {
			return nil, targetInfo{}, fmt.Errorf("%w: %v", errCredential, err)
		}
		if !bytes.Equal(previous.RawSubjectPublicKeyInfo, current.RawSubjectPublicKeyInfo) {
			return nil, targetInfo{}, admissionRefusal("revoked")
		}
	}
	if err = cert.validate(); err != nil {
		return nil, targetInfo{}, fmt.Errorf("%w: %v", errCredential, err)
	}
	files, err := writeTLSFiles(attempt, server.Raw, cert.Leaf, ed25519.NewKeyFromSeed(cert.Seed))
	if err != nil {
		return nil, targetInfo{}, err
	}
	dataConfig := linkConfig{tlsFiles: files, Host: host, Port: reply.Port, ServerName: lanServerName(cred.Pin), Reconnect: &retry, Admission: &tcp.AdmissionPolicy{Mode: "open"}}
	cfg.Ready = filepath.Join(attempt, "ready")
	data, err := mountLAN(ctx, startup, dir, "go:link-tcp-dial", "go:dim-terminal-sessions", dataConfig, cfg)
	var info targetInfo
	if err == nil {
		info, err = data.waitForTerminal(startup, attempt)
	}
	entry.stop()
	<-entry.done
	var final admissionDecision
	finalErr := load(filepath.Join(attempt, "handoff.json"), &final)
	if finalErr == nil && final.Outcome != "admitted" {
		err = admissionRefusal(final.Outcome)
	} else if err == nil && finalErr != nil {
		err = fmt.Errorf("LAN admission confirmation: %w", errors.Join(net.ErrClosed, entry.err))
	}
	if err == nil {
		err = data.active(startup)
	}
	if err != nil {
		if data != nil {
			data.close()
		}
		return nil, targetInfo{}, fmt.Errorf("terminal connection: %w", err)
	}
	data.endpoint = cfg.Endpoint
	pair.Certificate = cert
	return data, info, nil
}
