package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"time"

	"github.com/fsnotify/fsnotify"
	"github.com/gofrs/flock"
)

func sharing(ctx context.Context, dir, endpoint string) error {
	owner := flock.New(filepath.Join(dir, "serving.lock"))
	ok, err := owner.TryLock()
	if err != nil {
		return err
	}
	if !ok {
		return errors.New("sharing supervisor already running")
	}
	defer owner.Unlock()
	runtimeDir := filepath.Join(dir, "lan-runtime")
	if err = os.RemoveAll(runtimeDir); err != nil {
		return err
	}
	if err = os.Mkdir(runtimeDir, 0700); err != nil {
		return err
	}
	defer os.RemoveAll(runtimeDir)
	statusFile := filepath.Join(dir, "listener.json")
	defer os.Remove(statusFile)
	watcher, err := fsnotify.NewWatcher()
	if err != nil {
		return err
	}
	defer watcher.Close()
	if err = watcher.Add(dir); err != nil {
		return err
	}
	accountChange := make(chan struct{}, 1)
	accountCtx, endAccount := context.WithCancel(ctx)
	accountDone := make(chan struct{})
	go func() {
		defer close(accountDone)
		serveAccountSharing(accountCtx, dir, runtimeDir, endpoint, accountChange)
	}()
	defer func() { endAccount(); <-accountDone }()
	changed := make(chan struct{}, 1)
	host := listenerHost{ctx: ctx, dir: dir, runtimeDir: runtimeDir, endpoint: endpoint, changed: func() {
		select {
		case changed <- struct{}{}:
		default:
		}
	}}
	active := make(map[string]methodListener)
	defer func() {
		for _, listener := range active {
			listener.close()
		}
	}()
	ids := slices.Sorted(maps.Keys(sharingMethods))
	var previous status
	refresh := time.NewTicker(15 * time.Second)
	defer refresh.Stop()
	for {
		s, err := readSettings(dir)
		if err != nil {
			return err
		}
		st := status{Name: s.Name, Enabled: s.Enabled, Revision: s.Revision, Addresses: []string{}}
		for _, id := range ids {
			listener := active[id]
			if !s.methodEnabled(id) {
				if listener != nil {
					listener.close()
					delete(active, id)
				}
				continue
			}
			if listener == nil {
				host.id = id
				listener = sharingMethods[id].listen(host)
				active[id] = listener
			}
			st.Types = append(st.Types, listener.refresh(s))
		}
		st.projectRoutes()
		if !reflect.DeepEqual(previous, st) {
			if err := save(statusFile, st); err != nil {
				return err
			}
			previous = st
		}
	waiting:
		for {
			select {
			case <-ctx.Done():
				return nil
			case <-changed:
				break waiting
			case err := <-watcher.Errors:
				return err
			case event := <-watcher.Events:
				name := filepath.Base(event.Name)
				if name == "rcp-host.json" || strings.HasPrefix(name, revokedPrefix) {
					select {
					case accountChange <- struct{}{}:
					default:
					}
				}
				if name == "sharing.json" {
					break waiting
				}
			case <-refresh.C:
				if s.Enabled {
					break waiting
				}
			}
		}
	}
}
func localStatus(dir string, s settings, wait bool) (status, error) {
	st := status{Name: s.Name, Enabled: s.Enabled, Revision: s.Revision, Addresses: []string{}}
	deadline := time.Now().Add(15 * time.Second)
	for {
		var live status
		err := load(filepath.Join(dir, "listener.json"), &live)
		applied := err == nil && live.Revision == s.Revision
		if applied || wait && !s.Enabled {
			lock := flock.New(filepath.Join(dir, "serving.lock"))
			free, err := lock.TryLock()
			if err != nil {
				return st, err
			}
			if free {
				lock.Unlock()
				if !s.Enabled {
					break
				}
			} else if applied {
				st = live
				if !wait || st.Error == "" || !slices.ContainsFunc(st.Types, func(link linkTypeStatus) bool { return link.State == "starting" }) {
					break
				}
			}
		}
		if !wait || time.Now().After(deadline) {
			if (s.Enabled || wait) && st.Error == "" {
				st.Error = "sharing supervisor is unavailable"
			}
			break
		}
		time.Sleep(40 * time.Millisecond)
	}
	if st.Types == nil {
		st.Types = []linkTypeStatus{}
	}
	st.LANEnabled = s.methodEnabled("lan")
	st.TailnetEnabled = s.methodEnabled("tailscale")
	st.TailnetConfig = s.Tailnet
	if s.Enabled && len(st.Types) == 0 {
		state := "ready"
		if st.Error != "" {
			state = "unavailable"
		}
		for _, id := range slices.Sorted(maps.Keys(sharingMethods)) {
			if s.methodEnabled(id) {
				st.Types = append(st.Types, linkTypeStatus{ID: id, State: state, Routes: []routeStatus{}, Error: st.Error, Config: json.RawMessage("{}")})
			}
		}
	}
	if st.Error != "" && wait {
		return st, fmt.Errorf("%s", st.Error)
	}
	return st, nil
}
