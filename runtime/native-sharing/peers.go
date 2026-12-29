package main

import (
	"context"
	"crypto/hmac"
	"crypto/rand"
	"crypto/subtle"
	"crypto/x509"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/arcships/rutis-network/link/tcp"
	"github.com/fsnotify/fsnotify"
	"github.com/gofrs/flock"
)

const (
	legacyPeerID                = "legacy"
	legacyPeerName              = "Pre-upgrade pairings (shared credential)"
	defaultPairedPeerName       = "Paired computer"
	peerIDByteLength            = 10
	peerControlTokenBytes       = 32
	peerControlMaxRequestBytes  = 4096
	peerRevokeDisconnectTimeout = 5 * time.Second
	peerCountsQueryTimeout      = time.Second
	peerControlCloseGrace       = 200 * time.Millisecond
	peerRegistryCloseWait       = 2 * time.Second
)

var (
	errPeerNotFound             = errors.New("paired computer not found")
	errPeerDisconnectIncomplete = errors.New("paired computer disconnect incomplete")
)

type peerRevokeDisconnectError struct {
	ID                 string
	Name               string
	PendingConnections int
	Cause              error
}

func (e *peerRevokeDisconnectError) Error() string {
	if e.PendingConnections > 0 {
		return fmt.Sprintf("credential revoked for %s (%s), but %d active connection(s) did not finish disconnecting: %v", e.Name, e.ID, e.PendingConnections, e.Cause)
	}
	return fmt.Sprintf("credential revoked for %s (%s), but active session disconnect failed: %v", e.Name, e.ID, e.Cause)
}

func (e *peerRevokeDisconnectError) Unwrap() error {
	return errors.Join(errPeerDisconnectIncomplete, e.Cause)
}

type pairedPeer struct {
	ID        string    `json:"id"`
	Name      string    `json:"name"`
	Transport string    `json:"transport"`
	Secret    []byte    `json:"secret"`
	PairedAt  time.Time `json:"pairedAt"`
}

type revokingPeer struct {
	ID        string     `json:"id"`
	Name      string     `json:"name"`
	Transport string     `json:"transport"`
	Legacy    bool       `json:"legacy,omitempty"`
	PairedAt  *time.Time `json:"pairedAt,omitempty"`
}

type pairedPeerView struct {
	ID                string     `json:"id"`
	Name              string     `json:"name"`
	Transport         string     `json:"transport"`
	Legacy            bool       `json:"legacy,omitempty"`
	Revoking          bool       `json:"revoking,omitempty"`
	PairedAt          *time.Time `json:"pairedAt,omitempty"`
	LastConnectedAt   *time.Time `json:"lastConnectedAt,omitempty"`
	Connected         bool       `json:"connected"`
	ActiveConnections int        `json:"activeConnections"`
}

type revokePeerResult struct {
	Revoked bool             `json:"revoked"`
	ID      string           `json:"id"`
	Name    string           `json:"name"`
	Legacy  bool             `json:"legacy,omitempty"`
	Peers   []pairedPeerView `json:"peers"`
}

type peerActivity struct {
	LastConnectedAt time.Time `json:"lastConnectedAt"`
	LastTransport   string    `json:"lastTransport,omitempty"`
}

type peerActivityStore struct {
	Version int                     `json:"version"`
	Peers   map[string]peerActivity `json:"peers"`
}

type activeRegistryFile struct {
	Link           string `json:"link"`
	ControlAddress string `json:"controlAddress"`
	ControlToken   string `json:"controlToken"`
}

type peerControlRequest struct {
	Token     string `json:"token"`
	Action    string `json:"action"`
	PeerID    string `json:"peerId,omitempty"`
	TimeoutMs int64  `json:"timeoutMs,omitempty"`
}

type peerControlReply struct {
	OK        bool           `json:"ok"`
	Peers     map[string]int `json:"peers,omitempty"`
	Remaining int            `json:"remaining,omitempty"`
	Error     string         `json:"error,omitempty"`
}

type liveRegistry struct {
	lockPath string
	filePath string
	meta     activeRegistryFile
}

func ensurePrivateDir(path string) error {
	if err := os.MkdirAll(filepath.Dir(path), 0700); err != nil {
		return err
	}
	if err := mkdirPrivate(path); errors.Is(err, os.ErrExist) {
		return secureDirectory(path)
	} else if err != nil {
		return err
	}
	return nil
}

func newPeerID() (string, error) {
	raw, err := randomBytes(peerIDByteLength)
	if err != nil {
		return "", err
	}
	return strings.ToLower(encoding.EncodeToString(raw)), nil
}

func sanitizeOptionalDeviceName(raw string) string {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" || !utf8.ValidString(trimmed) || strings.IndexFunc(trimmed, unicode.IsControl) >= 0 {
		return ""
	}
	if len(trimmed) <= 63 {
		return trimmed
	}
	var b strings.Builder
	for _, r := range trimmed {
		if b.Len()+utf8.RuneLen(r) > 63 {
			break
		}
		b.WriteRune(r)
	}
	return strings.TrimSpace(b.String())
}

