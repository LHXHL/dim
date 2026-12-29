package main

import (
	"context"
	"crypto/hmac"
	"crypto/rand"
	"crypto/subtle"
	"crypto/x509"
	"errors"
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
	legacyPeerID          = "legacy"
	legacyPeerName        = "Pre-upgrade pairings (shared credential)"
	defaultPairedPeerName = "Paired computer"
	peerIDByteLength      = 10
)

var errPeerNotFound = errors.New("paired computer not found")

type pairedPeer struct {
	ID        string    `json:"id"`
	Name      string    `json:"name"`
	Transport string    `json:"transport"`
	Secret    []byte    `json:"secret"`
	PairedAt  time.Time `json:"pairedAt"`
}

type pairedPeerView struct {
	ID                string     `json:"id"`
	Name              string     `json:"name"`
	Transport         string     `json:"transport"`
	Legacy            bool       `json:"legacy,omitempty"`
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

type activeConnectionsFile struct {
	Link  string         `json:"link"`
	Peers map[string]int `json:"peers"`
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

func activeConnections(dir string) map[string]int {
	counts := map[string]int{}
	entries, err := os.ReadDir(activeConnectionsDir(dir))
	if err != nil {
		return counts
	}
	for _, entry := range entries {
		name := entry.Name()
		if entry.IsDir() || !strings.HasSuffix(name, ".json") {
			continue
		}
		stem := strings.TrimSuffix(name, ".json")
		lock := flock.New(filepath.Join(activeConnectionsDir(dir), stem+".lock"))
		free, err := lock.TryLock()
		if err != nil {
			continue
		}
		if free {
			_ = lock.Unlock()
			continue
		}
		var snapshot activeConnectionsFile
		if err := load(filepath.Join(activeConnectionsDir(dir), name), &snapshot); err != nil {
			continue
		}
		for id, count := range snapshot.Peers {
			if count > 0 {
				counts[id] += count
			}
		}
	}
	return counts
}

func buildPairedPeerViews(s settings, activity peerActivityStore, live map[string]int) []pairedPeerView {
	views := make([]pairedPeerView, 0, len(s.Peers)+1)
	for _, peer := range s.Peers {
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
	id = strings.TrimSpace(id)
	if id == "" {
		return revokePeerResult{}, errPeerNotFound
	}
	var removedName string
	var removedLegacy bool
	s, err := editSettings(dir, func(s *settings) error {
		if id == legacyPeerID {
			if !s.legacyPairingActive() {
				return errPeerNotFound
			}
			s.PeerCredentials = true
			s.LegacyEnabled = false
			removedName = legacyPeerName
			removedLegacy = true
			return nil
		}
		idx := slices.IndexFunc(s.Peers, func(p pairedPeer) bool { return p.ID == id })
		if idx < 0 {
			return errPeerNotFound
		}
		removedName = s.Peers[idx].Name
		s.Peers = slices.Delete(s.Peers, idx, idx+1)
		return nil
	})
	if err != nil {
		return revokePeerResult{}, err
	}
	_ = deletePeerActivity(dir, id)
	deadline := time.Now().Add(2 * time.Second)
	for activeConnections(dir)[id] > 0 && time.Now().Before(deadline) {
		time.Sleep(20 * time.Millisecond)
	}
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

type peerSessionRegistry struct {
	dir        string
	link       string
	generation string
	filePath   string
	lockPath   string
	lock       *flock.Flock
	mu         sync.Mutex
	next       uint64
	active     map[string]map[uint64]context.CancelFunc
	closed     bool
	stopWatch  context.CancelFunc
	watchDone  chan struct{}
}

func newPeerSessionRegistry(parent context.Context, dir, link, generation string) (*peerSessionRegistry, error) {
	activeDir := activeConnectionsDir(dir)
	if err := os.MkdirAll(activeDir, 0700); err != nil {
		return nil, err
	}
	if err := secureDirectory(activeDir); err != nil {
		return nil, err
	}
	stem := link + "-" + strings.ToLower(rand.Text()[:12])
	lockPath := filepath.Join(activeDir, stem+".lock")
	filePath := filepath.Join(activeDir, stem+".json")
	lock := flock.New(lockPath)
	if err := lock.Lock(); err != nil {
		return nil, err
	}
	watcher, err := fsnotify.NewWatcher()
	if err != nil {
		_ = lock.Unlock()
		_ = os.Remove(lockPath)
		return nil, err
	}
	if err := watcher.Add(dir); err != nil {
		_ = watcher.Close()
		_ = lock.Unlock()
		_ = os.Remove(lockPath)
		return nil, err
	}
	watchCtx, stopWatch := context.WithCancel(parent)
	reg := &peerSessionRegistry{
		dir:        dir,
		link:       link,
		generation: generation,
		filePath:   filePath,
		lockPath:   lockPath,
		lock:       lock,
		active:     map[string]map[uint64]context.CancelFunc{},
		stopWatch:  stopWatch,
		watchDone:  make(chan struct{}),
	}
	_ = reg.writeSnapshotLocked()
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

func (r *peerSessionRegistry) hasActive() bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	return len(r.active) > 0
}

func (r *peerSessionRegistry) writeSnapshotLocked() error {
	counts := make(map[string]int, len(r.active))
	for id, conns := range r.active {
		if len(conns) > 0 {
			counts[id] = len(conns)
		}
	}
	return save(r.filePath, activeConnectionsFile{Link: r.link, Peers: counts})
}

func (r *peerSessionRegistry) track(peerID string, cancel context.CancelFunc) (uint64, bool) {
	r.mu.Lock()
	if r.closed {
		r.mu.Unlock()
		return 0, false
	}
	r.next++
	id := r.next
	if r.active[peerID] == nil {
		r.active[peerID] = map[uint64]context.CancelFunc{}
	}
	r.active[peerID][id] = cancel
	r.mu.Unlock()

	st, err := readSettings(r.dir)
	if err != nil || st.admissionError(r.generation, r.link) != "" || !st.peerAllowed(peerID) {
		cancel()
		r.untrack(peerID, id)
		return 0, false
	}
	_ = recordPeerConnected(r.dir, peerID, r.link, time.Now().UTC())
	r.mu.Lock()
	if !r.closed {
		_ = r.writeSnapshotLocked()
	}
	r.mu.Unlock()
	return id, true
}

func (r *peerSessionRegistry) untrack(peerID string, id uint64) {
	r.mu.Lock()
	defer r.mu.Unlock()
	conns := r.active[peerID]
	if conns == nil {
		return
	}
	delete(conns, id)
	if len(conns) == 0 {
		delete(r.active, peerID)
	}
	if !r.closed {
		_ = r.writeSnapshotLocked()
	}
}

func (r *peerSessionRegistry) enforcePolicy() {
	st, err := readSettings(r.dir)
	if err != nil {
		return
	}
	r.mu.Lock()
	var revoked []context.CancelFunc
	for peerID, conns := range r.active {
		if !st.peerAllowed(peerID) {
			for _, cancel := range conns {
				revoked = append(revoked, cancel)
			}
		}
	}
	r.mu.Unlock()
	for _, cancel := range revoked {
		cancel()
	}
}

func (r *peerSessionRegistry) close() {
	if r == nil {
		return
	}
	r.stopWatch()
	<-r.watchDone
	r.mu.Lock()
	r.closed = true
	var cancels []context.CancelFunc
	for _, conns := range r.active {
		for _, cancel := range conns {
			cancels = append(cancels, cancel)
		}
	}
	clear(r.active)
	r.mu.Unlock()
	for _, cancel := range cancels {
		cancel()
	}
	_ = os.Remove(r.filePath)
	_ = r.lock.Unlock()
	_ = os.Remove(r.lockPath)
}
