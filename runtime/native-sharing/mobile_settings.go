package main

import (
	"context"
	"encoding/json"
	"errors"
	"strings"
)

const (
	mobilePermissionUpdateCapability = "permission_preset_update_v1"
	mobileNativePermissionUpdate     = "session.permission.update"
	mobileGoalCapability             = "session_goal_mode_v1"
)

var errMobilePermissionChanged = errors.New("The conversation permission changed. Reload the settings before choosing again.")
var errMobilePermissionLimit = errors.New("This choice exceeds the permission granted by the host.")
var errMobileGoalChanged = errors.New("The conversation goal changed. Reload the settings before choosing again.")

type mobilePermissionPolicy struct {
	Preset          string   `json:"preset"`
	AllowedTools    []string `json:"allowedTools,omitempty"`
	DisallowedTools []string `json:"disallowedTools,omitempty"`
}

type mobileNativePermission struct {
	Version uint64                 `json:"version"`
	Policy  mobilePermissionPolicy `json:"policy"`
}

type mobilePermissionLimit struct {
	version uint64
	rank    int
}

var mobilePermissionPresets = [...]string{"read-only", "workspace-write", "full-access"}

func mobilePermissionRank(preset string) int {
	for rank, name := range mobilePermissionPresets {
		if name == preset {
			return rank
		}
	}
	return -1
}

func (b *mobileBusiness) readPermission(ctx context.Context) (mobileNativePermission, error) {
	var current mobileNativePermission
	err := b.call(ctx, mobileNativePermissionGet, b.active.v4MobileTarget, &current)
	if err != nil {
		return current, err
	}
	rank := mobilePermissionRank(current.Policy.Preset)
	if rank < 0 {
		return current, errMobileBackendRead
	}
	if b.control(mobilePermissionUpdateCapability) {
		limit := b.active.permission
		if limit == nil {
			b.active.permission = &mobilePermissionLimit{current.Version, rank}
		} else if current.Version != limit.version {
			limit.rank = min(limit.rank, rank)
			limit.version = current.Version
		}
	}
	return current, nil
}

type mobilePermissionOptions struct {
	Version uint64   `json:"version"`
	Preset  string   `json:"preset"`
	Allowed []string `json:"allowed"`
}

func (b *mobileBusiness) permissionOptions(state mobileNativePermission) mobilePermissionOptions {
	return mobilePermissionOptions{
		Version: state.Version,
		Preset:  state.Policy.Preset,
		Allowed: mobilePermissionPresets[:b.active.permission.rank+1],
	}
}

func (b *mobileBusiness) setPermissionPreset(ctx context.Context, raw json.RawMessage) (mobilePermissionOptions, error) {
	var reply mobilePermissionOptions
	var request struct {
		v4MobileTarget
		ExpectedVersion *uint64 `json:"expectedVersion"`
		Preset          string  `json:"preset"`
	}
	if readMobileParams(raw, &request) != nil || request.ExpectedVersion == nil || mobilePermissionRank(request.Preset) < 0 {
		return reply, errMobileDirectoryParams
	}
	if !b.hasControlTarget(request.v4MobileTarget) || b.active.permission == nil || b.inputAuthorize(ctx) != nil {
		return reply, errMobileControlDenied
	}
	current, err := b.readPermission(ctx)
	if err != nil {
		return reply, err
	}
	if current.Version != *request.ExpectedVersion {
		return reply, errMobilePermissionChanged
	}
	if mobilePermissionRank(request.Preset) > b.active.permission.rank {
		return reply, errMobilePermissionLimit
	}
	if current.Policy.Preset == request.Preset {
		if !b.isCurrentTarget(request.v4MobileTarget) {
			return reply, errMobileControlDenied
		}
		return b.permissionOptions(current), nil
	}
	current.Policy.Preset = request.Preset
	update := struct {
		v4MobileTarget
		ExpectedVersion uint64                 `json:"expectedVersion"`
		Policy          mobilePermissionPolicy `json:"policy"`
	}{request.v4MobileTarget, current.Version, current.Policy}
	if b.inputAuthorize(ctx) != nil {
		return reply, errMobileControlDenied
	}
	var applied mobileNativePermission
	if err := b.callTarget(ctx, request.v4MobileTarget, mobileNativePermissionUpdate, update, &applied); err != nil {
		if errors.Is(err, errMobileControlTarget) {
			return reply, errMobileControlDenied
		}
		return reply, errMobilePermissionChanged
	}
	if applied.Policy.Preset != request.Preset || applied.Version <= current.Version {
		return reply, errMobilePermissionChanged
	}
	b.active.permission.version = applied.Version
	if b.inputAuthorize(ctx) != nil {
		return reply, errMobileControlDenied
	}
	return b.permissionOptions(applied), nil
}

