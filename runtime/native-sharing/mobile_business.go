package main

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"slices"
	"time"
)

const mobileBusinessWait = 12 * time.Second
const mobilePolicyRefresh = 15 * time.Second

type mobileBackendMessage struct {
	Version string          `json:"jsonrpc"`
	ID      *uint64         `json:"id,omitempty"`
	Result  json.RawMessage `json:"result"`
	Error   json.RawMessage `json:"error"`
	Method  string          `json:"method"`
	Params  json.RawMessage `json:"params"`
}

type mobileBackendRequest struct {
	Version string `json:"jsonrpc"`
	ID      uint64 `json:"id,omitempty"`
	Method  string `json:"method"`
	Params  any    `json:"params"`
}

type mobileBusiness struct {
	reader           <-chan mobileBackendMessage
	writer           *json.Encoder
	closer           io.Closer
	requestID        uint64
	directory        mobileDirectory
	mobileRead       bool
	modelQuery       bool
	controls         []string
	requireDefault   bool
	readOnly         bool
	input            *mobileInputStore
	attachments      *mobileAttachmentStore
	fileImport       mobileFileImport
	historyTokens    *mobileHistoryTokens
	historyAuthorize func(context.Context) error
	inputAuthorize   func(context.Context) error
	eligibility      *accountIOSEligibility
	endpointID       string
	active           *mobileSubscription
	attaching        v4MobileTarget
	defaults         map[string]string
	questionThrough  uint64

	notices     []v4MobileNotice
	noticeBytes int
	noticeErr   error
}

var (
	errMobileBackendRead          = errors.New("The session could not be read. Reconnect and try again.")
	errMobileBackendInvalidParams = errors.New("The session could not be read. Refresh and try again.")
	errMobileBackendRejected      = errors.New("The App Server rejected the read. Refresh and try again.")
)

type mobileBackendError struct {
	Message string `json:"message"`
	Code    int    `json:"code"`
	Data    struct {
		Kind string `json:"appError"`
	} `json:"data"`
}

func (e *mobileBackendError) Error() string { return e.Unwrap().Error() }

func (e *mobileBackendError) Unwrap() error {
	if e.Code == -32602 {
		return errMobileBackendInvalidParams
	}
	return errMobileBackendRejected
}

func (b *mobileBusiness) holdDefault(sessionID, branchID string) {
	if b.defaults == nil {
		b.defaults = make(map[string]string)
	}
	b.defaults[sessionID] = branchID
}

func (b *mobileBusiness) currentDefault(sessionID string) (string, bool) {
	branch, held := b.defaults[sessionID]
	if !held && b.active != nil && b.active.SessionID == sessionID {
		branch, held = b.active.BranchID, true
	}
	return branch, held
}

func (b *mobileBusiness) drain() {
	if b.noticeErr != nil {
		return
	}
	for {
		select {
		case message, open := <-b.reader:
			if !open {
				return
			}
			if message.ID == nil && message.Method != "" {
				if err := b.bufferNotice(message); err != nil {
					b.noticeErr = err
					return
				}
				continue
			}
			b.noticeErr = errMobileBackendRead
			return
		default:
			return
		}
	}
}

func (b *mobileBusiness) isCurrentTarget(target v4MobileTarget) bool {
	b.drain()
	current, held := b.currentDefault(target.SessionID)
	return b.noticeErr == nil && b.active != nil && b.active.v4MobileTarget == target && held && current == target.BranchID
}

func (b *mobileBusiness) callTarget(ctx context.Context, target v4MobileTarget, method string, params, result any) error {
	if !b.isCurrentTarget(target) {
		return errMobileControlTarget
	}
	return b.call(ctx, method, params, result)
}

