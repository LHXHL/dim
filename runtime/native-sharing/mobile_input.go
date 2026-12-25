package main

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"os"
	"strings"

	"github.com/google/uuid"
)

const (
	mobileInputCapability         = "input_accepted_v1"
	mobileInputResumeCapability   = "input_resume_v1"
	mobileIOSExecutionCapability  = "ios_execution_policy_v1"
	mobileAuthorizedSubmitFeature = "session.submit.authorization"
	mobileRequireDefaultFeature   = "session.submit.requireDefault"
)

type mobileInputTarget struct {
	SessionID   string                   `json:"sessionId,omitempty"`
	BranchID    string                   `json:"branchId,omitempty"`
	WorkspaceID string                   `json:"workspaceId,omitempty"`
	Model       *mobileModelTarget       `json:"model,omitempty"`
	Preferences *mobileCreatePreferences `json:"modelPreferences,omitempty"`
	Worktree    *mobileCreateWorktree    `json:"worktree,omitempty"`
}

type mobileCreatePreferences struct {
	ReasoningEffort string `json:"reasoningEffort,omitempty"`
	ServiceTier     string `json:"serviceTier,omitempty"`
}

type mobileCreateWorktree struct {
	Base   string `json:"base,omitempty"`
	Branch string `json:"branch,omitempty"`
}

type mobileInputAttachment struct {
	ID        string `json:"uploadId"`
	Name      string `json:"name"`
	MediaType string `json:"mediaType"`
	Size      uint64 `json:"size"`
}

type mobileInputRequest struct {
	ID          string                  `json:"clientMessageId"`
	Target      json.RawMessage         `json:"target"`
	Message     *string                 `json:"message"`
	Attachments []mobileInputAttachment `json:"attachments"`
}

type mobileInputReply struct {
	State   string `json:"state"`
	ID      string `json:"clientMessageId"`
	Session string `json:"sessionId,omitempty"`
	Branch  string `json:"branchId,omitempty"`
	Input   string `json:"input,omitempty"`
	Event   string `json:"inputEventId,omitempty"`
	Reason  string `json:"reason,omitempty"`
}

type v4MobileCreate struct {
	LaunchID    string                   `json:"launchId,omitempty"`
	Cwd         string                   `json:"cwd"`
	Interactive bool                     `json:"interactive"`
	Model       *v4MobileCreateModel     `json:"model,omitempty"`
	Preferences *mobileCreatePreferences `json:"modelPreferences,omitempty"`
	Worktree    *mobileCreateWorktree    `json:"worktree,omitempty"`
}

type v4MobileCreateModel struct {
	Provider string `json:"provider"`
	Model    string `json:"modelId"`
}

type v4MobileInputLookup struct {
	v4MobileTarget
	UUID string `json:"submissionId"`
}

type v4MobileSubmit struct {
	Authorization  *v4ExecutionAuthorization `json:"authorization,omitempty"`
	RequireDefault bool                      `json:"requireDefault,omitempty"`
	v4MobileInputLookup
	Mode string             `json:"mode"`
	Text string             `json:"text,omitempty"`
	User *v4MobileUserInput `json:"user,omitempty"`
}

type v4ExecutionAuthorization struct {
	ReadOnly   bool   `json:"readOnly,omitempty"`
	ProviderID string `json:"providerId"`
	Claims     struct {
		Owner        string           `json:"owner"`
		ClientPolicy accountIOSPolicy `json:"clientPolicy"`
	} `json:"claims"`
}

func (policy *accountIOSEligibility) authorization() *v4ExecutionAuthorization {
	if policy == nil {
		return nil
	}
	authorization := &v4ExecutionAuthorization{ProviderID: policy.ProviderID}
	authorization.Claims.Owner = policy.Owner
	authorization.Claims.ClientPolicy = policy.ClientPolicy
	return authorization
}

