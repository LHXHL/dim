package main

import (
	"context"
	"errors"
	"net"
	"net/netip"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync/atomic"
	"time"

	linktailscale "github.com/arcships/rutis-network/link/tailscale"
	"github.com/arcships/rutis/go/rutis"
	"github.com/gofrs/flock"
	"tailscale.com/client/local"
	"tailscale.com/ipn/ipnstate"
	"tailscale.com/tailcfg"
	"tailscale.com/tsnet"
	"tailscale.com/util/dnsname"
)

type tailnetSettings struct {
	Allow string `json:"allow,omitempty"`
	Node  string `json:"node,omitempty"`
}
type embeddedNode struct {
	Hostname string `json:"hostname"`
	StateDir string `json:"stateDir"`
}

type tailnetLink struct {
	ConnectionPolicy string        `json:"connectionPolicy,omitempty"`
	ReadinessService string        `json:"readinessService,omitempty"`
	Dial             string        `json:"dial,omitempty"`
	Listen           string        `json:"listen,omitempty"`
	AllowPeer        string        `json:"allowPeer,omitempty"`
	AllowTag         string        `json:"allowTag,omitempty"`
	Node             *embeddedNode `json:"tsnet,omitempty"`
}

func (cfg tailnetSettings) validate() error {
	if cfg.Node != "" && (dnsname.ValidLabel(cfg.Node) != nil || len(cfg.Node) > 48) {
		return errors.New("invalid embedded node hostname")
	}
	if cfg.Allow == "" {
		return nil
	}
	if strings.HasPrefix(cfg.Allow, "tag:") {
		return tailcfg.CheckTag(cfg.Allow)
	}
	if net.ParseIP(cfg.Allow) == nil && dnsname.ValidHostname(cfg.Allow) != nil {
		return errors.New("enter an allowed tailnet node or tag")
	}
	return nil
}

var systemTailnetAPI local.Client

var (
	errTailscaledUnavailable = errors.New("tailscaled-unavailable")
	errNodeKeyExpired        = errors.New("node-key-expired")
	errTailnetNotReady       = errors.New("tailnet-not-ready")
	errTsnetAuthRequired     = errors.New("tsnet-auth-required")
	errTailnetAllow          = errors.New("choose an allowed tailnet node or tag")
	errTailnetAddress        = errors.New("enter a Tailscale node")
	errTailnetIPv6           = errors.New("for an IPv6 Tailscale node, enter its MagicDNS name")
	errTailnetIncompatible   = errors.New("incompatible tailnet terminal")
)

type tailnetLinkError struct {
	reason string
	detail string
	cause  error
}

func (e tailnetLinkError) Error() string { return e.detail }
func (e tailnetLinkError) Unwrap() error { return e.cause }

func classifyTailnetLinkError(lastError string, cause error) error {
	switch lastError {
	case "tailscaled-unavailable":
		return errTailscaledUnavailable
	case "node-key-expired":
		return errNodeKeyExpired
	case "tailnet-not-ready":
		return errTailnetNotReady
	case "tsnet-auth-required":
		return errTsnetAuthRequired
	}
	if lastError != "" {
		lower := strings.ToLower(lastError)
		reason := "tailscale-unreachable"
		if strings.Contains(lower, "no such host") || strings.Contains(lower, "lookup ") || strings.Contains(lower, "no tailnet addresses") {
			reason = "tailscale-host-not-found"
		}
		return tailnetLinkError{reason: reason, detail: "Tailscale link: " + lastError, cause: cause}
	}
	joined := errors.Join(cause, net.ErrClosed)
	return tailnetLinkError{reason: "tailscale-unreachable", detail: "Tailscale link failed to start: " + joined.Error(), cause: joined}
}

func tunnelErrorReason(err error) string {
	var refusal admissionRefusal
	var linkErr tailnetLinkError
	switch {
	case errors.Is(err, errTailscaledUnavailable):
		return "tailscaled-unavailable"
	case errors.Is(err, errNodeKeyExpired):
		return "node-key-expired"
	case errors.Is(err, errTailnetNotReady):
		return "tailnet-not-ready"
	case errors.Is(err, errTsnetAuthRequired):
		return "tsnet-auth-required"
	case errors.Is(err, errTailnetIPv6):
		return "tailscale-ipv6-unsupported"
	case errors.Is(err, errTailnetAddress):
		return "tailscale-invalid-address"
	case errors.Is(err, errTailnetAllow):
		return "needs-config"
	case errors.Is(err, errPinMismatch):
		return "pin-mismatch"
	case errors.Is(err, errTailnetIncompatible):
		return "tailscale-incompatible"
	case errors.As(err, &refusal):
		return string(refusal)
	case errors.As(err, &linkErr):
		return linkErr.reason
	default:
		return ""
	}
}

