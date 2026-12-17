package main

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"io"
	"os/exec"
	"slices"
	"sync"
	"time"
)

const mobileBackendVersion = 4
const mobileBindingFeature = "session.submit.authorization.binding"

type mobileBackend struct {
	conn          io.ReadWriteCloser
	frames        *bufio.Scanner
	instanceID    string
	legacy        bool
	mobileRead    bool
	modelQuery    bool
	features      []string
	mobileInput   bool
	iosInput      bool
	authorization *v4ExecutionAuthorization
}

type mobileBackendPipe struct {
	io.ReadCloser
	io.WriteCloser
	cmd    *exec.Cmd
	cancel context.CancelFunc
	once   sync.Once
}

func (p *mobileBackendPipe) Close() error {
	p.once.Do(func() {
		p.cancel()
		p.WriteCloser.Close()
		p.ReadCloser.Close()
		_ = p.cmd.Wait()
	})
	return nil
}

func mobileBackendDialer(lifetime context.Context, endpoint string) func(context.Context) (io.ReadWriteCloser, error) {
	return func(ctx context.Context) (io.ReadWriteCloser, error) {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		run, cancel := context.WithCancel(lifetime)
		cmd := exec.CommandContext(run, sibling("dim-terminal-transport"), "mobile-app-server", endpoint)
		input, err := cmd.StdinPipe()
		if err != nil {
			cancel()
			return nil, err
		}
		output, err := cmd.StdoutPipe()
		if err != nil {
			cancel()
			input.Close()
			return nil, err
		}
		cmd.Cancel = input.Close
		cmd.WaitDelay = time.Second
		if err := cmd.Start(); err != nil {
			cancel()
			input.Close()
			output.Close()
			return nil, err
		}
		return &mobileBackendPipe{ReadCloser: output, WriteCloser: input, cmd: cmd, cancel: cancel}, nil
	}
}

func openMobileBackend(ctx context.Context, dial func(context.Context) (io.ReadWriteCloser, error), authorization *v4ExecutionAuthorization) (*mobileBackend, error) {
	probe, err := dialMobileBackend(ctx, dial, nil)
	if err != nil || authorization == nil {
		return probe, err
	}
	if probe.legacy {
		probe.authorization = authorization
		probe.iosInput = !authorization.ReadOnly && slices.Contains(probe.features, legacyStoreSubmit)
		if !slices.Contains(probe.features, legacyStoreAttachments) {
			probe.features = slices.DeleteFunc(probe.features, func(name string) bool { return name == mobileNativeUploadMethod })
		}
		return probe, nil
	}
	probe.conn.Close()
	if !slices.Contains(probe.features, mobileBindingFeature) {
		return nil, errIOSMobilePolicy
	}
	bound, err := dialMobileBackend(ctx, dial, authorization)
	if err != nil {
		return nil, err
	}
	if bound.instanceID != probe.instanceID {
		bound.conn.Close()
		return nil, errIOSMobilePolicy
	}
	return bound, nil
}

func dialMobileBackend(ctx context.Context, dial func(context.Context) (io.ReadWriteCloser, error), authorization *v4ExecutionAuthorization) (*mobileBackend, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	conn, err := dial(ctx)
	if err != nil {
		return nil, err
	}
	stop := context.AfterFunc(ctx, func() { conn.Close() })
	ready := false
	defer func() {
		stop()
		if !ready {
			conn.Close()
		}
	}()
	var hello struct {
		Version string `json:"jsonrpc"`
		ID      int    `json:"id"`
		Method  string `json:"method"`
		Params  struct {
			Version       int                       `json:"protocolVersion"`
			ClientKind    string                    `json:"clientKind"`
			ClientName    string                    `json:"clientName"`
			Features      []string                  `json:"features"`
			Authorization *v4ExecutionAuthorization `json:"submissionAuthorization,omitempty"`
		} `json:"params"`
	}
	hello.Version, hello.ID, hello.Method = "2.0", 1, "hello"
	hello.Params.Version, hello.Params.ClientKind, hello.Params.ClientName = mobileBackendVersion, "other", "DimRemote"
	hello.Params.Authorization = authorization
	hello.Params.Features = []string{
		"session.history.display.portable", mobileHistoryForwardFeature, mobileForkResolve,
		"session.attach.approvalReplay", "session.attach.questions",
		"session.model.update.expectedModel", mobileBindingFeature, mobileAuthorizedSubmitFeature,
	}
	if err := json.NewEncoder(conn).Encode(hello); err != nil {
		return nil, err
	}
	reader := bufio.NewScanner(conn)
	reader.Buffer(make([]byte, 4<<10), mobileFrameLimit)
	if !reader.Scan() {
		return nil, errors.New("App Server hello did not reply")
	}
	var reply struct {
		Version string          `json:"jsonrpc"`
		ID      int             `json:"id"`
		Error   json.RawMessage `json:"error"`
		Result  struct {
			Version    int      `json:"protocolVersion"`
			InstanceID string   `json:"instanceId"`
			Features   []string `json:"features"`
		} `json:"result"`
	}
	if err := json.Unmarshal(reader.Bytes(), &reply); err != nil || reply.Version != "2.0" || reply.ID != hello.ID || len(reply.Error) != 0 || reply.Result.Version != mobileBackendVersion || reply.Result.InstanceID == "" {
		return nil, errors.New("backend did not confirm an App Server v4 connection")
	}
	features := reply.Result.Features
	if authorization != nil && (!slices.Contains(features, mobileBindingFeature) ||
		authorization.ReadOnly && slices.Contains(features, mobileAuthorizedSubmitFeature)) {
		return nil, errIOSMobilePolicy
	}
	legacy := slices.Contains(features, legacyHistory) &&
		!slices.Contains(features, "session.history.display.portable") &&
		!slices.Contains(features, mobileBindingFeature) &&
		!slices.Contains(features, mobileAuthorizedSubmitFeature)
	if legacy {
		translateLegacyFeatures(features)
	}
	if !stop() {
		return nil, ctx.Err()
	}
	ready = true
	canRead := mobileBackendCanRead(features)
	return &mobileBackend{
		conn: conn, frames: reader, instanceID: reply.Result.InstanceID,
		legacy: legacy, mobileRead: canRead,
		modelQuery: slices.Contains(features, mobileModelQuery),
		mobileInput: canRead && slices.Contains(features, "session.create") &&
			slices.Contains(features, "session.submit") && slices.Contains(features, "session.input_lookup"),
		features:      features,
		authorization: authorization,
		iosInput:      authorization != nil && slices.Contains(features, mobileAuthorizedSubmitFeature),
	}, nil
}

func mobileBackendCanRead(features []string) bool {
	for _, feature := range []string{
		"session.history.display.portable", "session.catalog", "session.catalog.sessionIds",
		"session.workspace.summaries", "session.attach.expectedCwd",
	} {
		if !slices.Contains(features, feature) {
			return false
		}
	}
	return true
}

// readFrames starts before the candidate is published. EOF and invalid local
// frames are visible to admission even before the phone actor starts.
func (b *mobileBackend) readFrames(ctx context.Context) (<-chan mobileBackendMessage, <-chan struct{}) {
	frames := make(chan mobileBackendMessage, 1)
	closed := make(chan struct{})
	go func() {
		defer close(frames)
		defer close(closed)
		for b.frames.Scan() {
			var frame mobileBackendMessage
			if err := json.Unmarshal(b.frames.Bytes(), &frame); err != nil || frame.Version != "2.0" {
				return
			}
			select {
			case frames <- frame:
			case <-ctx.Done():
				return
			}
		}
	}()
	return frames, closed
}