func sanitizePairedPeerName(raw string) string {
	name := sanitizeOptionalDeviceName(raw)
	if !validName(name) {
		return defaultPairedPeerName
	}
	return name
}

func peerIDFromCertificate(cert *x509.Certificate) string {
	if cert == nil {
		return ""
	}
	cn := strings.TrimSpace(cert.Subject.CommonName)
	if cn == "" || cn == legacyPeerID {
		return legacyPeerID
	}
	return cn
}

func (s settings) legacyPairingActive() bool {
	return len(s.Identity.Seed) == 32 && len(s.Identity.Secret) == secretSize && (!s.PeerCredentials || s.LegacyEnabled)
}

func (s settings) peerAllowed(id string) bool {
	if id == "" {
		return false
	}
	if id == legacyPeerID {
		return s.legacyPairingActive()
	}
	return slices.ContainsFunc(s.Peers, func(p pairedPeer) bool {
		return p.ID == id && len(p.Secret) == secretSize
	})
}

func (s settings) matchSecret(secret []byte) (string, bool) {
	if len(secret) != secretSize {
		return "", false
	}
	matchedID := ""
	matched := false
	for _, peer := range s.Peers {
		if len(peer.Secret) == secretSize && subtle.ConstantTimeCompare(peer.Secret, secret) == 1 {
			matchedID = peer.ID
			matched = true
		}
	}
	if s.legacyPairingActive() && subtle.ConstantTimeCompare(s.Identity.Secret, secret) == 1 {
		if !matched {
			matchedID = legacyPeerID
			matched = true
		}
	}
	return matchedID, matched
}

func (s settings) matchEnrollment(request enrollmentRequest, binding *tcp.ChannelBinding) (string, string) {
	switch request.Operation {
	case boundEnrollment:
		if binding == nil || binding.Type != "tls-exporter" || len(binding.Data) != 32 {
			return "", "channel-binding-unavailable"
		}
		if len(request.Secret) != 0 || len(request.Proof) == 0 {
			return "", "admission-denied"
		}
		matchedID := ""
		matched := false
		for _, peer := range s.Peers {
			if len(peer.Secret) != secretSize {
				continue
			}
			proof := enrollmentProof(peer.Secret, request.CSR, binding)
			if proof != nil && hmac.Equal(proof, request.Proof) {
				matchedID = peer.ID
				matched = true
			}
		}
		if s.legacyPairingActive() {
			proof := enrollmentProof(s.Identity.Secret, request.CSR, binding)
			if proof != nil && hmac.Equal(proof, request.Proof) && !matched {
				matchedID = legacyPeerID
				matched = true
			}
		}
		if !matched {
			return "", "admission-denied"
		}
		return matchedID, ""
	case "enroll":
		if len(request.Proof) != 0 {
			return "", "admission-denied"
		}
		matchedID, ok := s.matchSecret(request.Secret)
		if !ok {
			return "", "admission-denied"
		}
		return matchedID, ""
	default:
		return "", "admission-denied"
	}
}

func (s settings) enroll(request enrollmentRequest, issuer []byte, binding *tcp.ChannelBinding) (enrollmentReply, string, error) {
	peerID, refusal := s.matchEnrollment(request, binding)
	if refusal != "" {
		return enrollmentReply{Error: refusal}, "", nil
	}
	reply, err := s.Identity.issueForCSR(request.CSR, issuer, peerID)
	if err != nil || reply.Error != "" {
		return reply, "", err
	}
	return reply, peerID, nil
}

func activityFilePath(dir string) string {
	return filepath.Join(dir, "peer-activity.json")
}

func readPeerActivity(dir string) (peerActivityStore, error) {
	lock := flock.New(filepath.Join(dir, "activity.lock"))
	if err := lock.Lock(); err != nil {
		return peerActivityStore{}, err
	}
	defer lock.Unlock()
	return loadPeerActivity(dir)
}

func loadPeerActivity(dir string) (peerActivityStore, error) {
	var store peerActivityStore
	err := load(activityFilePath(dir), &store)
	if errors.Is(err, os.ErrNotExist) {
		return peerActivityStore{Version: 1, Peers: map[string]peerActivity{}}, nil
	}
	if err != nil {
		return peerActivityStore{}, err
	}
	if store.Peers == nil {
		store.Peers = map[string]peerActivity{}
	}
	return store, nil
}

func editPeerActivity(dir string, edit func(*peerActivityStore)) error {
	lock := flock.New(filepath.Join(dir, "activity.lock"))
	if err := lock.Lock(); err != nil {
		return err
	}
	defer lock.Unlock()
	store, err := loadPeerActivity(dir)
	if err != nil {
		store = peerActivityStore{Version: 1, Peers: map[string]peerActivity{}}
	}
	edit(&store)
	store.Version = 1
	return writeJSON(activityFilePath(dir), store, replaceDurably)
}