type mobileGoalState struct {
	Through string `json:"through"`
	Status  string `json:"status"`
	Text    string `json:"objective,omitempty"`
}

func (b *mobileBusiness) readGoal(ctx context.Context) (*mobileGoalState, error) {
	var inventory struct {
		Methods []struct {
			Name     string `json:"name"`
			Mutating bool   `json:"mutating"`
		} `json:"methods"`
	}
	target := b.active.v4MobileTarget
	if err := b.call(ctx, "session.methods", struct {
		SessionID string `json:"sessionId"`
	}{target.SessionID}, &inventory); err != nil {
		return nil, err
	}
	available := map[string]bool{
		"session.goal.get": false, "session.goal.set": false, "session.goal.pause": false, "session.goal.resume": false,
	}
	for _, method := range inventory.Methods {
		if _, known := available[method.Name]; known && method.Mutating == (method.Name != "session.goal.get") {
			delete(available, method.Name)
		}
	}
	if len(available) != 0 {
		return nil, nil
	}
	var native struct {
		BranchID string          `json:"branchId"`
		Through  json.RawMessage `json:"through"`
		Goal     *struct {
			Objective string `json:"objective"`
			Status    struct {
				Kind string `json:"kind"`
			} `json:"status"`
		} `json:"goal"`
	}
	if err := b.call(ctx, "session.goal.get", target, &native); err != nil {
		return nil, err
	}
	through := strings.Trim(string(native.Through), "\"")
	if through == "" || native.BranchID != target.BranchID {
		return nil, errMobileBackendRead
	}
	state := &mobileGoalState{Through: through, Status: "none"}
	if native.Goal != nil {
		switch native.Goal.Status.Kind {
		case "active", "paused", "completed", "blocked":
			state.Status, state.Text = native.Goal.Status.Kind, native.Goal.Objective
		default:
			return nil, errMobileBackendRead
		}
	}
	return state, nil
}

func (b *mobileBusiness) setGoalMode(ctx context.Context, raw json.RawMessage) (*mobileGoalState, error) {
	var request struct {
		v4MobileTarget
		Mode        string `json:"mode"`
		Status      string `json:"status"`
		CurrentGoal string `json:"currentGoal"`
		Objective   string `json:"objective,omitempty"`
	}
	if readMobileParams(raw, &request) != nil || (request.Mode != "agent" && request.Mode != "goal") ||
		len(request.Objective) > 4096 || request.Objective != strings.TrimSpace(request.Objective) {
		return nil, errMobileDirectoryParams
	}
	if b.eligibility != nil || !b.hasControlTarget(request.v4MobileTarget) || b.inputAuthorize(ctx) != nil {
		return nil, errMobileControlDenied
	}
	current, err := b.readGoal(ctx)
	if err != nil || current == nil || current.Status != request.Status || current.Text != request.CurrentGoal {
		return nil, errMobileGoalChanged
	}
	method := ""
	switch {
	case request.Mode == "agent":
		if current.Status == "active" {
			method = "session.goal.pause"
		}
	case request.Objective == "":
		return nil, errMobileDirectoryParams
	case current.Status == "active":
		if current.Text != request.Objective {
			return nil, errMobileGoalChanged
		}
	case current.Status == "paused" && current.Text == request.Objective:
		method = "session.goal.resume"
	case current.Status == "paused":
		return nil, errMobileGoalChanged
	default:
		method = "session.goal.set"
	}
	if method == "" {
		if !b.isCurrentTarget(request.v4MobileTarget) {
			return nil, errMobileControlDenied
		}
		return current, nil
	}
	var params any = request.v4MobileTarget
	if method == "session.goal.set" {
		params = struct {
			v4MobileTarget
			Objective string `json:"objective"`
		}{request.v4MobileTarget, request.Objective}
	}
	if b.inputAuthorize(ctx) != nil {
		return nil, errMobileControlDenied
	}
	var result json.RawMessage
	if err := b.callTarget(ctx, request.v4MobileTarget, method, params, &result); err != nil {
		if errors.Is(err, errMobileControlTarget) {
			return nil, errMobileControlDenied
		}
		return nil, errMobileGoalChanged
	}
	if b.inputAuthorize(ctx) != nil {
		return nil, errMobileControlDenied
	}
	return b.readGoal(ctx)
}