type v4MobileInputReceipt struct {
	Status              string `json:"status"`
	ExecutionAuthorized bool   `json:"executionAuthorized"`
	ExecutionRejection  string `json:"executionRejection"`
	Event               struct {
		ID   string `json:"id"`
		Type string `json:"type"`
		Name string `json:"name"`
		Data struct {
			UUID string `json:"submission_id"`
		} `json:"data"`
	} `json:"event"`
}

var errMobileInputParams = errors.New("Specify a valid input identifier, original target and message.")

func decodeMobileInput(raw json.RawMessage, value any) error {
	if len(raw) == 0 || readMobileParams(raw, value) != nil {
		return errMobileInputParams
	}
	return nil
}

func mobileClientUUID(text string) (uuid.UUID, error) {
	id, err := uuid.Parse(text)
	if err != nil || !strings.EqualFold(id.String(), text) {
		return uuid.Nil, errMobileInputParams
	}
	return id, nil
}

func parseMobileInputTarget(raw json.RawMessage) (mobileInputTarget, error) {
	var target mobileInputTarget
	if decodeMobileInput(raw, &target) != nil {
		return mobileInputTarget{}, errMobileInputParams
	}
	if target.WorkspaceID == "" {
		if strings.TrimSpace(target.SessionID) == "" || strings.TrimSpace(target.BranchID) == "" ||
			target.Model != nil || target.Preferences != nil || target.Worktree != nil {
			return mobileInputTarget{}, errMobileInputParams
		}
		return target, nil
	}
	if strings.TrimSpace(target.WorkspaceID) == "" || target.SessionID != "" || target.BranchID != "" ||
		target.Model != nil && (strings.TrimSpace(target.Model.ProviderID) == "" || strings.TrimSpace(target.Model.ModelID) == "") {
		return mobileInputTarget{}, errMobileInputParams
	}
	if p := target.Preferences; p != nil {
		if target.Model == nil || p.ReasoningEffort == "" && p.ServiceTier == "" ||
			p.ReasoningEffort != "" && !mobileReasoningKnown(p.ReasoningEffort) ||
			p.ServiceTier != "" && !mobileServiceTierKnown(p.ServiceTier) {
			return mobileInputTarget{}, errMobileInputParams
		}
	}
	if w := target.Worktree; w != nil && (len(w.Base) > 256 || len(w.Branch) > 256 ||
		strings.ContainsAny(w.Base+w.Branch, "\x00\r\n")) {
		return mobileInputTarget{}, errMobileInputParams
	}
	return target, nil
}

func (b *mobileBusiness) sendInput(ctx context.Context, raw json.RawMessage) (mobileInputReply, error) {
	var params mobileInputRequest
	if err := decodeMobileInput(raw, &params); err != nil {
		return mobileInputReply{}, err
	}
	if params.Message == nil || strings.TrimSpace(*params.Message) == "" && len(params.Attachments) == 0 {
		return mobileInputReply{}, errMobileInputParams
	}
	target, err := parseMobileInputTarget(params.Target)
	if err != nil {
		return mobileInputReply{}, err
	}
	if target.Preferences != nil && !b.control(mobileCreatePreferencesCapability) ||
		target.Worktree != nil && !b.control(mobileCreateWorktreeCapability) {
		return mobileInputReply{}, errMobileControlDenied
	}
	return b.submitPhoneInput(ctx, params.ID, target, *params.Message, params.Attachments, false)
}

