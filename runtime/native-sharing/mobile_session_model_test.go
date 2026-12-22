package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"slices"
	"testing"
)

func TestMobileModelSettingsReportTheAdoptedBranchAndRejectIneligibleChanges(t *testing.T) {
	current := "first"
	b := inputTestBusiness(t, mobileInputStore{}, func(request mobileInputTestRequest) string {
		switch request.Method {
		case mobileModelQuery:
			return `{"models":[
				{"providerId":"catalog","providerName":"Dim","model":{"id":"first","name":"First","metadata":{"serviceTier":{"supported":true,"default":"priority","options":["priority","flex","custom","priority"]}}}},
				{"providerId":"catalog","providerName":"Dim","model":{"id":"second","name":"Second","metadata":{"serviceTier":{"supported":false,"options":["priority"]}}}},
				{"providerId":"catalog","providerName":"Dim","model":{"id":"excluded","name":"Excluded","metadata":{"serviceTier":{"supported":true,"options":["priority"]}}}}
			]}`
		case mobileNativeModelGet:
			preferences := `{"reasoningEffort":"high","serviceTier":"priority"}`
			if current == "second" {
				preferences = `{}`
			}
			return fmt.Sprintf(`{"branchId":"real-branch","through":32,"configuration":{"model":{"providerId":"route","modelId":%q},"catalogProviderId":"catalog","modelPreferences":%s}}`, current, preferences)
		case mobileNativeModelUpdate:
			if string(request.Params) != `{"sessionId":"s","branchId":"real-branch","providerId":"catalog","modelId":"second"}` {
				t.Error("a model change escaped its original branch or the Store catalog")
				return ""
			}
			current = "second"
			return `{"outcome":"adopted"}`
		default:
			t.Errorf("unexpected native method %s", request.Method)
			return ""
		}
	})
	b.modelQuery, b.controls = true, []string{mobileModelSelectCapability}
	b.eligibility = &accountIOSEligibility{ProviderID: "catalog", AllowedModels: []string{"first", "second"}}
	call := func(method, params string) mobileResponse {
		return b.respond(t.Context(), mobileRequest{Version: "2.0", ID: json.RawMessage("1"), Method: method, Params: json.RawMessage(params)})
	}
	expectSelection := func(model, effort, tier string) {
		t.Helper()
		response := call("model.list", `{"sessionId":"s"}`)
		list, ok := response.Result.(mobileModelList)
		want := mobileModelSelection{mobileModelTarget: mobileModelTarget{"catalog", model}, ReasoningEffort: effort, ServiceTier: tier}
		if response.Error != nil || !ok || list.Selection == nil || *list.Selection != want {
			t.Fatalf("selection for the attached branch = %+v, want %+v", response, want)
		}
		if len(list.Providers) != 1 {
			t.Fatalf("unexpected providers: %+v", list.Providers)
		}
		models := list.Providers[0].Models
		if len(models) != 2 || models[1].ServiceTier != nil {
			t.Fatalf("ineligible or unsupported service tier reached the catalog: %+v", models)
		}
		declared := models[0].ServiceTier
		if declared == nil || declared.Default != "priority" || !slices.Equal(declared.Options, []string{"priority", "flex"}) {
			t.Fatalf("service tier catalog differs from the native options: %+v", declared)
		}
	}
	expectSelection("first", "high", "priority")
	for _, request := range []string{
		`{"sessionId":"s","branchId":"stale-branch","providerId":"catalog","modelId":"second"}`,
		`{"sessionId":"s","branchId":"real-branch","providerId":"other","modelId":"first"}`,
	} {
		if response := call("session.set_model", request); response.Error == nil {
			t.Fatal("model mutation accepted outside the active, entitled branch")
		}
	}
	if response := call("session.set_model", `{"sessionId":"s","branchId":"real-branch","providerId":"catalog","modelId":"second"}`); response.Error != nil {
		t.Fatalf("could not change the attached branch model: %+v", response.Error)
	}
	expectSelection("second", "", "")
	offered := []string{mobileModelSelectCapability, mobileEffortCapability, mobilePermissionUpdateCapability}
	b.controls = negotiateMobileControls(offered, nil, &accountIOSPolicy{Name: iosStorePolicy}, true)
	if len(b.controls) != 0 {
		t.Fatalf("bound link offered settings writes: %v", b.controls)
	}
	expectSelection("second", "", "")
	if response := call("session.set_model", `{"sessionId":"s","branchId":"real-branch","providerId":"catalog","modelId":"first"}`); response.Error == nil || response.Error.Code != -32601 {
		t.Fatalf("unnegotiated model change: %+v", response)
	}
}

