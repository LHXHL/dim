package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"maps"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"runtime"
	"slices"
	"syscall"
	"time"

	"github.com/arcships/rutis-network/link/rcp"
	"github.com/arcships/rutis/go/rutis"
	"github.com/arcships/rutis/go/rutis/advanced"
	"golang.org/x/term"
)

func sibling(name string) string {
	path, err := os.Executable()
	if err != nil {
		panic(err)
	}
	if runtime.GOOS == "windows" {
		name += ".exe"
	}
	return filepath.Join(filepath.Dir(path), name)
}
func main() {
	ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer cancel()
	var err error
	if mobileRemoteOnly {
		err = advanced.ServeArgs(os.Args[1:], mobileRemoteRow)
	} else {
		err = run(ctx, os.Args[1:])
	}
	if err != nil {
		if exit, ok := err.(*exec.ExitError); ok && exit.ExitCode() > 0 {
			os.Exit(exit.ExitCode())
		}
		fmt.Fprintln(os.Stderr, err)
		if errors.Is(err, errPinMismatch) {
			fmt.Fprintln(os.Stderr, "The computer has a different identity. If you replaced it, use share forget with its saved address, then pair again.")
		}
		os.Exit(1)
	}
}
func run(ctx context.Context, args []string) error {
	if len(args) > 0 && args[0] != "--home" {
		plugins := []*rutis.Definition{rcp.Plugin(nil), rcpMonitorRow, rcpSessionRow, terminalSessionRow, terminalDrainRow}
		for _, id := range slices.Sorted(maps.Keys(sharingMethods)) {
			for _, plugin := range sharingMethods[id].plugins {
				if !slices.Contains(plugins, plugin) {
					plugins = append(plugins, plugin)
				}
			}
		}
		return advanced.ServeArgs(args, plugins...)
	}
	if len(args) < 3 {
		return errors.New("usage: dim-sharing --home DIR status|enable|disable|rename NAME|pair-code|peers|revoke ID|reset|forget TARGET|tailscale allow|backend VALUE|discover|connect ADDRESS [--pair] [--no-remember] [-- CLI_ARGS...]")
	}
	dir, err := filepath.Abs(filepath.Join(args[1], "sharing"))
	if err != nil {
		return err
	}
	op := args[2]
	rest := args[3:]
	if err := os.MkdirAll(filepath.Dir(dir), 0700); err != nil {
		return err
	}
	if err := mkdirPrivate(dir); errors.Is(err, os.ErrExist) {
		if err := secureDirectory(dir); err != nil {
			return err
		}
	} else if err != nil {
		return err
	}
	switch op {
	case "account-connect":
		if len(rest) == 0 || rest[0] == "" || len(rest) > 1 && rest[1] != "--" {
			return errors.New("use share account connect SELECTOR [-- CLI_ARGS...]")
		}
		reply, err := savedController(ctx, dir, "paired-computers", "", "", "")
		if err != nil {
			return err
		}
		for _, d := range reply.devices {
			if accountSelector(d.Routes[0].Endpoint, d.Identity) == rest[0] {
				args := []string{"--home", filepath.Dir(filepath.Dir(dir))}
				if len(rest) > 1 {
					args = append(args, rest[2:]...)
				}
				return connectAccount(ctx, dir, d.Routes[0].Endpoint, d.Identity, args, nil)
			}
		}
		return errors.New("use the current computer selector from share account computers")
	case "account-host":
		limited, stop := context.WithTimeout(ctx, 30*time.Second)
		defer stop()
		view, err := hostSession(limited, dir, rest, nil, nil, readHostLogin)
		if err != nil {
			return err
		}
		return json.NewEncoder(os.Stdout).Encode(view)
	case "account-client", "account-control":
		if len(rest) != 0 || term.IsTerminal(int(os.Stdin.Fd())) || term.IsTerminal(int(os.Stdout.Fd())) {
			return errors.New("account operations require a local request and reply pipe")
		}
		if op == "account-control" {
			limited, stop := context.WithTimeout(ctx, 30*time.Second)
			defer stop()
			return accountControl(limited, dir, os.Stdin, os.Stdout)
		}
		limited, stop := context.WithTimeout(ctx, 3*time.Minute)
		defer stop()
		return controllerSession(limited, dir, os.Stdin, os.Stdout)
	case "serve":
		if len(rest) != 1 {
			return errors.New("missing App Server endpoint")
		}
		parent := ctx
		ctx, stop := context.WithCancel(context.WithoutCancel(parent))
		defer stop()
		go func() {
			_, _ = io.Copy(io.Discard, os.Stdin)
			draining.Store(true)
			stop()
		}()
		go func() {
			<-parent.Done()
			draining.Store(true)
			stop()
		}()
		return sharing(ctx, dir, rest[0])
	case "known", "discover":
		picker := false
		includeAccount := op == "discover"
		for _, arg := range rest {
			switch arg {
			case "--picker":
				picker = true
			case "--with-account":
				includeAccount = true
			}
		}
		return listDevices(ctx, dir, op == "discover", picker, includeAccount)
	case "forget":
		if len(rest) != 1 || rest[0] == "" {
			return errors.New("use share forget TARGET with a remembered address or computer name")
		}
		return forget(dir, rest[0])
	case "tunnel":
		if len(rest) != 1 {
			return errors.New("tunnel needs an address")
		}
		return tunnel(ctx, dir, rest[0])
	case "connect":
		if len(rest) == 0 {
			return errors.New("connect needs an address")
		}
		address := rest[0]
		args := rest[1:]
		remember, fresh := true, false
		pick := false
	flags:
		for len(args) > 0 {
			switch args[0] {
			case "--pick-sessions":
				pick = true
			case "--pair":
				fresh = true
			case "--no-remember":
				remember = false
			case "--":
				args = args[1:]
				break flags
			default:
				return errors.New("put native CLI arguments after --")
			}
			args = args[1:]
		}
		if pick {
			os.Setenv("DIMCODE_TERMINAL_PICK", "1")
		}
		return connect(ctx, dir, address, remember, fresh, append([]string{"--home", filepath.Dir(filepath.Dir(dir))}, args...), nil)
	case "peers":
		if len(rest) != 0 {
			return errors.New("use share peers")
		}
		peers, err := listPairedPeers(dir)
		if err != nil {
			return err
		}
		return json.NewEncoder(os.Stdout).Encode(peers)
	case "revoke":
		if len(rest) != 1 || rest[0] == "" {
			return errors.New("use share revoke ID")
		}
		result, err := revokePairedPeer(dir, rest[0])
		if err != nil {
			return err
		}
		return json.NewEncoder(os.Stdout).Encode(result)
	case "pair-code":
		if len(rest) != 0 {
			return errors.New("use share pair-code")
		}
		code, err := issuePairingCode(dir)
		if err != nil {
			return err
		}
		return json.NewEncoder(os.Stdout).Encode(code)
	case "status", "enable", "disable", "rename", "reset", "tailscale", "method":
		var s settings
		var err error
		if op == "status" {
			s, err = readSettings(dir)
		} else if op == "method" {
			if len(rest) != 2 || (rest[1] != "on" && rest[1] != "off") {
				return errors.New("use share method METHOD on|off")
			}
			s, err = mutate(dir, "method-"+rest[1], rest[0])
		} else if op == "tailscale" {
			if len(rest) != 2 || (rest[0] != "allow" && rest[0] != "backend") {
				return errors.New("use share tailscale allow NODE|tag:TAG or share tailscale backend system|HOSTNAME")
			}
			s, err = mutate(dir, "tailscale-"+rest[0], rest[1])
		} else {
			name := ""
			if op == "rename" {
				if len(rest) != 1 {
					return errors.New("rename needs a computer name")
				}
				name = rest[0]
			}
			s, err = mutate(dir, op, name)
		}
		if err != nil {
			return err
		}
		st, err := localStatus(dir, s, op != "status")
		if err != nil {
			return err
		}
		return json.NewEncoder(os.Stdout).Encode(st)
	default:
		return fmt.Errorf("unknown sharing operation %q", op)
	}
}
