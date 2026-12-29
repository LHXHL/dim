package main

import (
	"bufio"
	"context"
	"crypto/rand"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"maps"
	"net/netip"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"time"

	"golang.org/x/term"
)

func readPairingCode() (string, error) {
	fmt.Fprint(os.Stderr, "Pairing code: ")
	if term.IsTerminal(int(os.Stdin.Fd())) {
		bytes, err := term.ReadPassword(int(os.Stdin.Fd()))
		fmt.Fprintln(os.Stderr)
		return string(bytes), err
	}
	var input strings.Builder
	var byteIn [1]byte
	for input.Len() <= 128 {
		_, err := io.ReadFull(os.Stdin, byteIn[:])
		if errors.Is(err, io.EOF) || byteIn[0] == '\n' {
			break
		}
		if err != nil {
			return "", err
		}
		input.WriteByte(byteIn[0])
	}
	return input.String(), nil
}

const connectTimeout = 22 * time.Second

var errPairingRequired = errors.New("Enter the pairing code shown on the other computer")

type tunnelRequest struct {
	Identity        string `json:"identity,omitempty"`
	Code            string `json:"code"`
	Remember        bool   `json:"remember"`
	StructuredError bool   `json:"structuredError,omitempty"`
}
type tunnelReady struct {
	targetInfo
	Endpoint string `json:"endpoint"`
	Identity string `json:"identity"`
	Address  string `json:"address"`
}

func tunnel(ctx context.Context, dir, address string) error {
	input := bufio.NewReader(os.Stdin)
	line, err := input.ReadString('\n')
	if err != nil {
		return err
	}
	var request tunnelRequest
	if err := json.Unmarshal([]byte(line), &request); err != nil {
		return err
	}
	ctx, stop := context.WithCancel(ctx)
	defer stop()
	go func() { _, _ = io.Copy(io.Discard, input); stop() }()
	err = connect(ctx, dir, address, request.Remember, request.Code != "", nil, &request)
	if errors.Is(err, errPairingRequired) || errors.Is(err, errCredential) || errors.Is(err, errPairingCode) {
		if errors.Is(err, errCredential) {
			err = errCredential
		} else if errors.Is(err, errPairingCode) {
			err = errPairingCode
		}
		return json.NewEncoder(os.Stdout).Encode(struct {
			Pairing string `json:"pairing"`
		}{err.Error()})
	}
	if err != nil && request.StructuredError {
		return json.NewEncoder(os.Stdout).Encode(struct {
			Error  string `json:"error"`
			Reason string `json:"reason,omitempty"`
		}{Error: err.Error(), Reason: tunnelErrorReason(err)})
	}
	return err
}
func connect(ctx context.Context, dir, address string, rememberDevice, fresh bool, args []string, request *tunnelRequest) error {
	if id, ok := strings.CutPrefix(address, "rcp://"); ok {
		pin := ""
		if request != nil {
			pin = request.Identity
		}
		return connectAccount(ctx, dir, id, pin, args, request)
	}
	known, err := readKnown(dir)
	if err != nil {
		return err
	}
	st, err := readSettings(dir)
	if err != nil {
		return err
	}
	devices := savedDevices(known)
	selectedPin := ""
	if request != nil {
		selectedPin = request.Identity
	}
	kind, host, qualified := strings.Cut(address, "://")
	if !qualified {
		kind, host = "lan", address
	}
	ip, ipErr := netip.ParseAddr(strings.Trim(host, "[]"))
	if ipErr == nil && selectedPin == "" {
		found, err := availableDevices(ctx, dir, st, devices, true)
		if err != nil {
			return err
		}
		devices = found.Devices
	}
	confirmed, routes, err := resolveTarget(address, devices, selectedPin)
	if err != nil {
		return err
	}
	manualLAN := len(routes) == 0 && kind == "lan" && ipErr == nil && selectedPin == ""
	if len(routes) == 0 {
		driver, ok := sharingMethods[kind]
		if !ok || host == "" {
			return errors.New("unknown connection method or empty address")
		}
		endpoint, err := driver.endpoint(host)
		if err != nil {
			return err
		}
		routes = []route{{kind, endpoint}}
	}
	if selectedPin != "" {
		if confirmed != "" && confirmed != selectedPin {
			return errors.New("the selected computer identity changed; reopen Computers")
		}
		confirmed = selectedPin
	}
	tmp, endpoint, err := tunnelEndpoint()
	if err != nil {
		return err
	}
	defer os.RemoveAll(tmp)
	routes = slices.DeleteFunc(slices.Clone(routes), func(r route) bool { return !r.supported() })
	if len(routes) == 0 {
		return errors.New("no available connection method for this computer")
	}
	cfg := terminalSessionConfig{Endpoint: endpoint, ClientDir: dir, clientOptions: st.methodOptions}
	var pair devicePairing
	var link *linkHost
	var info targetInfo
	var selected route
	deadline := time.Now().Add(connectTimeout)
	if !fresh && known.Devices[confirmed].Credential.Pin != nil {
		pair = known.Devices[confirmed].devicePairing
		link, info, selected, err = dialRoutes(ctx, deadline, tmp, routes, cfg, &pair)
	} else if !fresh && confirmed == "" {
		pins := slices.Sorted(maps.Keys(known.Devices))
		for index, pin := range pins {
			computer := known.Devices[pin]
			if !slices.ContainsFunc(computer.Routes, route.supported) {
				continue
			}
			pair = computer.devicePairing
			pinDeadline := time.Now().Add(time.Until(deadline) / time.Duration(len(pins)-index))
			link, info, selected, err = dialRoutes(ctx, pinDeadline, tmp, routes, cfg, &pair)
			if err == nil || !errors.Is(err, errPinMismatch) {
				break
			}
		}
		var unreachable unreachableLAN
		defaultUnavailable := manualLAN && ctx.Err() == nil && (errors.As(err, &unreachable) || errors.Is(err, context.DeadlineExceeded))
		if errors.Is(err, errPinMismatch) || defaultUnavailable {
			err = nil
		}
	}
	if err != nil {
		if request == nil && errors.Is(err, errCredential) {
			return fmt.Errorf("reconnect with --pair and a new pairing code: %w", err)
		}
		return err
	}
	if link == nil {
		var entered string
		if request != nil {
			entered = request.Code
			if entered == "" {
				return errPairingRequired
			}
		} else {
			entered, err = readPairingCode()
			if err != nil {
				return err
			}
		}
		code, port, err := parsePairingCode(entered)
		if err != nil {
			return err
		}
		if manualLAN && port != 0 {
			routes[0].Endpoint = netip.AddrPortFrom(ip, port).String()
		}
		input := &pairInput{Code: code, DeviceName: st.Name}
		if confirmed != "" {
			input.Expected, err = encoding.DecodeString(confirmed)
			if err != nil || len(input.Expected) != pinSize {
				return errors.New("invalid selected computer identity")
			}
		}
		pair = devicePairing{Input: input}
		link, info, selected, err = dialRoutes(ctx, time.Now().Add(connectTimeout), tmp, routes, cfg, &pair)
		if err != nil {
			return err
		}
	}
	defer link.close()
	if info.Link != "" && info.Link != selected.Type {
		return errors.New("shared computer reported a different link kind")
	}
	info.Link = selected.Type
	endpoint = link.endpoint
	if rememberDevice {
		if err = known.remember(dir, selected, info.Name, pair); err != nil {
			return err
		}
	}
	address = selected.address()
	id := encoding.EncodeToString(pair.Credential.Pin)
	return useTunnel(ctx, link, tunnelReady{info, endpoint, id, address}, args, request)
}

