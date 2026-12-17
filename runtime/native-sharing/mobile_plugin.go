package main

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"slices"
	"sync"
	"time"

	"github.com/arcships/rutis/go/rutis"
	"github.com/google/uuid"
)

type mobilePluginConfig struct {
	Directory string `json:"directory"`
	Endpoint  string `json:"endpoint"`
}

type mobileAdmissionRequest struct {
	AdmissionID string `json:"admissionId"`
	Write       bool   `json:"write"`
}

type mobileAdmissionReply struct {
	Eligibility *accountIOSEligibility `json:"eligibility"`
}

type mobileAdmissionService struct {
	Check func(context.Context, mobileAdmissionRequest) (mobileAdmissionReply, error)
}

type mobileSource string

const (
	ordinarySource   mobileSource = "ordinary"
	restrictedSource mobileSource = "restricted"
)

type mobilePluginOpen struct {
	AdmissionID string       `json:"admissionId"`
	AccountID   string       `json:"accountId"`
	ComputerID  string       `json:"computerId"`
	DeviceID    string       `json:"deviceId"`
	GrantID     string       `json:"grantId"`
	Source      mobileSource `json:"source"`
	Generation  string       `json:"generation"`
	Input       bool         `json:"input"`
	Controls    []string     `json:"controls,omitempty"`
}

type mobilePluginConnectionID struct {
	ID string `json:"connectionId"`
}

type mobilePluginOpened struct {
	mobilePluginConnectionID
	Ping mobilePing `json:"ping"`
}

type mobilePluginFrame struct {
	mobilePluginConnectionID
	Frame json.RawMessage `json:"frame"`
}

type mobilePluginNext struct {
	Frame json.RawMessage `json:"frame,omitempty"`
	Ended bool            `json:"ended,omitempty"`
}

type mobilePluginConnection struct {
	ctx    context.Context
	cancel context.CancelFunc
	input  chan mobileRequest
	output chan json.RawMessage
	done   chan struct{}
}

type mobilePlugin struct {
	ctx       context.Context
	cancel    context.CancelFunc
	dir       string
	dial      func(context.Context) (io.ReadWriteCloser, error)
	admission mobileAdmissionService
	mu        sync.Mutex
	active    map[string]*mobilePluginConnection
	work      sync.WaitGroup
	reclaim   sync.Once
}

var errMobilePluginClosed = errors.New("mobile connection is closed")

var mobileRemoteRow = rutis.Define(rutis.Plugin[mobilePluginConfig]{
	Name:     "dim-mobile-remote",
	Inject:   []string{"mobileAdmission"},
	Provides: rutis.Provides{"mobileRemote": rutis.MethodsOf[*mobilePlugin]()},
	Apply: func(row *rutis.Ctx, cfg mobilePluginConfig) error {
		var admission mobileAdmissionService
		if err := row.Use("mobileAdmission", &admission); err != nil {
			return err
		}
		if cfg.Directory == "" || cfg.Endpoint == "" {
			return errors.New("mobile sharing directory and backend are required")
		}
		ctx, cancel := context.WithCancel(context.Background())
		plugin := &mobilePlugin{
			ctx: ctx, cancel: cancel, admission: admission, dir: cfg.Directory,
			dial: mobileBackendDialer(ctx, cfg.Endpoint), active: make(map[string]*mobilePluginConnection),
		}
		row.Effect(plugin.shutdown)
		row.Provide("mobileRemote", plugin)
		return nil
	},
})

