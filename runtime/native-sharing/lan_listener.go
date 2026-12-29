package main

import (
	"context"
	"encoding/json"
	"net"
	"net/netip"
	"os"
	"slices"
	"strconv"

	"github.com/arcships/rutis-network/discovery/mdns"
	"github.com/arcships/rutis-network/link/tcp"
	"github.com/arcships/rutis/go/rutis"
	"tailscale.com/net/tsaddr"
)

func init() {
	sharingMethods["lan"] = sharingMethod{
		listen: func(h listenerHost) methodListener { return &lanSharingListener{host: h, announce: advertise} },
		host:   endpointHost, endpoint: lanEndpoint, dial: connectLAN,
		discover: discoverLAN,
		plugins:  []*rutis.Definition{mdns.Plugin, tcp.Dial, tcp.Listen, registrationRow, lanTerminalRow},
	}
}

type lanPorts struct {
	Port         int `json:"port"`
	TerminalPort int `json:"terminalPort"`
}

type lanSharingListener struct {
	announce         func(context.Context, string, *net.TCPAddr)
	host             listenerHost
	listener         *lanListener
	generation       string
	announcedName    string
	announcedRoutes  []routeStatus
	stopAnnouncement func()
}

func (l *lanSharingListener) close() {
	if l.listener != nil {
		l.listener.close()
		l.listener = nil
	}
	if l.stopAnnouncement != nil {
		l.stopAnnouncement()
		l.stopAnnouncement = nil
	}
}

func (l *lanSharingListener) refresh(s settings) linkTypeStatus {
	st := linkTypeStatus{ID: l.host.id, State: "unavailable", Routes: []routeStatus{}, Config: json.RawMessage("{}")}
	bind := os.Getenv("DIMCODE_SHARING_LISTEN")
	if bind == "" {
		bind = ":" + strconv.Itoa(defaultLANPort)
	}
	terminalPort := 0
	generation := s.Identity.generation()
	if l.listener != nil {
		if l.generation != generation {
			bind, terminalPort = l.listener.entry.bound, l.listener.terminalPort
			l.close()
		} else if l.listener.entry.active(l.host.ctx) != nil || l.listener.terminal.active(l.host.ctx) != nil {
			l.close()
			st.Error = "LAN listener stopped"
			l.host.changed()
			return st
		}
	}
	if l.listener == nil {
		cwd, err := os.Getwd()
		if err != nil {
			st.Error = err.Error()
			return st
		}
		listener, err := listenLAN(l.host.ctx, l.host.runtimeDir, bind, terminalPort,
			terminalSessionConfig{Link: l.host.id, Endpoint: l.host.endpoint, SettingsDir: l.host.dir, WorkingDirectory: cwd}, s.Identity)
		if err != nil {
			st.Error = err.Error()
			return st
		}
		l.listener, l.generation = listener, generation
		go func() {
			select {
			case <-listener.entry.done:
			case <-listener.terminal.done:
			}
			l.host.changed()
		}()
	}
	bound, err := net.ResolveTCPAddr("tcp", l.listener.entry.bound)
	if err != nil {
		l.close()
		st.Error = err.Error()
		return st
	}
	st.State, st.Routes = "ready", addresses(bound)
	if l.announce != nil && (l.stopAnnouncement == nil || l.announcedName != s.Name || !slices.Equal(l.announcedRoutes, st.Routes)) {
		if l.stopAnnouncement != nil {
			l.stopAnnouncement()
		}
		ctx, cancel := context.WithCancel(l.host.ctx)
		done := make(chan struct{})
		go func() { defer close(done); l.announce(ctx, s.Name, bound) }()
		l.stopAnnouncement = func() { cancel(); <-done }
		l.announcedName, l.announcedRoutes = s.Name, st.Routes
	}
	return st.withConfig(lanPorts{Port: bound.Port, TerminalPort: l.listener.terminalPort})
}

func addresses(bound *net.TCPAddr) []routeStatus {
	if !bound.IP.IsUnspecified() {
		return []routeStatus{{Address: bound.String()}}
	}
	result := []routeStatus{}
	ifaces, _ := net.Interfaces()
	for _, i := range ifaces {
		if i.Flags&net.FlagUp == 0 || i.Flags&net.FlagLoopback != 0 {
			continue
		}
		addrs, _ := i.Addrs()
		for _, a := range addrs {
			ip, _, err := net.ParseCIDR(a.String())
			addr, _ := netip.AddrFromSlice(ip)
			if err == nil && ip.IsGlobalUnicast() && !tsaddr.IsTailscaleIP(addr.Unmap()) {
				result = append(result, routeStatus{Address: net.JoinHostPort(ip.String(), strconv.Itoa(bound.Port)), Interface: i.Name})
			}
		}
	}
	return result
}