func recordPeerConnected(dir, peerID, link string, at time.Time) error {
	if peerID == "" {
		return nil
	}
	return editPeerActivity(dir, func(store *peerActivityStore) {
		store.Peers[peerID] = peerActivity{
			LastConnectedAt: at.UTC(),
			LastTransport:   link,
		}
	})
}

func deletePeerActivity(dir, peerID string) error {
	return editPeerActivity(dir, func(store *peerActivityStore) {
		delete(store.Peers, peerID)
	})
}

func clearPeerActivity(dir string) error {
	return editPeerActivity(dir, func(store *peerActivityStore) {
		store.Peers = map[string]peerActivity{}
	})
}

func activeConnectionsDir(dir string) string {
	return filepath.Join(dir, "active-connections")
}

func isRegistryLockFree(lockPath string) (bool, error) {
	deadline := time.Now().Add(peerControlCloseGrace)
	for {
		if _, err := os.Stat(lockPath); errors.Is(err, os.ErrNotExist) {
			return true, nil
		} else if err != nil {
			if isSharingViolation(err) && time.Now().Before(deadline) {
				time.Sleep(5 * time.Millisecond)
				continue
			}
			return false, err
		}
		lock := flock.New(lockPath)
		free, err := lock.TryLock()
		if err != nil {
			if errors.Is(err, os.ErrNotExist) {
				return true, nil
			}
			if isSharingViolation(err) && time.Now().Before(deadline) {
				time.Sleep(5 * time.Millisecond)
				continue
			}
			return false, err
		}
		if free {
			_ = lock.Unlock()
			return true, nil
		}
		return false, nil
	}
}

func waitRegistryLockFree(lockPath string, grace time.Duration) bool {
	deadline := time.Now().Add(grace)
	for {
		free, err := isRegistryLockFree(lockPath)
		if err == nil && free {
			return true
		}
		if time.Now().After(deadline) {
			return false
		}
		time.Sleep(5 * time.Millisecond)
	}
}

func inspectLiveRegistriesLocked(dir string) ([]liveRegistry, error) {
	var live []liveRegistry
	_, err := withSettingsLock(dir, func(settings) error {
		var err error
		live, err = inspectLiveRegistries(dir)
		return err
	})
	return live, err
}

func inspectLiveRegistries(dir string) ([]liveRegistry, error) {
	activeDir := activeConnectionsDir(dir)
	entries, err := os.ReadDir(activeDir)
	if errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	stems := map[string]struct{}{}
	for _, entry := range entries {
		if entry.IsDir() {
			continue
		}
		name := entry.Name()
		switch {
		case strings.HasSuffix(name, ".lock"):
			stems[strings.TrimSuffix(name, ".lock")] = struct{}{}
		case strings.HasSuffix(name, ".json"):
			stems[strings.TrimSuffix(name, ".json")] = struct{}{}
		}
	}
	var live []liveRegistry
	for stem := range stems {
		lockPath := filepath.Join(activeDir, stem+".lock")
		filePath := filepath.Join(activeDir, stem+".json")
		free, err := isRegistryLockFree(lockPath)
		if err != nil {
			return nil, fmt.Errorf("inspect active listener %s: %w", stem, err)
		}
		if free {
			_ = os.Remove(filePath)
			_ = os.Remove(lockPath)
			continue
		}
		var meta activeRegistryFile
		if err := load(filePath, &meta); err != nil {
			if freeAgain, checkErr := isRegistryLockFree(lockPath); checkErr == nil && freeAgain {
				_ = os.Remove(filePath)
				_ = os.Remove(lockPath)
				continue
			}
			return nil, fmt.Errorf("read active listener %s: %w", stem, err)
		}
		if meta.ControlAddress == "" || meta.ControlToken == "" {
			if freeAgain, checkErr := isRegistryLockFree(lockPath); checkErr == nil && freeAgain {
				_ = os.Remove(filePath)
				_ = os.Remove(lockPath)
				continue
			}
			return nil, fmt.Errorf("active listener %s has incomplete control metadata", stem)
		}
		live = append(live, liveRegistry{
			lockPath: lockPath,
			filePath: filePath,
			meta:     meta,
		})
	}
	return live, nil
}

