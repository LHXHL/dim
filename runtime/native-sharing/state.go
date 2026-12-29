package main

import (
	"crypto/ed25519"
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/gofrs/flock"
)

type methodOptions struct {
	Tailnet tailnetSettings `json:"tailscale,omitzero"`
}

type settings struct {
	methodOptions
	Methods         []string       `json:"methods,omitempty"`
	Version         int            `json:"version"`
	Grant           *pairingCode   `json:"pairing,omitempty"`
	Name            string         `json:"name"`
	LANOff          bool           `json:"lanOff,omitempty"`
	TailnetOff      bool           `json:"tailnetOff,omitempty"`
	Enabled         bool           `json:"enabled"`
	Identity        identity       `json:"identity"`
	Revision        uint64         `json:"revision"`
	PeerCredentials bool           `json:"peerCredentials,omitempty"`
	LegacyEnabled   bool           `json:"legacyEnabled,omitempty"`
	Peers           []pairedPeer   `json:"peers,omitempty"`
	Revoking        []revokingPeer `json:"revoking,omitempty"`
}

func (s settings) methodEnabled(link string) bool {
	if !s.Enabled {
		return false
	}
	if s.Version == 4 {
		return slices.Contains(s.Methods, link)
	}
	switch link {
	case "lan":
		return !s.LANOff
	case "tailscale":
		return !s.TailnetOff
	default:
		return false
	}
}

func (s *settings) selectMethods(ids []string) {
	s.Enabled = len(ids) != 0
	if !s.Enabled {
		s.Grant = nil
	}
	if s.Version == 4 || slices.ContainsFunc(ids, func(id string) bool { return id != "lan" && id != "tailscale" }) {
		s.Version, s.Methods = 4, ids
		s.LANOff, s.TailnetOff = false, false
		return
	}
	s.LANOff = s.Enabled && !slices.Contains(ids, "lan")
	s.TailnetOff = s.Enabled && !slices.Contains(ids, "tailscale")
}

func (s settings) admissionError(generation, link string) string {
	if !s.methodEnabled(link) {
		return "sharing-disabled"
	}
	if s.Identity.generation() != generation {
		return "revoked"
	}
	return ""
}

func load(path string, dst any) error {
	info, err := os.Lstat(path)
	if err != nil {
		return err
	}
	if !info.Mode().IsRegular() || (runtime.GOOS != "windows" && info.Mode().Perm()&0077 != 0) {
		return errors.New("sharing data must be a private regular file")
	}
	data, err := readFileShared(path)
	if err != nil {
		return err
	}
	return json.Unmarshal(data, dst)
}
func save(path string, data any) error {
	return writeJSON(path, data, replaceFile)
}

func writeJSON(path string, data any, replace func(string, string) error) error {
	f, err := os.CreateTemp(filepath.Dir(path), ".sharing-*")
	if err != nil {
		return err
	}
	defer os.Remove(f.Name())
	err = json.NewEncoder(f).Encode(data)
	if err == nil {
		err = f.Sync()
	}
	ce := f.Close()
	if err != nil {
		return err
	}
	if ce != nil {
		return ce
	}
	return replace(f.Name(), path)
}
func storedSettings(dir string) (settings, error) {
	var s settings
	err := load(filepath.Join(dir, "sharing.json"), &s)
	if errors.Is(err, os.ErrNotExist) {
		s.Version = 2
		s.PeerCredentials = true
		s.Name, err = os.Hostname()
		if err == nil && !validName(s.Name) {
			s.Name = strings.SplitN(s.Name, ".", 2)[0]
			if !validName(s.Name) {
				s.Name = "Dim"
			}
		}
		return s, err
	}
	if err == nil && (len(s.Identity.Seed) != ed25519.SeedSize || len(s.Identity.Secret) != secretSize) {
		err = errCredential
	}
	return s, err
}
func readSettings(dir string) (settings, error) {
	return withSettingsLock(dir, nil)
}