func (b *mobileBusiness) submitPhoneInput(ctx context.Context, id string, target mobileInputTarget, message string, attachments []mobileInputAttachment, steer bool) (mobileInputReply, error) {
	nativeID, err := b.input.operationID(id, steer)
	if err != nil {
		return mobileInputReply{}, err
	}
	wire, err := json.Marshal(struct {
		Target      mobileInputTarget
		Message     string
		Attachments []mobileInputAttachment `json:",omitempty"`
		Steer       bool                    `json:",omitempty"`
	}{target, message, attachments, steer})
	if err != nil {
		return mobileInputReply{}, err
	}
	intent := sha256.Sum256(wire)
	record := mobileInputRecord{
		ID: id, NativeID: nativeID, Steer: steer, Intent: hex.EncodeToString(intent[:]), Original: target,
		Target: v4MobileTarget{SessionID: target.SessionID, BranchID: target.BranchID}, Phase: inputSubmitting,
	}
	if target.WorkspaceID != "" {
		record.Phase = inputCreating
	}
	hasFiles := len(attachments) != 0
	if hasFiles && (b.attachments == nil || steer) {
		return mobileInputReply{State: "notWritten", ID: id, Reason: "attachments_unavailable"}, nil
	}
	if hasFiles {
		unlock, err := b.attachments.lock(ctx, nativeID.String())
		if err != nil {
			return record.reply(id), nil
		}
		defer unlock()
	}
	store := b.eligibility != nil && b.eligibility.ClientPolicy.Name == iosStorePolicy
	canResume := b.control(mobileInputResumeCapability)
	if store || (!hasFiles && target.WorkspaceID != "") {
		lock, err := b.input.lockDispatch(ctx)
		if err != nil {
			return record.reply(id), nil
		}
		defer lock.Unlock()
	}
	prior, err := b.input.find(record.NativeID)
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		return mobileInputReply{State: "unknown", ID: id}, nil
	}
	if err == nil && prior.Intent != record.Intent {
		return mobileInputReply{State: "conflict", ID: id, Reason: "intent_changed"}, nil
	}
	resuming := err == nil && prior.Phase != inputNotWritten
	if resuming {
		record = prior
		resumeCreation := prior.Phase == inputCreating && canResume && prior.Launch != nil
		resumeCreated := prior.Phase == inputCreated && prior.Reason == "" && (canResume || hasFiles)
		if !resumeCreation && !resumeCreated {
			resumeFirst := canResume && target.WorkspaceID != ""
			if prior.Phase == inputSubmitting && resumeFirst && b.active == nil &&
				(b.inputAuthorize(ctx) != nil || !b.attachCreatedInput(ctx, &record)) {
				return prior.reply(id), nil
			}
			reply, absent := b.inputReceipt(ctx, prior, id)
			if !absent || !(store || hasFiles || resumeFirst) {
				return reply, nil
			}
		}
	}
	failed := func(reason string) mobileInputReply {
		if resuming {
			return record.reply(id)
		}
		return mobileInputReply{State: "notWritten", ID: id, Reason: reason}
	}
	if hasFiles {
		if err := b.validateInputAttachments(record, attachments); err != nil {
			return failed(mobileAttachmentReason(err)), nil
		}
	}
	launch := record.Launch
	if record.Phase == inputCreating {
		cwd := b.directory.workspace[target.WorkspaceID]
		if cwd == "" && (hasFiles || canResume) {
			if b.inputAuthorize(ctx) != nil {
				return failed("authorization_changed"), nil
			}
			cwd, _ = b.directory.restoreAttachmentWorkspace(ctx, target.WorkspaceID)
		}
		if cwd == "" || (launch != nil && launch.Cwd != cwd) {
			return failed("workspace_unavailable"), nil
		}
		if launch == nil {
			launch = &v4MobileCreate{Cwd: cwd, Interactive: true, Preferences: target.Preferences, Worktree: target.Worktree}
			if target.Model != nil {
				launch.Model = &v4MobileCreateModel{Provider: target.Model.ProviderID, Model: target.Model.ModelID}
			}
			if canResume {
				launch.LaunchID = "mobile-" + nativeID.String()
				record.Launch = launch
			}
		}
		if b.eligibility != nil {
			if b.inputAuthorize(ctx) != nil {
				return failed("execution_authorization_unavailable"), nil
			}
			launch.Model = b.selectIOSInputModel(ctx, launch.Model)
			if launch.Model == nil {
				return failed("execution_authorization_unavailable"), nil
			}
		}
	} else if target.WorkspaceID == "" && !b.isCurrentTarget(record.Target) {
		return failed("target_changed"), nil
	}
	if !resuming {
		var dispatch bool
		record, dispatch, err = b.input.claim(ctx, record)
		if errors.Is(err, errMobileInputConflict) {
			return mobileInputReply{State: "conflict", ID: id, Reason: "intent_changed"}, nil
		}
		if err != nil {
			return mobileInputReply{State: "unknown", ID: id}, nil
		}
		if !dispatch {
			reply, _ := b.inputReceipt(ctx, record, id)
			return reply, nil
		}
	}
	if err := b.inputAuthorize(ctx); err != nil {
		if resuming {
			return record.reply(id), nil
		}
		return b.inputRejected(record, "authorization_changed"), nil
	}
	if record.Phase == inputCreating {
		if b.eligibility != nil && !b.eligibility.allowsModel(launch.Model.Provider, launch.Model.Model) {
			return b.inputRejected(record, "execution_authorization_unavailable"), nil
		}
		var created struct {
			SessionID string `json:"sessionId"`
		}
		if err := b.call(ctx, "session.create", launch, &created); err != nil || created.SessionID == "" {
			var rejected *mobileBackendError
			if errors.As(err, &rejected) && rejected.Data.Kind == "session_launch_conflict" {
				return mobileInputReply{State: "conflict", ID: id, Reason: "intent_changed"}, nil
			}
			if !resuming && (target.Preferences != nil || target.Worktree != nil) && rejected != nil {
				switch rejected.Data.Kind {
				case "invalid_params", "worktree_invalid", "worktree_unavailable", "worktree_branch_exists":
					return b.inputRejected(record, "creation_rejected"), nil
				}
				if rejected.Code == -32602 {
					return b.inputRejected(record, "creation_rejected"), nil
				}
			}
			return mobileInputReply{State: "unknown", ID: record.ID}, nil
		}
		record.Launch = nil
		record.Target.SessionID = created.SessionID
		record.Phase = inputCreated
		if err := b.input.save(record); err != nil {
			return mobileInputReply{State: "unknown", ID: record.ID}, nil
		}
	}
	if record.Phase == inputCreated && (record.Target.BranchID == "" || b.active == nil) {
		if !b.attachCreatedInput(ctx, &record) {
			return record.reply(id), nil
		}
		if hasFiles {
			if err := b.input.save(record); err != nil {
				return mobileInputReply{State: "unknown", ID: id}, nil
			}
		}
	}
	if !b.isCurrentTarget(record.Target) {
		if resuming {
			return record.reply(id), nil
		}
		return b.inputRejected(record, "target_changed"), nil
	}
	recovering := resuming && record.Phase == inputSubmitting
	var user *v4MobileUserInput
	if hasFiles {
		user, err = b.attachmentContent(ctx, record.Target, message, attachments)
		if err == nil && b.inputAuthorize(ctx) != nil {
			err = errMobileControlDenied
		}
		if err != nil {
			if recovering {
				return record.reply(id), nil
			}
			return b.inputRejected(record, mobileAttachmentReason(err)), nil
		}
		message = ""
	}
	if record.Phase == inputCreated {
		if !b.isCurrentTarget(record.Target) {
			return b.inputRejected(record, "target_changed"), nil
		}
		record.Phase = inputSubmitting
		if err := b.input.save(record); err != nil {
			return mobileInputReply{State: "unknown", ID: id}, nil
		}
	}
	return b.submitInput(ctx, record, message, user, recovering), nil
}