func queryRegistryControl(ctx context.Context, reg liveRegistry, req peerControlRequest) (peerControlReply, bool, error) {
	req.Token = reg.meta.ControlToken
	var dialer net.Dialer
	conn, err := dialer.DialContext(ctx, "tcp", reg.meta.ControlAddress)
	if err != nil {
		if waitRegistryLockFree(reg.lockPath, peerControlCloseGrace) {
			return peerControlReply{OK: true}, true, nil
		}
		return peerControlReply{}, false, err
	}
	defer conn.Close()
	if deadline, ok := ctx.Deadline(); ok {
		_ = conn.SetDeadline(deadline)
	}
	if err := json.NewEncoder(conn).Encode(req); err != nil {
		if waitRegistryLockFree(reg.lockPath, peerControlCloseGrace) {
			return peerControlReply{OK: true}, true, nil
		}
		return peerControlReply{}, false, err
	}
	var reply peerControlReply
	if err := json.NewDecoder(io.LimitReader(conn, peerControlMaxRequestBytes)).Decode(&reply); err != nil {
		if waitRegistryLockFree(reg.lockPath, peerControlCloseGrace) {
			return peerControlReply{OK: true}, true, nil
		}
		return peerControlReply{}, false, err
	}
	return reply, false, nil
}

func activeConnections(dir string) map[string]int {
	counts := map[string]int{}
	registries, err := inspectLiveRegistriesLocked(dir)
	if err != nil {
		return counts
	}
	ctx, cancel := context.WithTimeout(context.Background(), peerCountsQueryTimeout)
	defer cancel()
	for _, reg := range registries {
		reply, closed, err := queryRegistryControl(ctx, reg, peerControlRequest{Action: "counts"})
		if err != nil || closed || !reply.OK {
			continue
		}
		for id, count := range reply.Peers {
			if count > 0 {
				counts[id] += count
			}
		}
	}
	return counts
}

func disconnectFromRegistries(registries []liveRegistry, peerID string, timeout time.Duration) (int, error) {
	if len(registries) == 0 {
		return 0, nil
	}
	const peerControlReplyGrace = 500 * time.Millisecond
	ctx, cancel := context.WithTimeout(context.Background(), timeout+peerControlReplyGrace)
	defer cancel()

	var (
		mu      sync.Mutex
		pending int
		errs    []error
		wg      sync.WaitGroup
	)
	timeoutMs := max(timeout.Milliseconds(), 1)
	for _, reg := range registries {
		wg.Add(1)
		go func(reg liveRegistry) {
			defer wg.Done()
			reply, closed, err := queryRegistryControl(ctx, reg, peerControlRequest{
				Action:    "revoke",
				PeerID:    peerID,
				TimeoutMs: timeoutMs,
			})
			if closed {
				return
			}
			mu.Lock()
			defer mu.Unlock()
			if err != nil {
				errs = append(errs, fmt.Errorf("%s listener: %w", reg.meta.Link, err))
				return
			}
			if !reply.OK || reply.Remaining > 0 {
				pending += reply.Remaining
				detail := reply.Error
				if detail == "" {
					detail = "active session did not close before timeout"
				}
				errs = append(errs, fmt.Errorf("%s listener: %s", reg.meta.Link, detail))
			}
		}(reg)
	}
	wg.Wait()
	return pending, errors.Join(errs...)
}

func buildPairedPeerViews(s settings, activity peerActivityStore, live map[string]int) []pairedPeerView {
	views := make([]pairedPeerView, 0, len(s.Peers)+len(s.Revoking)+1)
	seen := make(map[string]struct{}, len(s.Peers)+len(s.Revoking)+1)
	for _, peer := range s.Peers {
		seen[peer.ID] = struct{}{}
		pairedAt := peer.PairedAt.UTC()
		view := pairedPeerView{
			ID:                peer.ID,
			Name:              peer.Name,
			Transport:         peer.Transport,
			PairedAt:          &pairedAt,
			ActiveConnections: live[peer.ID],
			Connected:         live[peer.ID] > 0,
		}
		if act, ok := activity.Peers[peer.ID]; ok && !act.LastConnectedAt.IsZero() {
			ts := act.LastConnectedAt.UTC()
			view.LastConnectedAt = &ts
		}
		views = append(views, view)
	}
	for _, pending := range s.Revoking {
		if _, exists := seen[pending.ID]; exists || pending.Legacy || pending.ID == legacyPeerID {
			continue
		}
		seen[pending.ID] = struct{}{}
		view := pairedPeerView{
			ID:                pending.ID,
			Name:              pending.Name,
			Transport:         pending.Transport,
			Revoking:          true,
			ActiveConnections: live[pending.ID],
			Connected:         live[pending.ID] > 0,
		}
		if pending.PairedAt != nil && !pending.PairedAt.IsZero() {
			ts := pending.PairedAt.UTC()
			view.PairedAt = &ts
		}
		if act, ok := activity.Peers[pending.ID]; ok && !act.LastConnectedAt.IsZero() {
			ts := act.LastConnectedAt.UTC()
			view.LastConnectedAt = &ts
		}
		views = append(views, view)
	}
	slices.SortFunc(views, func(a, b pairedPeerView) int {
		if a.PairedAt != nil && b.PairedAt != nil {
			if a.PairedAt.After(*b.PairedAt) {
				return -1
			}
			if b.PairedAt.After(*a.PairedAt) {
				return 1
			}
		}
		return strings.Compare(a.ID, b.ID)
	})
	if s.legacyPairingActive() {
		legacy := pairedPeerView{
			ID:                legacyPeerID,
			Name:              legacyPeerName,
			Transport:         legacyPeerID,
			Legacy:            true,
			ActiveConnections: live[legacyPeerID],
			Connected:         live[legacyPeerID] > 0,
		}
		if act, ok := activity.Peers[legacyPeerID]; ok && !act.LastConnectedAt.IsZero() {
			ts := act.LastConnectedAt.UTC()
			legacy.LastConnectedAt = &ts
		}
		views = append(views, legacy)
	} else if slices.ContainsFunc(s.Revoking, func(p revokingPeer) bool { return p.ID == legacyPeerID }) {
		legacy := pairedPeerView{
			ID:                legacyPeerID,
			Name:              legacyPeerName,
			Transport:         legacyPeerID,
			Legacy:            true,
			Revoking:          true,
			ActiveConnections: live[legacyPeerID],
			Connected:         live[legacyPeerID] > 0,
		}
		if act, ok := activity.Peers[legacyPeerID]; ok && !act.LastConnectedAt.IsZero() {
			ts := act.LastConnectedAt.UTC()
			legacy.LastConnectedAt = &ts
		}
		views = append(views, legacy)
	}
	return views
}