func (p *mobilePlugin) Open(ctx context.Context, request mobilePluginOpen) (mobilePluginOpened, error) {
	var opened mobilePluginOpened
	if request.AdmissionID == "" || request.AccountID == "" || request.ComputerID == "" ||
		request.DeviceID == "" || request.GrantID == "" || request.Generation == "" {
		return opened, errors.New("incomplete mobile admission")
	}
	check := func(ctx context.Context, write bool) (mobileAdmissionReply, error) {
		return p.admission.Check(ctx, mobileAdmissionRequest{request.AdmissionID, write})
	}
	approved, err := check(ctx, false)
	if err != nil {
		return opened, err
	}
	expected := ordinarySource
	if approved.Eligibility != nil {
		expected = restrictedSource
	}
	if request.Source != expected {
		return opened, errIOSMobilePolicy
	}
	backend, err := openMobileBackend(ctx, p.dial, approved.Eligibility.authorization())
	if err != nil {
		return opened, err
	}
	if approved.Eligibility != nil && (!backend.mobileRead || !backend.modelQuery) {
		_ = backend.conn.Close()
		return opened, errIOSMobilePolicy
	}
	wire, cancel := context.WithCancel(p.ctx)
	connection := &mobilePluginConnection{
		ctx: wire, cancel: cancel, input: make(chan mobileRequest, 16),
		output: make(chan json.RawMessage, 16), done: make(chan struct{}),
	}
	ticket := accountTicket{
		AccountID: request.AccountID, ComputerID: request.ComputerID,
		ClientDeviceID: request.DeviceID, AuthorizedClientID: request.GrantID, Generation: request.Generation,
	}
	if approved.Eligibility != nil {
		ticket.ClientPolicy = &approved.Eligibility.ClientPolicy
	}
	var input *mobileInputStore
	if request.Input && backend.mobileInput &&
		(approved.Eligibility == nil || (backend.iosInput && approved.Eligibility.ClientPolicy.Name == iosStorePolicy)) {
		store := newMobileInputStore(p.dir, ticket)
		input = &store
	}
	opened.ID = uuid.NewString()
	opened.Ping = mobileBusinessPing(backend.mobileRead, input != nil, approved.Eligibility != nil)
	var controls []string
	var historyTokens *mobileHistoryTokens
	if backend.mobileRead {
		controls = negotiateMobileControls(request.Controls, backend.features, ticket.ClientPolicy, input != nil)
		if slices.Contains(controls, mobileHistoryResumeCapability) {
			if key, err := loadMobileHistoryKey(ctx, p.dir); err == nil {
				tokens := newMobileHistoryTokens(key, ticket)
				historyTokens = &tokens
			} else {
				controls = slices.DeleteFunc(controls, func(control string) bool {
					return control == mobileHistoryResumeCapability
				})
			}
		}
		opened.Ping.Capabilities = append(opened.Ping.Capabilities, controls...)
	}
	p.mu.Lock()
	if p.ctx.Err() != nil || ctx.Err() != nil || len(p.active) >= maxAccountPeers*2 {
		p.mu.Unlock()
		cancel()
		_ = backend.conn.Close()
		return mobilePluginOpened{}, errors.New("mobile connection capacity is unavailable")
	}
	p.active[opened.ID] = connection
	if slices.Contains(controls, mobileAttachmentCapability) {
		p.reclaim.Do(func() {
			p.work.Add(1)
			go func() {
				defer p.work.Done()
				mobileAttachmentStore{dir: p.dir}.reclaimWhileServing(p.ctx)
			}()
		})
	}
	p.work.Add(1)
	p.mu.Unlock()
	go func() {
		defer p.work.Done()
		defer close(connection.done)
		defer func() {
			p.mu.Lock()
			delete(p.active, opened.ID)
			p.mu.Unlock()
		}()
		defer close(connection.output)
		defer cancel()
		defer backend.conn.Close()
		frames, _ := backend.readFrames(wire)
		business := mobileBusiness{
			reader: frames, writer: json.NewEncoder(backend.conn), closer: backend.conn, requestID: 1,
			legacy: backend.legacy, mobileRead: backend.mobileRead, modelQuery: backend.modelQuery, controls: controls,
			endpointID: "native-" + request.ComputerID, input: input, eligibility: approved.Eligibility,
			historyTokens: historyTokens,
			historyAuthorize: func(ctx context.Context) error {
				_, err := check(ctx, false)
				return err
			},
			inputAuthorize: func(ctx context.Context) error {
				_, err := check(ctx, true)
				return err
			},
		}
		business.directory.call = business.call
		business.directory.groupWorktrees = business.control(mobileWorktreeGroupCapability)
		business.directory.mergeCatalog = business.control(mobileCatalogMergeCapability)
		if business.control(mobileAttachmentCapability) {
			business.attachments = &mobileAttachmentStore{dir: p.dir}
			business.fileImport = backend.importFile(p.dial)
		}
		connection.run(&business, check)
	}()
	return opened, nil
}