func (b *mobileBusiness) attachCreatedInput(ctx context.Context, record *mobileInputRecord) bool {
	if record.Original.Worktree != nil {
		b.directory.worktrees = nil
	}
	reply, err := b.loadSession(ctx, mobileLoadParams{
		SessionID: record.Target.SessionID, ProjectID: record.Original.WorkspaceID, IncludeTarget: true,
	}, 50)
	if err != nil || reply.BranchID == "" || b.inputAuthorize(ctx) != nil ||
		(record.Target.BranchID != "" && reply.BranchID != record.Target.BranchID) {
		return false
	}
	record.Target.BranchID = reply.BranchID
	return true
}

func (b *mobileBusiness) rememberInput(record mobileInputRecord) {
	if b.active != nil && b.active.v4MobileTarget == record.Target && record.Phase == inputAccepted {
		if b.active.clientIDs == nil {
			b.active.clientIDs = make(mobileClientIDs)
		}
		b.active.clientIDs.associate(record.Target, record.Event, record.ID)
	}
}

func (b *mobileBusiness) submitInput(ctx context.Context, record mobileInputRecord, text string, user *v4MobileUserInput, recovering bool) mobileInputReply {
	lookup := v4MobileInputLookup{record.Target, record.NativeID.String()}
	var receipt v4MobileInputReceipt
	mode := "queue"
	if record.Steer {
		mode = "steer"
	}
	input := v4MobileSubmit{v4MobileInputLookup: lookup, Mode: mode, Text: text, User: user, Authorization: b.eligibility.authorization()}
	input.RequireDefault = b.requireDefault
	if err := b.callTarget(ctx, record.Target, "session.submit", input, &receipt); err != nil {
		if errors.Is(err, errMobileControlTarget) {
			if recovering {
				reply, _ := b.inputReceipt(ctx, record, record.ID)
				return reply
			}
			return b.inputRejected(record, "target_changed")
		}
		var failure *mobileBackendError
		if errors.As(err, &failure) {
			if failure.Data.Kind == "branch_not_default" {
				if recovering {
					if reply, absent := b.inputReceipt(ctx, record, record.ID); !absent {
						return reply
					}
				}
				return b.inputRejected(record, "target_changed")
			}
			switch failure.Data.Kind {
			case "invalid_params", "session_invalid_input", "session_closed", "session_build_failed", "service_reloading", "unknown_method", "input_blocked", "execution_authorization_denied", "execution_authorization_unavailable":
				if !recovering {
					return b.inputRejected(record, failure.Data.Kind)
				}
			case "submission_ambiguous":
				return mobileInputReply{State: "conflict", ID: record.ID, Reason: "input_ambiguous"}
			}
		}
		if recovering {
			reply, _ := b.inputReceipt(ctx, record, record.ID)
			return reply
		}
		return record.reply(record.ID)
	}
	if receipt.matches(record.NativeID) {
		if b.eligibility != nil {
			reply, _ := b.inputReceipt(ctx, record, record.ID)
			return reply
		}
		record.Phase, record.Event = inputAccepted, receipt.Event.ID
		b.rememberInput(record)
		_ = b.input.save(record)
	}
	return record.reply(record.ID)
}