func listPairedPeers(dir string) ([]pairedPeerView, error) {
	s, err := readSettings(dir)
	if err != nil {
		return nil, err
	}
	activity, err := readPeerActivity(dir)
	if err != nil {
		activity = peerActivityStore{Version: 1, Peers: map[string]peerActivity{}}
	}
	return buildPairedPeerViews(s, activity, activeConnections(dir)), nil
}

func revokePairedPeer(dir, id string) (revokePeerResult, error) {
	return revokePairedPeerWithTimeout(dir, id, peerRevokeDisconnectTimeout)
}

func revokePairedPeerWithTimeout(dir, id string, disconnectTimeout time.Duration) (revokePeerResult, error) {
	id = strings.TrimSpace(id)
	if id == "" {
		return revokePeerResult{}, errPeerNotFound
	}
	var (
		removedName   string
		removedLegacy bool
		registries    []liveRegistry
		inspectErr    error
	)
	s, err := editSettings(dir, func(s *settings) error {
		var entry revokingPeer
		if id == legacyPeerID {
			if s.legacyPairingActive() {
				s.PeerCredentials = true
				s.LegacyEnabled = false
				entry = revokingPeer{
					ID:        legacyPeerID,
					Name:      legacyPeerName,
					Transport: legacyPeerID,
					Legacy:    true,
				}
			} else if idx := slices.IndexFunc(s.Revoking, func(p revokingPeer) bool { return p.ID == legacyPeerID }); idx >= 0 {
				entry = s.Revoking[idx]
			} else {
				return errPeerNotFound
			}
		} else if idx := slices.IndexFunc(s.Peers, func(p pairedPeer) bool { return p.ID == id }); idx >= 0 {
			peer := s.Peers[idx]
			pairedAt := peer.PairedAt.UTC()
			entry = revokingPeer{
				ID:        peer.ID,
				Name:      peer.Name,
				Transport: peer.Transport,
				PairedAt:  &pairedAt,
			}
			s.Peers = slices.Delete(s.Peers, idx, idx+1)
		} else if idx := slices.IndexFunc(s.Revoking, func(p revokingPeer) bool { return p.ID == id }); idx >= 0 {
			entry = s.Revoking[idx]
		} else {
			return errPeerNotFound
		}
		removedName = entry.Name
		removedLegacy = entry.Legacy
		registries, inspectErr = inspectLiveRegistries(dir)
		s.Revoking = slices.DeleteFunc(s.Revoking, func(p revokingPeer) bool { return p.ID == id })
		if inspectErr != nil || len(registries) > 0 {
			s.Revoking = append(s.Revoking, entry)
		}
		return nil
	})
	if err != nil {
		return revokePeerResult{}, err
	}
	if inspectErr != nil {
		return revokePeerResult{}, &peerRevokeDisconnectError{
			ID:    id,
			Name:  removedName,
			Cause: inspectErr,
		}
	}
	if len(registries) > 0 {
		pending, disconnectErr := disconnectFromRegistries(registries, id, disconnectTimeout)
		if disconnectErr != nil {
			return revokePeerResult{}, &peerRevokeDisconnectError{
				ID:                 id,
				Name:               removedName,
				PendingConnections: pending,
				Cause:              disconnectErr,
			}
		}
		s, err = editSettings(dir, func(s *settings) error {
			s.Revoking = slices.DeleteFunc(s.Revoking, func(p revokingPeer) bool { return p.ID == id })
			return nil
		})
		if err != nil {
			return revokePeerResult{}, err
		}
	}
	_ = deletePeerActivity(dir, id)
	activity, err := readPeerActivity(dir)
	if err != nil {
		activity = peerActivityStore{Version: 1, Peers: map[string]peerActivity{}}
	}
	return revokePeerResult{
		Revoked: true,
		ID:      id,
		Name:    removedName,
		Legacy:  removedLegacy,
		Peers:   buildPairedPeerViews(s, activity, activeConnections(dir)),
	}, nil
}