func systemTailnet(ctx context.Context) (*ipnstate.Status, error) {
	check, cancel := context.WithTimeout(ctx, time.Second)
	defer cancel()
	st, err := systemTailnetAPI.StatusWithoutPeers(check)
	if err != nil {
		return nil, errTailscaledUnavailable
	}
	return st, tailnetReady(st)
}

func tailnetReady(st *ipnstate.Status) error {
	if st.Self != nil && (st.Self.Expired || st.Self.KeyExpiry != nil && !st.Self.KeyExpiry.IsZero() && !time.Now().Before(*st.Self.KeyExpiry)) {
		return errNodeKeyExpired
	}
	if st.BackendState != "Running" || st.Self == nil || len(st.TailscaleIPs) == 0 {
		return errTailnetNotReady
	}
	return nil
}

func (cfg tailnetSettings) listener(ctx context.Context, dir string) (tailnetLink, string, error) {
	link := tailnetLink{Listen: ":" + tailnetPort, ConnectionPolicy: "independent", ReadinessService: "tailnetReadiness"}
	name := cfg.Node
	if cfg.Node != "" {
		link.Node = &embeddedNode{cfg.Node, filepath.Join(dir, "tsnet", "listen")}
	} else {
		st, err := systemTailnet(ctx)
		if err != nil {
			return link, "", err
		}
		ip := st.TailscaleIPs[0].String()
		link.Listen = net.JoinHostPort(ip, tailnetPort)
		name = strings.TrimSuffix(st.Self.DNSName, ".")
		if name == "" {
			name = ip
		}
	}
	if cfg.Allow == "" {
		return link, "", errTailnetAllow
	}
	if strings.HasPrefix(cfg.Allow, "tag:") {
		link.AllowTag = cfg.Allow
	} else {
		link.AllowPeer = cfg.Allow
	}
	return link, name, nil
}

func mountTailnet(ctx, startup context.Context, dir string, link tailnetLink, cfg tailnetSessionConfig) (*linkHost, error) {
	isolate := map[string]string{"rutis/sessions": "dim-tailnet"}
	rows := []linkRow{{ID: "terminal", Name: "go:dim-tailnet-sessions", Config: cfg, Isolate: isolate},
		{ID: "tailscale", Name: "go:link-tailscale", Config: link, Isolate: isolate},
		{ID: "drain", Name: "go:dim-terminal-drain", Config: terminalDrainConfig{}}}
	return mountLink(ctx, startup, dir, "tailnet", rows, link.Listen != "", link.ReadinessService)
}

func leaseTailnetNode(ctx context.Context, dir, name string) (*embeddedNode, *flock.Flock, error) {
	root := filepath.Join(dir, "tsnet")
	if err := os.MkdirAll(root, 0700); err != nil {
		return nil, nil, err
	}
	for i := 1; ctx.Err() == nil; i++ {
		slot := "dial-" + strconv.Itoa(i)
		lock := flock.New(filepath.Join(root, slot+".lock"))
		ok, err := lock.TryLock()
		if err != nil {
			return nil, nil, err
		}
		if ok {
			return &embeddedNode{name + "-" + slot, filepath.Join(root, slot)}, lock, nil
		}
	}
	return nil, nil, ctx.Err()
}

func tailnetEndpoint(value string) (string, error) {
	if strings.ContainsAny(value, "/?#") {
		return "", errTailnetAddress
	}
	if ip, err := netip.ParseAddr(endpointHost(value)); err == nil && ip.Unmap().Is6() {
		return "", errTailnetIPv6
	}
	return value, nil
}