func (c *mobilePluginConnection) run(business *mobileBusiness, check func(context.Context, bool) (mobileAdmissionReply, error)) {
	send := func(value any) error {
		frame, err := json.Marshal(value)
		if err != nil {
			return err
		}
		if len(frame) > mobileFrameLimit {
			return errors.New("mobile output frame exceeds the limit")
		}
		select {
		case <-c.ctx.Done():
			return errMobilePluginClosed
		case c.output <- frame:
			return nil
		default:
			return errors.New("mobile output queue is full")
		}
	}
	refresh := func() bool {
		ctx, cancel := context.WithTimeout(c.ctx, accountCheckTimeout)
		defer cancel()
		admitted, err := check(ctx, false)
		if err != nil || admitted.Eligibility == nil || admitted.Eligibility.Owner != business.eligibility.Owner ||
			admitted.Eligibility.ProviderID != business.eligibility.ProviderID || admitted.Eligibility.ClientPolicy != business.eligibility.ClientPolicy {
			return false
		}
		business.eligibility = admitted.Eligibility
		return true
	}
	var refreshAt <-chan time.Time
	if business.eligibility != nil {
		ticker := time.NewTicker(mobilePolicyRefresh)
		defer ticker.Stop()
		refreshAt = ticker.C
	}
	notices := func(notice mobileNotification) error { return send(notice) }
	for {
		select {
		case <-c.ctx.Done():
			return
		case <-refreshAt:
			if !refresh() {
				return
			}
		case frame, open := <-business.reader:
			if !open || frame.ID != nil || frame.Method == "" || business.bufferNotice(frame) != nil ||
				business.flushNotices(c.ctx, notices) != nil {
				return
			}
		case request := <-c.input:
			if business.eligibility != nil && !refresh() {
				return
			}
			if send(business.respond(c.ctx, request)) != nil || business.flushNotices(c.ctx, notices) != nil {
				return
			}
		}
	}
}

func (p *mobilePlugin) connection(id string) *mobilePluginConnection {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.active[id]
}

func (p *mobilePlugin) Receive(ctx context.Context, input mobilePluginFrame) error {
	c := p.connection(input.ID)
	if c == nil || c.ctx.Err() != nil {
		return errMobilePluginClosed
	}
	if len(input.Frame) > mobileFrameLimit {
		return errors.New("mobile input frame exceeds the limit")
	}
	request, err := parseMobileRequest(input.Frame)
	if err != nil {
		return err
	}
	select {
	case <-ctx.Done():
		return ctx.Err()
	case c.input <- request:
		return nil
	default:
		c.cancel()
		return errors.New("mobile input queue is full")
	}
}

func (p *mobilePlugin) Next(ctx context.Context, input mobilePluginConnectionID) (mobilePluginNext, error) {
	c := p.connection(input.ID)
	if c == nil {
		return mobilePluginNext{Ended: true}, nil
	}
	select {
	case <-ctx.Done():
		return mobilePluginNext{}, ctx.Err()
	case frame, open := <-c.output:
		if !open {
			return mobilePluginNext{Ended: true}, nil
		}
		return mobilePluginNext{Frame: frame}, nil
	}
}

func (p *mobilePlugin) Close(ctx context.Context, input mobilePluginConnectionID) error {
	c := p.connection(input.ID)
	if c == nil {
		return nil
	}
	c.cancel()
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-c.done:
		return nil
	}
}

func (p *mobilePlugin) shutdown(ctx context.Context) error {
	p.mu.Lock()
	p.cancel()
	clear(p.active)
	p.mu.Unlock()
	done := make(chan struct{})
	go func() {
		p.work.Wait()
		close(done)
	}()
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-done:
		return nil
	}
}