type trackedPeerSession struct {
	id      uint64
	peerID  string
	cancel  context.CancelFunc
	done    chan struct{}
	mu      sync.Mutex
	settled []<-chan struct{}
}

func (s *trackedPeerSession) attachSettled(ch <-chan struct{}) {
	if ch == nil {
		return
	}
	s.mu.Lock()
	s.settled = append(s.settled, ch)
	s.mu.Unlock()
}

func (s *trackedPeerSession) waitSettled() {
	for {
		s.mu.Lock()
		pending := s.settled
		s.settled = nil
		s.mu.Unlock()
		if len(pending) == 0 {
			return
		}
		for _, ch := range pending {
			<-ch
		}
	}
}

type peerSessionLease struct {
	registry *peerSessionRegistry
	session  *trackedPeerSession
	once     sync.Once
}

func (l *peerSessionLease) peerID() string {
	return l.session.peerID
}

func (l *peerSessionLease) attachTerminal(settled <-chan struct{}) {
	l.session.attachSettled(settled)
}

func (l *peerSessionLease) isActive() bool {
	r := l.registry
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.closed {
		return false
	}
	conns := r.active[l.session.peerID]
	return conns != nil && conns[l.session.id] == l.session
}

func (l *peerSessionLease) authorizeTerminal(connCtx context.Context) (settings, error) {
	if l.registry.beforeTerminalOpen != nil {
		l.registry.beforeTerminalOpen(l.session.peerID)
	}
	return withSettingsLock(l.registry.dir, func(st settings) error {
		if connCtx != nil && connCtx.Err() != nil {
			return admissionRefusal("revoked")
		}
		if reason := st.admissionError(l.registry.generation, l.registry.link); reason != "" {
			return admissionRefusal(reason)
		}
		if !st.peerAllowed(l.session.peerID) || !l.isActive() {
			return admissionRefusal("revoked")
		}
		return nil
	})
}

func (l *peerSessionLease) finish() {
	if l == nil {
		return
	}
	l.once.Do(func() {
		l.session.waitSettled()
		l.registry.untrack(l.session)
	})
}

type peerSessionRegistry struct {
	dir                string
	link               string
	generation         string
	filePath           string
	lockPath           string
	lock               *flock.Flock
	ctrlLn             net.Listener
	controlToken       string
	ctrlWG             sync.WaitGroup
	ctrlDone           chan struct{}
	mu                 sync.Mutex
	next               uint64
	active             map[string]map[uint64]*trackedPeerSession
	closed             bool
	closeWait          time.Duration
	closeOnce          sync.Once
	settledDone        chan struct{}
	stopWatch          context.CancelFunc
	watchDone          chan struct{}
	beforeAdmit        func(peerID string)
	afterAdmit         func(peerID string)
	beforeTerminalOpen func(peerID string)
	beforePolicyEval   func()
}

func newPeerSessionRegistry(parent context.Context, dir, link, generation string) (*peerSessionRegistry, error) {
	activeDir := activeConnectionsDir(dir)
	if err := ensurePrivateDir(activeDir); err != nil {
		return nil, err
	}
	tokenRaw, err := randomBytes(peerControlTokenBytes)
	if err != nil {
		return nil, err
	}
	controlToken := hex.EncodeToString(tokenRaw)
	ctrlLn, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return nil, err
	}
	watcher, err := fsnotify.NewWatcher()
	if err != nil {
		_ = ctrlLn.Close()
		return nil, err
	}
	if err := watcher.Add(dir); err != nil {
		_ = watcher.Close()
		_ = ctrlLn.Close()
		return nil, err
	}
	stem := link + "-" + strings.ToLower(rand.Text()[:12])
	lockPath := filepath.Join(activeDir, stem+".lock")
	filePath := filepath.Join(activeDir, stem+".json")
	lock := flock.New(lockPath)
	meta := activeRegistryFile{
		Link:           link,
		ControlAddress: ctrlLn.Addr().String(),
		ControlToken:   controlToken,
	}
	watchCtx, stopWatch := context.WithCancel(parent)
	reg := &peerSessionRegistry{
		dir:          dir,
		link:         link,
		generation:   generation,
		filePath:     filePath,
		lockPath:     lockPath,
		lock:         lock,
		ctrlLn:       ctrlLn,
		controlToken: controlToken,
		ctrlDone:     make(chan struct{}),
		active:       map[string]map[uint64]*trackedPeerSession{},
		settledDone:  make(chan struct{}),
		stopWatch:    stopWatch,
		watchDone:    make(chan struct{}),
	}
	go reg.serveControl()
	_, err = withSettingsLock(dir, func(settings) error {
		if err := lock.Lock(); err != nil {
			return err
		}
		if err := save(filePath, meta); err != nil {
			_ = lock.Unlock()
			_ = os.Remove(lockPath)
			return err
		}
		return nil
	})
	if err != nil {
		stopWatch()
		_ = watcher.Close()
		_ = ctrlLn.Close()
		<-reg.ctrlDone
		reg.ctrlWG.Wait()
		return nil, err
	}
	go func() {
		defer close(reg.watchDone)
		defer watcher.Close()
		ticker := time.NewTicker(250 * time.Millisecond)
		defer ticker.Stop()
		for {
			select {
			case <-watchCtx.Done():
				return
			case event, ok := <-watcher.Events:
				if !ok {
					return
				}
				if filepath.Base(event.Name) == "sharing.json" {
					reg.enforcePolicy()
				}
			case _, ok := <-watcher.Errors:
				if !ok {
					return
				}
			case <-ticker.C:
				if reg.hasActive() {
					reg.enforcePolicy()
				}
			}
		}
	}()
	return reg, nil
}