func connectTailnet(ctx, startup context.Context, dir, address string, cfg terminalSessionConfig, pair *devicePairing) (*linkHost, targetInfo, error) {
	host, port, err := net.SplitHostPort(address)
	if err != nil {
		host, port = strings.Trim(address, "[]"), tailnetPort
	}
	link := tailnetLink{Dial: net.JoinHostPort(host, port)}
	var lease *flock.Flock
	if cfg.clientOptions.Tailnet.Node != "" {
		link.Node, lease, err = leaseTailnetNode(startup, cfg.ClientDir, cfg.clientOptions.Tailnet.Node)
		if err != nil {
			return nil, targetInfo{}, err
		}
		if os.Getenv("TS_AUTHKEY") == "" && os.Getenv("TS_AUTH_KEY") == "" {
			if _, statErr := os.Stat(filepath.Join(link.Node.StateDir, "tailscaled.state")); statErr != nil {
				lease.Unlock()
				return nil, targetInfo{}, errTsnetAuthRequired
			}
		}
	} else if _, err := systemTailnet(startup); err != nil {
		return nil, targetInfo{}, err
	}
	attempt, err := os.MkdirTemp(dir, ".tailnet-")
	if err != nil {
		if lease != nil {
			lease.Unlock()
		}
		return nil, targetInfo{}, err
	}
	cfg.Ready = filepath.Join(attempt, "ready")
	session := tailnetSessionConfig{Terminal: cfg, Pair: pair.Input}
	if pair.Input == nil {
		session.Token = &pair.Credential
	}
	h, err := mountTailnet(ctx, startup, attempt, link, session)
	if err != nil {
		os.RemoveAll(attempt)
		if lease != nil {
			lease.Unlock()
		}
		return nil, targetInfo{}, err
	}
	h.dir = attempt
	if lease != nil {
		orig := h.stop
		h.stop = func() { orig(); <-h.done; lease.Unlock() }
	}
	info, err := h.waitForTerminal(startup, attempt)
	if err != nil {
		h.close()
		if ctx.Err() == nil && (errors.Is(err, net.ErrClosed) || errors.Is(err, context.DeadlineExceeded)) {
			return nil, targetInfo{}, tailnetLinkError{reason: "tailscale-unreachable", detail: err.Error(), cause: err}
		}
		return nil, targetInfo{}, err
	}
	if pair.Input != nil {
		if err := load(filepath.Join(attempt, "paired.json"), &pair.Credential); err != nil {
			h.close()
			return nil, targetInfo{}, err
		}
		pair.Input = nil
	}
	h.endpoint = cfg.Endpoint
	return h, info, nil
}

func clientTailnetStatus(ctx context.Context, dir, node string) *ipnstate.Status {
	st, _ := clientTailnetState(ctx, dir, node)
	return st
}

func clientTailnetState(ctx context.Context, dir, node string) (*ipnstate.Status, string) {
	check, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	return tailnetStatusWithReason(check, dir, node)
}

func tailnetStatus(ctx context.Context, dir, node string) *ipnstate.Status {
	st, _ := tailnetStatusWithReason(ctx, dir, node)
	return st
}

func tailnetStatusWithReason(ctx context.Context, dir, node string) (*ipnstate.Status, string) {
	var st *ipnstate.Status
	var err error
	if node == "" {
		st, err = systemTailnetAPI.Status(ctx)
		if err != nil {
			return nil, "tailscaled-unavailable"
		}
	} else {
		candidate, lock, leaseErr := leaseTailnetNode(ctx, dir, node)
		if leaseErr != nil {
			return nil, "tailnet-not-ready"
		}
		defer lock.Unlock()
		if os.Getenv("TS_AUTHKEY") == "" && os.Getenv("TS_AUTH_KEY") == "" {
			if _, err := os.Stat(filepath.Join(candidate.StateDir, "tailscaled.state")); err != nil {
				return nil, "tsnet-auth-required"
			}
		}
		server := &tsnet.Server{Dir: candidate.StateDir, Hostname: candidate.Hostname}
		defer server.Close()
		st, err = server.Up(ctx)
		if err != nil {
			return nil, "tailnet-not-ready"
		}
	}
	if readyErr := tailnetReady(st); readyErr != nil {
		return nil, readyErr.Error()
	}
	return st, ""
}

func discoverTailnet(ctx context.Context, dir string, s settings, discover bool) (string, []device, error) {
	st, reason := clientTailnetState(ctx, dir, s.Tailnet.Node)
	if reason != "" || !discover {
		return reason, nil, nil
	}
	return "", tailnetCandidates(st), nil
}