func (b *mobileBusiness) selectIOSInputModel(ctx context.Context, selected *v4MobileCreateModel) *v4MobileCreateModel {
	if selected != nil && !b.eligibility.allowsModel(selected.Provider, selected.Model) {
		return nil
	}
	catalog, err := b.modelList(ctx, nil)
	if err != nil {
		return nil
	}
	for _, provider := range catalog.Providers {
		for _, id := range provider.EnabledModelIDs {
			model := v4MobileCreateModel{provider.ID, id}
			if selected == nil || *selected == model {
				return &model
			}
		}
	}
	return nil
}

func (b *mobileBusiness) inputRejected(record mobileInputRecord, reason string) mobileInputReply {
	if record.Original.WorkspaceID != "" && record.Target.SessionID != "" {
		record.Phase = inputCreated
		if reason == mobileImportRejected || reason == mobileImportUnknown {
			record.Reason = reason
		}
	} else {
		record.Phase, record.Reason = inputNotWritten, reason
	}
	_ = b.input.save(record)
	return record.reply(record.ID)
}

func (b *mobileBusiness) sendStatus(ctx context.Context, raw json.RawMessage) (mobileInputReply, error) {
	var params struct {
		ID string `json:"clientMessageId"`
	}
	if err := decodeMobileInput(raw, &params); err != nil {
		return mobileInputReply{}, err
	}
	id, err := mobileClientUUID(params.ID)
	if err != nil {
		return mobileInputReply{}, err
	}
	record, err := b.input.find(b.input.nativeID(id))
	if err != nil {
		return mobileInputReply{State: "unknown", ID: params.ID}, nil
	}
	reply, _ := b.inputReceipt(ctx, record, params.ID)
	return reply, nil
}