func (b *mobileBusiness) call(ctx context.Context, method string, params, result any) error {
	b.requestID++
	id := b.requestID
	stop := context.AfterFunc(ctx, func() { _ = b.closer.Close() })
	defer stop()
	if err := b.writer.Encode(mobileBackendRequest{"2.0", id, method, params}); err != nil {
		return errMobileBackendRead
	}
	for {
		select {
		case <-ctx.Done():
			return errMobileBackendRead
		case message, open := <-b.reader:
			if !open {
				return errMobileBackendRead
			}
			if message.ID == nil && message.Method != "" {
				if err := b.bufferNotice(message); err != nil {
					b.noticeErr = err
					return err
				}
				continue
			}
			if message.ID == nil || *message.ID != id {
				return errMobileBackendRead
			}
			if len(message.Error) != 0 {
				var failure mobileBackendError
				if len(message.Result) != 0 || json.Unmarshal(message.Error, &failure) != nil || failure.Code == 0 {
					return errMobileBackendRead
				}
				return &failure
			}
			if len(message.Result) == 0 || string(message.Result) == "null" {
				return errMobileBackendRead
			}
			if err := json.Unmarshal(message.Result, result); err != nil {
				return errMobileBackendRead
			}
			return nil
		}
	}
}

func (b *mobileBusiness) control(capability string) bool {
	return slices.Contains(b.controls, capability)
}