func tailnetCandidates(st *ipnstate.Status) []device {
	var result []device
	for _, peer := range st.Peer {
		if peer == nil || !peer.InNetworkMap || !peer.Online || peer.Expired || peer.Tags == nil || !slices.Contains(peer.Tags.AsSlice(), "tag:dim-share") {
			continue
		}
		host := strings.TrimSuffix(peer.DNSName, ".")
		if host == "" && len(peer.TailscaleIPs) > 0 {
			host = peer.TailscaleIPs[0].String()
		}
		if host != "" && validName(peer.HostName) {
			result = append(result, device{Name: peer.HostName, Routes: []route{{"tailscale", host}}})
		}
	}
	slices.SortFunc(result, func(a, b device) int { return strings.Compare(a.Routes[0].Endpoint, b.Routes[0].Endpoint) })
	return result
}

func init() {
	sharingMethods["tailscale"] = sharingMethod{
		listen: func(h listenerHost) methodListener { return &tailnetSharingListener{host: h} },
		host:   endpointHost, endpoint: tailnetEndpoint, dial: connectTailnet,
		discover: discoverTailnet,
		plugins:  []*rutis.Definition{linktailscale.Plugin, tailnetSessionRow},
	}
}

type tailnetSharingListener struct {
	host       listenerHost
	config     tailnetSettings
	generation string
	stop       func()
	status     atomic.Pointer[linkTypeStatus]
}

func (l *tailnetSharingListener) close() {
	if l.stop != nil {
		l.stop()
		l.stop = nil
	}
}

func (l *tailnetSharingListener) refresh(s settings) linkTypeStatus {
	generation := s.Identity.generation()
	if l.stop == nil || generation != l.generation || l.config != s.Tailnet {
		l.close()
		ctx, cancel := context.WithCancel(l.host.ctx)
		done := make(chan struct{})
		l.stop = func() { cancel(); <-done }
		l.generation, l.config = generation, s.Tailnet
		starting := linkTypeStatus{ID: l.host.id, State: "starting", Routes: []routeStatus{}}.withConfig(s.Tailnet)
		l.status.Store(&starting)
		go func() {
			defer close(done)
			l.serve(ctx, s)
		}()
	}
	return *l.status.Load()
}

func (l *tailnetSharingListener) publish(st linkTypeStatus) {
	l.status.Store(&st)
	l.host.changed()
}

func (l *tailnetSharingListener) serve(ctx context.Context, st settings) {
	var listener *linkHost
	defer func() {
		if listener != nil {
			listener.close()
		}
	}()
	var boundAddress string
	for ctx.Err() == nil {
		link, name, err := st.Tailnet.listener(ctx, l.host.dir)
		status := linkTypeStatus{ID: l.host.id, State: "unavailable", Routes: []routeStatus{}}.withConfig(st.Tailnet)
		if listener != nil && err == nil && link.Listen != boundAddress {
			listener.close()
			listener = nil
		}
		if err == nil && listener == nil {
			var cwd string
			cwd, err = os.Getwd()
			if err == nil {
				listener, err = mountTailnet(ctx, ctx, l.host.runtimeDir, link, tailnetSessionConfig{Terminal: terminalSessionConfig{Link: l.host.id, Endpoint: l.host.endpoint, SettingsDir: l.host.dir, WorkingDirectory: cwd, Generation: st.Identity.generation()}})
			}
		}
		var exited <-chan struct{}
		if err != nil {
			status.Error = err.Error()
			if errors.Is(err, errTailnetAllow) {
				status.State = "needs-config"
			}
		} else {
			boundAddress = link.Listen
			snapshot := listener.readiness.Load()
			status.State = snapshot.State
			status.Error = snapshot.Reason
			if snapshot.State == "ready" {
				status.Routes = []routeStatus{{Address: name}}
			}
		}
		if listener != nil {
			exited = listener.done
		}
		l.publish(status)
		select {
		case <-ctx.Done():
			return
		case <-exited:
			listener.close()
			listener = nil
			status.State = "unavailable"
			status.Routes = []routeStatus{}
			status.Error = "tailnet listener stopped"
			l.publish(status)
		case <-time.After(10 * time.Second):
		}
	}
}