func (b *mobileBusiness) inputReceipt(ctx context.Context, record mobileInputRecord, id string) (reply mobileInputReply, absentFromNative bool) {
	if err := b.historyAuthorize(ctx); err != nil {
		return mobileInputReply{State: "unknown", ID: id}, false
	}
	if record.Phase == inputSubmitting && record.Target.SessionID != "" && record.Target.BranchID != "" {
		var receipt v4MobileInputReceipt
		err := b.call(ctx, "session.input_lookup", v4MobileInputLookup{record.Target, record.NativeID.String()}, &receipt)
		var failure *mobileBackendError
		if errors.As(err, &failure) && failure.Data.Kind == "submission_ambiguous" {
			return mobileInputReply{State: "conflict", ID: id, Reason: "input_ambiguous"}, false
		}
		if err == nil && receipt.Status == "unknown" && receipt.Event.ID == "" &&
			!receipt.ExecutionAuthorized && receipt.ExecutionRejection == "" {
			return record.reply(id), true
		}
		if err == nil && receipt.Status == "accepted" && receipt.matches(record.NativeID) {
			if b.eligibility == nil {
				record.Phase, record.Event = inputAccepted, receipt.Event.ID
				_ = b.input.save(record)
			} else {
				switch {
				case receipt.ExecutionAuthorized && receipt.ExecutionRejection == "":
					record.Phase = inputAccepted
				case !receipt.ExecutionAuthorized && isTerminalExecutionRejection(receipt.ExecutionRejection):
					record.Phase, record.Reason = inputExecutionRejected, receipt.ExecutionRejection
				default:
					return record.reply(id), false
				}
				record.Event = receipt.Event.ID
				_ = b.input.save(record)
			}
		}
	}
	b.rememberInput(record)
	return record.reply(id), false
}

func isTerminalExecutionRejection(reason string) bool {
	switch reason {
	case "execution_authorization_unavailable", "execution_authorization_denied", "input_withdrawn":
		return true
	default:
		return false
	}
}

func (r v4MobileInputReceipt) matches(id uuid.UUID) bool {
	return r.Event.ID != "" && r.Event.Type == "input" && r.Event.Name == "message" && r.Event.Data.UUID == id.String()
}

func (r mobileInputRecord) reply(id string) mobileInputReply {
	result := mobileInputReply{State: "unknown", ID: id}
	switch r.Phase {
	case inputAccepted:
		result.State, result.Event = "accepted", r.Event
		result.Session, result.Branch = r.Target.SessionID, r.Target.BranchID
	case inputExecutionRejected:
		result.State, result.Event, result.Reason = "executionRejected", r.Event, r.Reason
		result.Session, result.Branch = r.Target.SessionID, r.Target.BranchID
	case inputNotWritten:
		result.State, result.Reason = "notWritten", r.Reason
	case inputCreated:
		result.State, result.Session, result.Branch, result.Input = "created", r.Target.SessionID, r.Target.BranchID, "notSubmitted"
		if r.Reason == mobileImportUnknown {
			result.Input = "unknown"
		}
	case inputSubmitting:
		if r.Original.WorkspaceID != "" && r.Target.SessionID != "" && r.Target.BranchID != "" {
			result.State, result.Session, result.Branch, result.Input = "created", r.Target.SessionID, r.Target.BranchID, "unknown"
		}
	}
	return result
}
