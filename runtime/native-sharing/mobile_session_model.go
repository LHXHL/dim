package main

import (
	"context"
	"encoding/json"
	"errors"
	"slices"
	"strings"
)

const (
	mobileModelSelectCapability = "session_set_model_v1"
	mobileEffortCapability      = "session_reasoning_effort_v1"
	mobileNativeModelGet        = "session.model.get"
	mobileNativeModelUpdate     = "session.model.update"
)

var (
	errMobileModelDenied   = errors.New("The conversation model is no longer available to this connection.")
	errMobileModelChanged  = errors.New("The selected model changed. Refresh the conversation before choosing again.")
	errMobileModelRejected = errors.New("The model selection was rejected. Check the available models.")
	errMobileModelUnknown  = errors.New("The model selection could not be confirmed. Refresh the conversation before choosing again.")
)

type mobileModelSelection struct {
	mobileModelTarget
	ReasoningEffort string               `json:"reasoningEffort,omitempty"`
	ServiceTier     string               `json:"serviceTier,omitempty"`
	EffortControl   *mobileEffortControl `json:"effortControl,omitempty"`
}

type mobileEffortControl struct {
	Through uint64   `json:"through"`
	Options []string `json:"options"`
}

func (b *mobileBusiness) adoptedModel(ctx context.Context, target v4MobileTarget, through *uint64) (*mobileModelSelection, error) {
	params := struct {
		v4MobileTarget
		Through *uint64 `json:"through,omitempty"`
	}{target, through}
	var state struct {
		BranchID      string  `json:"branchId"`
		Through       *uint64 `json:"through"`
		Configuration *struct {
			Model             mobileModelTarget `json:"model"`
			CatalogProviderID string            `json:"catalogProviderId"`
			Snapshot          *struct {
				Capabilities struct {
					Reasoning bool `json:"reasoning"`
				} `json:"capabilities"`
				Reasoning *mobileReasoning `json:"reasoning"`
			} `json:"capabilitySnapshot"`
			Preferences struct {
				ReasoningEffort string `json:"reasoningEffort"`
				ServiceTier     string `json:"serviceTier"`
			} `json:"modelPreferences"`
		} `json:"configuration"`
	}
	if err := b.call(ctx, mobileNativeModelGet, params, &state); err != nil {
		return nil, err
	}
	if state.BranchID != target.BranchID || state.Through == nil || state.Configuration == nil ||
		through != nil && *state.Through != *through {
		return nil, nil
	}
	model := state.Configuration.Model
	if state.Configuration.CatalogProviderID != "" {
		model.ProviderID = state.Configuration.CatalogProviderID
	}
	if model.ProviderID == "" || model.ModelID == "" {
		return nil, errMobileModelUnknown
	}
	selection := mobileModelSelection{mobileModelTarget: model}
	if effort := state.Configuration.Preferences.ReasoningEffort; mobileReasoningKnown(effort) {
		selection.ReasoningEffort = effort
	}
	if tier := state.Configuration.Preferences.ServiceTier; mobileServiceTierKnown(tier) {
		selection.ServiceTier = tier
	}
	if snapshot := state.Configuration.Snapshot; b.control(mobileEffortCapability) && snapshot != nil &&
		snapshot.Capabilities.Reasoning && state.Configuration.Model == model {
		if choices := snapshot.Reasoning.project(); choices != nil {
			selection.EffortControl = &mobileEffortControl{*state.Through, choices.Options}
		}
	}
	return &selection, nil
}

func mobileReasoningKnown(effort string) bool {
	switch effort {
	case "none", "minimal", "low", "medium", "high", "xhigh", "max", "on":
		return true
	default:
		return false
	}
}

type mobileModelUpdateReply struct {
	OK bool `json:"ok"`
}

