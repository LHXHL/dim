package main

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"

	"github.com/arcships/rutis-network/link/rcp"
	"github.com/arcships/rutis-network/link/tcp"
	"github.com/arcships/rutis/go/rutis"
)

type rcpTerminalConfig struct {
	Role             string `json:"role"`
	WorkingDirectory string `json:"workingDirectory,omitempty"`
	AccountDir       string `json:"accountDir"`
	ComputerID       string `json:"computerId,omitempty"`
	Generation       string `json:"generation,omitempty"`
	Identity         string `json:"identity,omitempty"`
	TicketFile       string `json:"ticketFile,omitempty"`
	Endpoint         string `json:"endpoint"`
	Ready            string `json:"ready,omitempty"`
}

type rcpSessions struct {
	terminal   terminalSessions
	ticketFile string
}
type accountCredentials struct{ cfg rcpTerminalConfig }

var rcpSessionRow = rutis.Define(rutis.Plugin[rcpTerminalConfig]{
	Name:     "dim-rcp-sessions",
	Provides: rutis.Provides{"rutis/sessions": rutis.MethodsOf[*rcpSessions](), "accountCredentials": rutis.MethodsOf[*accountCredentials]()},
	Apply: func(row *rutis.Ctx, cfg rcpTerminalConfig) error {
		t := terminalSessionConfig{Link: "rcp", Endpoint: cfg.Endpoint, Ready: cfg.Ready}
		if t.Endpoint == "" || cfg.AccountDir == "" {
			return errors.New("missing local RCP session endpoint")
		}
		switch {
		case cfg.Role == "daemon" && cfg.Ready == "":
			t.SettingsDir = cfg.AccountDir
			t.WorkingDirectory = cfg.WorkingDirectory
			if t.WorkingDirectory == "" {
				return errors.New("missing shared working directory")
			}
		case cfg.Role == "client" && cfg.Ready != "":
		default:
			return errors.New("invalid RCP terminal role")
		}
		row.Provide("accountCredentials", &accountCredentials{cfg})
		row.Provide("rutis/sessions", &rcpSessions{terminalSessions{row: row, config: t}, cfg.TicketFile})
		return nil
	},
})

func (s *rcpSessions) Open(ctx context.Context, far tcp.Far, options struct {
	MaxMessage int `json:"maxMessage"`
}) (tcp.Near, error) {
	if options.MaxMessage <= 0 {
		return tcp.Near{}, errors.New("missing negotiated RCP message limit")
	}
	if s.ticketFile == "" {
		return s.terminal.open(far, min(options.MaxMessage, maxFrame), true)
	}
	var near tcp.Near
	var ticket accountTicket
	if err := load(s.ticketFile, &ticket); err != nil {
		return near, err
	}
	err := hostTicket(ctx, s.terminal.config.SettingsDir, ticket, func(rcp.Credentials) error {
		var err error
		near, err = s.terminal.open(far, min(options.MaxMessage, maxFrame), true)
		if err != nil {
			return err
		}
		if err = os.WriteFile(filepath.Join(filepath.Dir(s.ticketFile), "attached"), nil, 0600); err != nil {
			near.End(s.terminal.row, tcp.CloseReason{Kind: "done"})
		}
		return err
	})
	return near, err
}

func (c *accountCredentials) Acquire(ctx context.Context, _ string) (rcp.Credentials, error) {
	cfg := c.cfg
	var empty rcp.Credentials
	if cfg.Role == "daemon" {
		var ticket accountTicket
		if err := load(cfg.TicketFile, &ticket); err != nil {
			return empty, err
		}
		err := hostTicket(ctx, cfg.AccountDir, ticket, func(grant rcp.Credentials) error { empty = grant; return nil })
		if err != nil {
			return empty, providerError(err)
		}
		return empty, nil
	}
	reply, err := savedController(ctx, cfg.AccountDir, "client-credential", cfg.ComputerID, cfg.Generation, cfg.Identity)
	if err != nil {
		return empty, providerError(err)
	}
	return *reply.Credential, nil
}

func providerError(err error) error {
	if temporaryAccountError(err) {
		return rcp.ErrProviderUnavailable
	}
	return errors.New("device authorization refused")
}

func hostTicket(ctx context.Context, dir string, ticket accountTicket, deliver func(rcp.Credentials) error) error {
	op := accountOperation{ComputerID: ticket.ComputerID, AuthorizedClientID: ticket.AuthorizedClientID, Generation: ticket.Generation, Ticket: &ticket}
	_, err := hostSession(ctx, dir, []string{"host-credential"}, &op, deliver, readHostLogin)
	return err
}

func savedController(ctx context.Context, dir, action, id, generation, identity string) (controllerReply, error) {
	st, err := storedController(dir)
	if err != nil {
		return controllerReply{}, err
	}
	current := func() (accountPrincipal, error) {
		login, err := readHostLogin(ctx, dir, delegationRequest{})
		if err != nil {
			return accountPrincipal{}, err
		}
		if !sameController(login, st.Account) {
			return accountPrincipal{}, errors.New("the signed-in Dim account changed")
		}
		return st.Account, nil
	}
	setup := controllerSetup{Operation: action, ComputerID: id, Generation: generation, Identity: identity, Manager: st.Manager, ClientID: st.ClientID, Scopes: st.Scopes}
	return controllerOperation(ctx, dir, setup, current, nil)
}

func sameController(login hostLogin, a accountPrincipal) bool {
	return login.Owner == fmt.Sprintf("%s/%d", a.Epoch, a.Generation) && login.Issuer == a.Issuer && login.Subject == a.Subject
}