func (r *peerSessionRegistry) serveControl() {
	defer close(r.ctrlDone)
	for {
		conn, err := r.ctrlLn.Accept()
		if err != nil {
			return
		}
		r.ctrlWG.Add(1)
		go func(c net.Conn) {
			defer r.ctrlWG.Done()
			r.handleControlConn(c)
		}(conn)
	}
}

func (r *peerSessionRegistry) handleControlConn(conn net.Conn) {
	defer conn.Close()
	_ = conn.SetDeadline(time.Now().Add(10 * time.Second))
	var req peerControlRequest
	if err := json.NewDecoder(io.LimitReader(conn, peerControlMaxRequestBytes)).Decode(&req); err != nil {
		return
	}
	if subtle.ConstantTimeCompare([]byte(req.Token), []byte(r.controlToken)) != 1 {
		return
	}
	var reply peerControlReply
	switch req.Action {
	case "counts":
		reply = peerControlReply{OK: true, Peers: r.snapshotCounts()}
	case "revoke":
		timeout := peerRevokeDisconnectTimeout
		if req.TimeoutMs > 0 {
			timeout = min(time.Duration(req.TimeoutMs)*time.Millisecond, 10*time.Second)
		}
		ctx, cancel := context.WithTimeout(context.Background(), timeout)
		remaining, err := r.revokePeer(ctx, req.PeerID)
		cancel()
		reply = peerControlReply{
			OK:        err == nil && remaining == 0,
			Remaining: remaining,
		}
		if err != nil {
			reply.Error = err.Error()
		}
	default:
		reply = peerControlReply{OK: false, Error: "unknown control action"}
	}
	_ = json.NewEncoder(conn).Encode(reply)
}

func (r *peerSessionRegistry) snapshotCounts() map[string]int {
	r.mu.Lock()
	defer r.mu.Unlock()
	counts := make(map[string]int, len(r.active))
	for id, conns := range r.active {
		if len(conns) > 0 {
			counts[id] = len(conns)
		}
	}
	return counts
}

func (r *peerSessionRegistry) activeCount(peerID string) int {
	r.mu.Lock()
	defer r.mu.Unlock()
	return len(r.active[peerID])
}

func (r *peerSessionRegistry) hasActive() bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	return len(r.active) > 0
}

func (r *peerSessionRegistry) registerLocked(peerID string, cancel context.CancelFunc) (*peerSessionLease, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.closed {
		return nil, net.ErrClosed
	}
	r.next++
	session := &trackedPeerSession{
		id:     r.next,
		peerID: peerID,
		cancel: cancel,
		done:   make(chan struct{}),
	}
	if r.active[peerID] == nil {
		r.active[peerID] = map[uint64]*trackedPeerSession{}
	}
	r.active[peerID][session.id] = session
	return &peerSessionLease{registry: r, session: session}, nil
}

func (r *peerSessionRegistry) admitPeer(peerID string, cancel context.CancelFunc) (*peerSessionLease, error) {
	if r.beforeAdmit != nil {
		r.beforeAdmit(peerID)
	}
	var lease *peerSessionLease
	_, err := withSettingsLock(r.dir, func(st settings) error {
		if reason := st.admissionError(r.generation, r.link); reason != "" {
			return admissionRefusal(reason)
		}
		if !st.peerAllowed(peerID) {
			return errCredential
		}
		var err error
		lease, err = r.registerLocked(peerID, cancel)
		return err
	})
	if err != nil {
		return nil, err
	}
	_ = recordPeerConnected(r.dir, peerID, r.link, time.Now().UTC())
	if r.afterAdmit != nil {
		r.afterAdmit(peerID)
	}
	return lease, nil
}