func TestMobileEffortUsesAdoptedOptionsAndAConditionalPreferenceUpdate(t *testing.T) {
	requested := []string{mobileModelSelectCapability, mobileEffortCapability}
	features := []string{mobileModelQuery, mobileNativeModelGet, mobileNativeModelUpdate}
	controls := negotiateMobileControls(requested, features, nil, true)
	if slices.Contains(controls, mobileEffortCapability) {
		t.Fatal("unconditional native update cannot safely change effort")
	}
	b := inputTestBusiness(t, mobileInputStore{}, func(request mobileInputTestRequest) string {
		switch request.Method {
		case mobileModelQuery:
			return `{"models":[{"providerId":"p","providerName":"Dim","model":{"id":"m","name":"M"}}]}`
		case mobileNativeModelGet:
			return `{"branchId":"real-branch","through":32,"configuration":{"model":{"providerId":"p","modelId":"m"},"modelPreferences":{"reasoningEffort":"low","serviceTier":"priority"},"capabilitySnapshot":{"capabilities":{"reasoning":true},"reasoning":{"supported":true,"effortOptions":["low","high"]}}}}`
		case mobileNativeModelUpdate:
			if string(request.Params) != `{"sessionId":"s","branchId":"real-branch","expectedModel":{"providerId":"p","modelId":"m","through":32},"modelPreferences":{"reasoningEffort":"high"}}` {
				t.Errorf("unexpected preference operation: %s", request.Params)
			}
			return `{"code":-32000,"data":{"appError":"configuration_superseded"}}`
		}
		t.Errorf("unexpected method: %s", request.Method)
		return ""
	})
	b.controls, b.modelQuery = controls, true
	const method = "session.set_reasoning_effort"
	const params = `{"sessionId":"s","branchId":"real-branch","providerId":"p","modelId":"m","expectedThrough":32,"effort":"high"}`
	if reply := callMobileControl(t, b, method, params); reply.Error == nil || reply.Error.Code != -32601 {
		t.Fatal("old backend allowed a preference update")
	}
	b.controls = negotiateMobileControls(requested, append(features, "session.model.update.expectedModel"), nil, true)
	b.eligibility = &accountIOSEligibility{ProviderID: "p", AllowedModels: []string{"m"}}
	reply := callMobileControl(t, b, "model.list", `{"sessionId":"s"}`)
	model := reply.Result.(mobileModelList).Selection
	if model.EffortControl == nil || model.EffortControl.Through != 32 || !slices.Equal(model.EffortControl.Options, []string{"low", "high"}) {
		t.Fatalf("missing branch snapshot: %+v", model)
	}
	for _, request := range []string{
		`{"sessionId":"s","branchId":"wrong","providerId":"p","modelId":"m","expectedThrough":32,"effort":"high"}`,
		`{"sessionId":"s","branchId":"real-branch","providerId":"other","modelId":"m","expectedThrough":32,"effort":"high"}`,
		`{"sessionId":"s","branchId":"real-branch","providerId":"p","modelId":"m","expectedThrough":31,"effort":"high"}`,
		`{"sessionId":"s","branchId":"real-branch","providerId":"p","modelId":"m","expectedThrough":32,"effort":"xhigh"}`,
	} {
		if callMobileControl(t, b, method, request).Error == nil {
			t.Fatal("invalid effort target accepted")
		}
	}
	if reply := callMobileControl(t, b, method, params); reply.Error == nil || reply.Error.Message != errMobileModelChanged.Error() {
		t.Fatalf("concurrent native change was not reported: %+v", reply)
	}
}

func TestMobilePermissionPresetUsesTheAttachedBranchAndRechecksReadAccess(t *testing.T) {
	reads := 0
	b := inputTestBusiness(t, mobileInputStore{}, func(request mobileInputTestRequest) string {
		switch request.Method {
		case mobileModelQuery:
			return `{"models":[]}`
		case mobileNativePermissionGet:
			if string(request.Params) != `{"sessionId":"s","branchId":"real-branch"}` {
				t.Errorf("permission request crossed its attached branch: %s", request.Params)
			}
			return `{"version":7,"policy":{"preset":"workspace-write","allowedTools":["owner-only-tool"]}}`
		default:
			t.Errorf("unexpected native method %s", request.Method)
			return ""
		}
	})
	b.modelQuery = true
	b.historyAuthorize = func(context.Context) error {
		reads++
		if reads == 2 {
			return errors.New("this grant was revoked during the read")
		}
		return nil
	}
	request := mobileRequest{Version: "2.0", ID: json.RawMessage("1"), Method: "model.list", Params: json.RawMessage(`{"sessionId":"s"}`)}
	if reply := b.respond(t.Context(), request); reply.Error != nil || reply.Result.(mobileModelList).PermissionPreset != "" || reads != 0 {
		t.Fatalf("unnegotiated permission preset was returned: %+v, %d access checks", reply, reads)
	}
	b.controls = []string{mobilePermissionPresetCapability}
	if reply := b.respond(t.Context(), request); reply.Error == nil || reads != 2 {
		t.Fatalf("permission read succeeded after revocation: %+v, %d access checks", reply, reads)
	}
	if reply := b.respond(t.Context(), request); reply.Error != nil || reply.Result.(mobileModelList).PermissionPreset != "workspace-write" || reads != 4 {
		t.Fatalf("attached, authorized permission read failed: %+v, %d access checks", reply, reads)
	}
}