func (b *mobileBusiness) respond(ctx context.Context, request mobileRequest) mobileResponse {
	reply := mobileResponse{Version: "2.0", ID: request.ID}
	b.drain()
	read, cancel := context.WithTimeout(ctx, mobileBusinessWait)
	defer cancel()
	var err error
	switch request.Method {
	case "workspace.list":
		reply.Result, err = b.directory.workspaceList(read, request.Params, b.mobileRead)
	case "session.list":
		reply.Result, err = b.directory.sessionList(read, request.Params)
	case "model.list":
		if !b.modelQuery {
			reply.Error = &mobileError{Code: -32601, Message: errMobileModelCatalog.Error()}
		} else {
			reply.Result, err = b.modelList(read, request.Params)
		}
	case "session.set_model":
		if b.control(mobileModelSelectCapability) {
			reply.Result, err = b.setModel(read, request.Params)
		} else {
			reply.Error = &mobileError{Code: -32601, Message: "Method not found"}
		}
	case "session.set_reasoning_effort":
		if b.control(mobileEffortCapability) {
			reply.Result, err = b.setEffort(read, request.Params)
		} else {
			reply.Error = &mobileError{Code: -32601, Message: "Method not found"}
		}
	case "session.set_permission_preset":
		if b.control(mobilePermissionUpdateCapability) {
			reply.Result, err = b.setPermissionPreset(read, request.Params)
		} else {
			reply.Error = &mobileError{Code: -32601, Message: "Method not found"}
		}
	case "session.set_goal_mode":
		if b.control(mobileGoalCapability) {
			reply.Result, err = b.setGoalMode(read, request.Params)
		} else {
			reply.Error = &mobileError{Code: -32601, Message: "Method not found"}
		}
	case "session.load", "session.messages.load_older":
		if !b.mobileRead {
			reply.Error = &mobileError{Code: -32601, Message: "Conversation reads are unavailable on this host."}
		} else if request.Method == "session.load" {
			reply.Result, err = b.load(read, request.Params)
		} else {
			reply.Result, err = b.loadOlder(read, request.Params)
		}
	case "session.history.sync":
		if b.historyTokens == nil {
			reply.Error = &mobileError{Code: -32601, Message: "Method not found"}
		} else {
			reply.Result, err = b.historySync(read, request.Params)
		}
	case "session.send_input", "session.send_status":
		if b.input == nil || b.readOnly && request.Method == "session.send_input" {
			reply.Error = &mobileError{Code: -32601, Message: "Method not found"}
		} else if request.Method == "session.send_input" {
			reply.Result, err = b.sendInput(read, request.Params)
		} else {
			reply.Result, err = b.sendStatus(read, request.Params)
		}
	case "session.context_usage":
		if b.control(mobileContextUsageCapability) {
			reply.Result, err = b.contextUsage(read, request.Params)
		} else {
			reply.Error = &mobileError{Code: -32601, Message: "Method not found"}
		}
	case "attachment.upload":
		if b.attachments == nil {
			reply.Error = &mobileError{Code: -32601, Message: "Method not found"}
		} else {
			reply.Result, err = b.attachmentUpload(read, request.Params)
		}
	case "file.fetch":
		if b.control(mobileArtifactCapability) {
			reply.Result, reply.Error = b.fetchArtifact(read, request.Params)
		} else {
			reply.Error = &mobileError{Code: -32601, Message: "Method not found"}
		}
	case "permission_response":
		if b.control(mobileApprovalCapability) {
			reply.Result, err = b.approve(read, request.Params)
		} else {
			reply.Error = &mobileError{Code: -32601, Message: "Method not found"}
		}
	case "ask_response", "ask_cancel":
		if b.control(mobileQuestionCapability) {
			reply.Result, err = b.answerQuestion(read, request.Params, request.Method == "ask_cancel")
		} else {
			reply.Error = &mobileError{Code: -32601, Message: "Method not found"}
		}
	case "session.fork":
		if b.control(mobileForkCapability) {
			reply.Result, reply.Error = b.forkSession(read, request.Params)
		} else {
			reply.Error = &mobileError{Code: -32601, Message: "Method not found"}
		}
	case "session.cancel":
		if b.control(mobileCancelCapability) {
			reply.Result, err = b.cancelSession(read, request.Params)
		} else {
			reply.Error = &mobileError{Code: -32601, Message: "Method not found"}
		}
	case "session.steer":
		if b.control(mobileSteerCapability) {
			reply.Result, err = b.steerSession(read, request.Params)
		} else {
			reply.Error = &mobileError{Code: -32602, Message: "Steering is unavailable on this connection. The message was not sent."}
		}
	case "submit", "session.create_and_submit":
		reply.Error = &mobileError{Code: -32602, Message: "This host is available for read-only mobile access. The message was not sent."}
	default:
		reply.Result, err = b.parity(read, request)
	}
	if err == nil && reply.Error == nil && b.active != nil && slices.Contains([]string{"model.list", "session.context_usage", "session.input.pending"}, request.Method) && !b.isCurrentTarget(b.active.v4MobileTarget) {
		reply.Result, err = nil, errMobileHistoryCursor
	}
	if err != nil {
		reply.Result = nil
		if errors.Is(err, errMobileMethodUnavailable) {
			reply.Error = &mobileError{Code: -32601, Message: "Method not found"}
		} else if errors.Is(err, errMobileDirectoryParams) || errors.Is(err, errMobileInputParams) || errors.Is(err, errMobileControlTarget) ||
			errors.Is(err, errMobileAttachmentParams) || errors.Is(err, errMobileAttachmentConflict) || errors.Is(err, errMobileAttachmentRejected) ||
			errors.Is(err, errMobileApprovalParams) || errors.Is(err, errMobileQuestionParams) {
			reply.Error = &mobileError{Code: -32602, Message: err.Error()}
		} else {
			reply.Error = &mobileError{Code: -32000, Message: err.Error()}
			var expired mobileAttachmentExpired
			if errors.As(err, &expired) {
				reply.Error.Data = &mobileOperationErrorData{Kind: "attachment_staging_expired", NextOffset: &expired.NextOffset}
			} else if errors.Is(err, errMobileAttachmentPending) {
				reply.Error.Data = &mobileOperationErrorData{Kind: mobileAttachmentReason(err)}
			}
		}
	}
	return reply
}

type mobilePing struct {
	OK              bool     `json:"ok"`
	HostTime        int64    `json:"hostTimeMs"`
	ProtocolVersion int      `json:"protocolVersion"`
	Capabilities    []string `json:"capabilities"`
}

func mobileBusinessPing(read, input, restricted bool) mobilePing {
	capabilities := []string{"dim.app-server.v4"}
	if read {
		capabilities = append(capabilities,
			"workspace_catalog_v1", "workspace_catalog_page_v1",
			"workspace_terminal_sessions_v1", "session_catalog_page_v1",
			"session_load_summary_v1", "workspace_root_path_v1",
		)
	}
	if input {
		capabilities = append(capabilities, mobileInputCapability)
		if restricted {
			capabilities = append(capabilities, mobileIOSExecutionCapability)
		}
	}
	return mobilePing{true, time.Now().UnixMilli(), mobileRCPVersion, capabilities}
}