func (r *peerSessionRegistry) admitSecret(secret []byte, cancel context.CancelFunc) (*peerSessionLease, byte, error) {
	if r.beforeAdmit != nil {
		peekID := ""
		if st, err := readSettings(r.dir); err == nil {
			if id, ok := st.matchSecret(secret); ok {
				peekID = id
			}
		}
		r.beforeAdmit(peekID)
	}
	var lease *peerSessionLease
	code := byte(1)
	_, err := withSettingsLock(r.dir, func(st settings) error {
		switch {
		case !st.methodEnabled(r.link):
			code = 2
			return nil
		case st.Identity.generation() != r.generation:
			code = 3
			return nil
		default:
			matchedID, matched := st.matchSecret(secret)
			if !matched {
				code = 4
				return nil
			}
			var err error
			lease, err = r.registerLocked(matchedID, cancel)
			return err
		}
	})
	if err != nil {
		return nil, 0, err
	}
	if code != 1 {
		return nil, code, nil
	}
	_ = recordPeerConnected(r.dir, lease.peerID(), r.link, time.Now().UTC())
	if r.afterAdmit != nil {
		r.afterAdmit(lease.peerID())
	}
	return lease, 1, nil
}

func (r *peerSessionRegistry) untrack(session *trackedPeerSession) {
	r.mu.Lock()
	if conns := r.active[session.peerID]; conns != nil {
		if conns[session.id] == session {
			delete(conns, session.id)
		}
		if len(conns) == 0 {
			delete(r.active, session.peerID)
		}
	}
	r.mu.Unlock()
	close(session.done)
}

func (r *peerSessionRegistry) revokePeer(ctx context.Context, peerID string) (int, error) {
	r.mu.Lock()
	var targets []*trackedPeerSession
	for _, s := range r.active[peerID] {
		targets = append(targets, s)
	}
	r.mu.Unlock()

	for _, s := range targets {
		s.cancel()
	}
	for _, s := range targets {
		select {
		case <-s.done:
		case <-ctx.Done():
			return r.activeCount(peerID), ctx.Err()
		}
	}
	if remaining := r.activeCount(peerID); remaining > 0 {
		return remaining, errors.New("revoked peer still has active connections")
	}
	return 0, nil
}

func (r *peerSessionRegistry) setBeforePolicyEval(fn func()) {
	r.mu.Lock()
	r.beforePolicyEval = fn
	r.mu.Unlock()
}

func (r *peerSessionRegistry) enforcePolicy() {
	var revoked []*trackedPeerSession
	_, err := withSettingsLock(r.dir, func(st settings) error {
		r.mu.Lock()
		hook := r.beforePolicyEval
		r.mu.Unlock()
		if hook != nil {
			hook()
		}
		r.mu.Lock()
		defer r.mu.Unlock()
		for peerID, conns := range r.active {
			if !st.peerAllowed(peerID) {
				for _, s := range conns {
					revoked = append(revoked, s)
				}
			}
		}
		return nil
	})
	if err != nil {
		return
	}
	for _, s := range revoked {
		s.cancel()
	}
}

func (r *peerSessionRegistry) activeSessionsSnapshot() []*trackedPeerSession {
	r.mu.Lock()
	defer r.mu.Unlock()
	var sessions []*trackedPeerSession
	for _, conns := range r.active {
		for _, s := range conns {
			sessions = append(sessions, s)
		}
	}
	return sessions
}

func (r *peerSessionRegistry) cleanupControlAndFiles() {
	_ = r.ctrlLn.Close()
	<-r.ctrlDone
	r.ctrlWG.Wait()
	_ = r.lock.Unlock()
	_ = os.Remove(r.filePath)
	_ = os.Remove(r.lockPath)
	close(r.settledDone)
}

func (r *peerSessionRegistry) close() {
	if r == nil {
		return
	}
	r.closeOnce.Do(func() {
		r.mu.Lock()
		r.closed = true
		var sessions []*trackedPeerSession
		for _, conns := range r.active {
			for _, s := range conns {
				sessions = append(sessions, s)
			}
		}
		r.mu.Unlock()

		r.stopWatch()
		<-r.watchDone

		for _, s := range sessions {
			s.cancel()
		}
		waitTimeout := r.closeWait
		if waitTimeout <= 0 {
			waitTimeout = peerRegistryCloseWait
		}
		waitCtx, stopWait := context.WithTimeout(context.Background(), waitTimeout)
		allSettled := true
		for _, s := range sessions {
			select {
			case <-s.done:
			case <-waitCtx.Done():
				allSettled = false
			}
			if !allSettled {
				break
			}
		}
		stopWait()

		if allSettled && !r.hasActive() {
			r.cleanupControlAndFiles()
			return
		}
		go func() {
			for {
				remaining := r.activeSessionsSnapshot()
				if len(remaining) == 0 {
					r.cleanupControlAndFiles()
					return
				}
				for _, s := range remaining {
					s.cancel()
				}
				for _, s := range remaining {
					<-s.done
				}
			}
		}()
	})
}