func (b *mobileBusiness) setModel(ctx context.Context, raw json.RawMessage) (mobileModelUpdateReply, error) {
	var params struct {
		v4MobileTarget
		mobileModelTarget
	}
	if readMobileParams(raw, &params) != nil || strings.TrimSpace(params.ProviderID) == "" || strings.TrimSpace(params.ModelID) == "" {
		return mobileModelUpdateReply{}, errMobileDirectoryParams
	}
	if !b.hasControlTarget(params.v4MobileTarget) || b.inputAuthorize(ctx) != nil {
		return mobileModelUpdateReply{}, errMobileModelDenied
	}
	if b.eligibility != nil && !b.eligibility.allowsModel(params.ProviderID, params.ModelID) {
		return mobileModelUpdateReply{}, errMobileModelRejected
	}
	_, err := b.updateModel(ctx, params.v4MobileTarget, params.mobileModelTarget, params)
	return mobileModelUpdateReply{OK: err == nil}, err
}

func (b *mobileBusiness) setEffort(ctx context.Context, raw json.RawMessage) (*mobileModelSelection, error) {
	var params struct {
		v4MobileTarget
		mobileModelTarget
		ExpectedThrough *uint64 `json:"expectedThrough"`
		Effort          string  `json:"effort"`
	}
	if readMobileParams(raw, &params) != nil || params.ExpectedThrough == nil || !mobileReasoningKnown(params.Effort) {
		return nil, errMobileDirectoryParams
	}
	if !b.hasControlTarget(params.v4MobileTarget) || b.inputAuthorize(ctx) != nil ||
		b.eligibility != nil && !b.eligibility.allowsModel(params.ProviderID, params.ModelID) {
		return nil, errMobileModelDenied
	}
	selected, err := b.adoptedModel(ctx, params.v4MobileTarget, nil)
	if err != nil || selected == nil || selected.mobileModelTarget != params.mobileModelTarget ||
		selected.EffortControl == nil || selected.EffortControl.Through != *params.ExpectedThrough {
		return nil, errMobileModelChanged
	}
	if !slices.Contains(selected.EffortControl.Options, params.Effort) {
		return nil, errMobileModelRejected
	}
	request := struct {
		v4MobileTarget
		Expected struct {
			mobileModelTarget
			Through uint64 `json:"through"`
		} `json:"expectedModel"`
		Preferences mobileCreatePreferences `json:"modelPreferences"`
	}{v4MobileTarget: params.v4MobileTarget}
	request.Expected.mobileModelTarget = params.mobileModelTarget
	request.Expected.Through = *params.ExpectedThrough
	request.Preferences.ReasoningEffort = params.Effort
	if b.inputAuthorize(ctx) != nil {
		return nil, errMobileModelDenied
	}
	applied, err := b.updateModel(ctx, params.v4MobileTarget, params.mobileModelTarget, request)
	if err != nil {
		return nil, err
	}
	if applied.ReasoningEffort != params.Effort || b.inputAuthorize(ctx) != nil {
		return nil, errMobileModelUnknown
	}
	return applied, nil
}

func (b *mobileBusiness) updateModel(ctx context.Context, target v4MobileTarget, expected mobileModelTarget, params any) (*mobileModelSelection, error) {
	var update struct {
		Outcome string `json:"outcome"`
	}
	if err := b.callTarget(ctx, target, mobileNativeModelUpdate, params, &update); err != nil {
		if errors.Is(err, errMobileControlTarget) {
			return nil, errMobileModelDenied
		}
		var native *mobileBackendError
		if errors.As(err, &native) {
			switch native.Data.Kind {
			case "configuration_superseded":
				return nil, errMobileModelChanged
			case "invalid_params", "provider_failed":
				return nil, errMobileModelRejected
			}
		}
		return nil, errMobileModelUnknown
	}
	if update.Outcome != "adopted" && update.Outcome != "unchanged" {
		return nil, errMobileModelUnknown
	}
	model, err := b.adoptedModel(ctx, target, nil)
	if err != nil || model == nil {
		return nil, errMobileModelUnknown
	}
	if model.mobileModelTarget != expected {
		return nil, errMobileModelChanged
	}
	return model, nil
}
