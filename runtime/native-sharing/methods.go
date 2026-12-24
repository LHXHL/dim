package main

import (
	"context"
	"encoding/json"

	"github.com/arcships/rutis/go/rutis"
)

type sharingMethod struct {
	listen   func(listenerHost) methodListener
	host     func(string) string
	endpoint func(string) (string, error)
	dial     func(context.Context, context.Context, string, string, terminalSessionConfig, *devicePairing) (*linkHost, targetInfo, error)
	discover func(context.Context, string, settings, bool) (string, []device, error)
	plugins  []*rutis.Definition
}

var sharingMethods = map[string]sharingMethod{}

type listenerHost struct {
	ctx                           context.Context
	id, dir, runtimeDir, endpoint string
	changed                       func()
}

type methodListener interface {
	refresh(settings) linkTypeStatus
	close()
}

type status struct {
	LANEnabled     bool             `json:"lanEnabled"`
	TailnetEnabled bool             `json:"tailnetEnabled"`
	TailnetConfig  tailnetSettings  `json:"tailnetConfig"`
	Name           string           `json:"name"`
	Enabled        bool             `json:"enabled"`
	Addresses      []string         `json:"addresses"`
	Revision       uint64           `json:"revision"`
	Error          string           `json:"error,omitempty"`
	Types          []linkTypeStatus `json:"types"`
}

type linkTypeStatus struct {
	Config json.RawMessage `json:"config,omitempty"`
	ID     string          `json:"id"`
	State  string          `json:"state"`
	Routes []string        `json:"routes"`
	Error  string          `json:"error,omitempty"`
}

func (s linkTypeStatus) withConfig(config any) linkTypeStatus {
	wire, err := json.Marshal(config)
	if err != nil {
		return linkTypeStatus{ID: s.ID, State: "unavailable", Routes: []string{}, Error: err.Error()}
	}
	s.Config = wire
	return s
}

func (s *status) projectRoutes() {
	ready := false
	for _, row := range s.Types {
		if row.ID == "lan" {
			s.Addresses = row.Routes
			s.Error = row.Error
		}
		ready = ready || row.State == "ready"
	}
	if ready {
		s.Error = ""
	}
}