func tunnelEndpoint() (string, string, error) {
	tmp := filepath.Join(os.TempDir(), "dim-link-"+rand.Text()[:12])
	if err := mkdirPrivate(tmp); err != nil {
		return "", "", err
	}
	endpoint := filepath.Join(tmp, "rpc.sock")
	if runtime.GOOS == "windows" {
		suffix, err := randomBytes(24)
		if err != nil {
			os.RemoveAll(tmp)
			return "", "", err
		}
		endpoint = `\\.\pipe\dim-link-` + encoding.EncodeToString(suffix)
	}
	return tmp, endpoint, nil
}
func useTunnel(ctx context.Context, link *linkHost, ready tunnelReady, args []string, request *tunnelRequest) error {
	if request != nil {
		if err := json.NewEncoder(os.Stdout).Encode(ready); err != nil {
			return err
		}
		select {
		case <-ctx.Done():
			return nil
		case <-link.done:
			return link.err
		}
	}
	cmd := exec.CommandContext(ctx, sibling("dimcode"), args...)
	cmd.Env = append(os.Environ(), "DIMCODE_TERMINAL_PROXY="+ready.Endpoint, "DIMCODE_TERMINAL_WORKSPACE="+ready.WorkingDirectory, "DIMCODE_TERMINAL_NAME="+ready.Name, "DIMCODE_TERMINAL_ID="+ready.Identity, "DIMCODE_TERMINAL_ADDRESS="+ready.Address)
	cmd.Stdin, cmd.Stdout, cmd.Stderr = os.Stdin, os.Stdout, os.Stderr
	return cmd.Run()
}

func dialRoutes(ctx context.Context, deadline time.Time, dir string, routes []route, cfg terminalSessionConfig, pair *devicePairing) (*linkHost, targetInfo, route, error) {
	var failures []error
	for index, address := range routes {
		if ctx.Err() != nil {
			return nil, targetInfo{}, route{}, ctx.Err()
		}
		attempt, cancel := context.WithTimeout(ctx, time.Until(deadline)/time.Duration(len(routes)-index))
		candidate := cfg
		candidate.Link = address.Type
		if runtime.GOOS == "windows" {
			candidate.Endpoint += "-" + strconv.Itoa(index)
		} else {
			candidate.Endpoint = filepath.Join(dir, strconv.Itoa(index)+".sock")
		}
		dial := sharingMethods[address.Type].dial
		link, info, err := dial(ctx, attempt, dir, address.Endpoint, candidate, pair)
		cancel()
		if err == nil {
			return link, info, address, nil
		}
		var refusal admissionRefusal
		if errors.As(err, &refusal) {
			return nil, targetInfo{}, route{}, err
		}
		failures = append(failures, err)
	}
	return nil, targetInfo{}, route{}, errors.Join(failures...)
}