func withSettingsLock(dir string, fn func(settings) error) (settings, error) {
	lock := flock.New(filepath.Join(dir, "settings.lock"))
	if err := lock.Lock(); err != nil {
		return settings{}, err
	}
	defer lock.Unlock()
	s, err := storedSettings(dir)
	if err != nil {
		return s, err
	}
	switch s.Version {
	case 0:
		s.Grant = nil
		s.Identity.Secret, err = randomBytes(secretSize)
		if err != nil {
			return s, err
		}
		s.Version = 2
		s.PeerCredentials = true
		s.LegacyEnabled = false
		s.Peers = nil
		s.Revoking = nil
		s.Revision++
		if err := writeJSON(filepath.Join(dir, "sharing.json"), s, replaceDurably); err != nil {
			return s, err
		}
	case 2, 3, 4:
	default:
		return s, errors.New("unsupported sharing settings version")
	}
	if fn != nil {
		if err := fn(s); err != nil {
			return s, err
		}
	}
	return s, nil
}

func editSettings(dir string, edit func(*settings) error) (settings, error) {
	lock := flock.New(filepath.Join(dir, "settings.lock"))
	if err := lock.Lock(); err != nil {
		return settings{}, err
	}
	defer lock.Unlock()
	s, err := storedSettings(dir)
	if err != nil {
		return s, err
	}
	switch s.Version {
	case 0:
		s.Grant = nil
		s.Identity.Secret, err = randomBytes(secretSize)
		if err != nil {
			return s, err
		}
		s.Version = 2
		s.PeerCredentials = true
		s.LegacyEnabled = false
		s.Peers = nil
		s.Revoking = nil
		s.Revision++
	case 2, 3, 4:
		if edit == nil {
			return s, nil
		}
		if !s.PeerCredentials && len(s.Identity.Seed) == ed25519.SeedSize {
			s.PeerCredentials = true
			s.LegacyEnabled = true
		}
	default:
		return s, errors.New("unsupported sharing settings version")
	}
	if edit != nil {
		if err = edit(&s); err != nil {
			return s, err
		}
	}
	return s, writeJSON(filepath.Join(dir, "sharing.json"), s, replaceDurably)
}
func validName(name string) bool {
	return name != "" && len(name) <= 63 && utf8.ValidString(name) && strings.IndexFunc(name, unicode.IsControl) < 0
}
func mutate(dir, op, name string) (settings, error) {
	s, err := editSettings(dir, func(s *settings) error {
		var err error
		if s.Identity.Seed == nil {
			s.Identity, err = newIdentity()
			if err != nil {
				return err
			}
			s.PeerCredentials = true
			s.LegacyEnabled = false
		}
		switch op {
		case "method-on", "method-off":
			if _, ok := sharingMethods[name]; !ok {
				return fmt.Errorf("unknown sharing method %q", name)
			}
			var ids []string
			if s.Version == 4 {
				ids = slices.Clone(s.Methods)
			} else {
				for _, id := range []string{"lan", "tailscale"} {
					if s.methodEnabled(id) {
						ids = append(ids, id)
					}
				}
				s.Version = 3
			}
			ids = slices.DeleteFunc(ids, func(id string) bool { return id == name })
			if op == "method-on" {
				ids = append(ids, name)
			}
			slices.Sort(ids)
			s.selectMethods(ids)
		case "enable":
			s.selectMethods(slices.Sorted(maps.Keys(sharingMethods)))
		case "disable":
			s.selectMethods(nil)
		case "rename":
			name = strings.TrimSpace(name)
			if !validName(name) {
				return errors.New("name must be 1 to 63 UTF-8 bytes without control characters")
			}
			s.Name = name
		case "tailscale-allow":
			s.Tailnet.Allow = name
			if err := s.Tailnet.validate(); err != nil {
				return err
			}
		case "tailscale-backend":
			s.Tailnet.Node = name
			if name == "system" {
				s.Tailnet.Node = ""
			}
			if err := s.Tailnet.validate(); err != nil {
				return err
			}
		case "reset":
			s.Grant = nil
			s.Identity.Secret, err = randomBytes(secretSize)
			if err != nil {
				return err
			}
			s.PeerCredentials = true
			s.LegacyEnabled = false
			s.Peers = nil
			s.Revoking = nil
		default:
			return fmt.Errorf("unknown sharing setting %q", op)
		}
		s.Revision++
		return nil
	})
	if err == nil && op == "reset" {
		_ = clearPeerActivity(dir)
	}
	return s, err
}
