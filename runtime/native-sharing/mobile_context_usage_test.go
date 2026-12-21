package main

import (
	"encoding/json"
	"testing"
)

func TestMobileContextUsageUsesTheModelAtTheUsageCutoff(t *testing.T) {
	const known = `{"through":29,"contextWindow":1e4,"estimatedInputTokens":75.0}`
	const model = `{"branchId":"real-branch","through":29,"configuration":{"model":{"providerId":"route","modelId":"m"},"catalogProviderId":"catalog"}}`
	const estimate = `{"sessionId":"s","snapshot":{"providerId":"catalog","modelId":"m","usedTokens":75,"contextWindowTokens":10000,"estimated":true}}`
	const empty = `{"sessionId":"s"}`
	for _, test := range []struct {
		name, usage, read, want string
		policy                  *accountIOSEligibility
	}{
		{"exact integers", known, model, estimate, nil},
		{"restricted eligible catalog identity", known, model, estimate, &accountIOSEligibility{ProviderID: "catalog", AllowedModels: []string{"m"}}},
		{"restricted unentitled catalog identity", known, model, empty, &accountIOSEligibility{ProviderID: "route", AllowedModels: []string{"m"}}},
		{"same branch but different cutoff", known, `{"branchId":"real-branch","through":30,"configuration":{"model":{"providerId":"else","modelId":"m"}}}`, empty, nil},
		{"same cutoff on a different branch", known, `{"branchId":"different","through":29,"configuration":{"model":{"providerId":"else","modelId":"m"}}}`, empty, nil},
		{"missing adopted configuration", known, `{"branchId":"real-branch","through":29,"configuration":null}`, empty, nil},
		{"fractional estimate rounds like the native TUI", `{"through":29,"contextWindow":10000,"estimatedInputTokens":74.6}`, model, estimate, nil},
		{"negative estimate", `{"through":29,"contextWindow":10000,"estimatedInputTokens":-0.3}`, "", empty, nil},
		{"unsafe integer", `{"through":29,"contextWindow":1e16,"estimatedInputTokens":0}`, "", empty, nil},
		{"zero context window", `{"through":29,"contextWindow":0,"estimatedInputTokens":0}`, "", empty, nil},
		{"no usage yet", `{"code":-32000,"data":{"appError":"context_usage_unavailable"}}`, "", empty, nil},
	} {
		t.Run(test.name, func(t *testing.T) {
			b := inputTestBusiness(t, mobileInputStore{}, func(request mobileInputTestRequest) string {
				switch request.Method {
				case mobileNativeContextUsage:
					if string(request.Params) != `{"sessionId":"s","branchId":"real-branch"}` {
						t.Errorf("usage changed the subscription target: %s", request.Params)
					}
					return test.usage
				case mobileNativeModelGet:
					if test.read == "" {
						t.Error("called model.get for unavailable usage")
						return ""
					}
					if string(request.Params) != `{"sessionId":"s","branchId":"real-branch","through":29}` {
						t.Errorf("model read drifted from usage: %s", request.Params)
					}
					return test.read
				default:
					t.Errorf("unexpected request: %+v", request)
					return ""
				}
			})
			b.eligibility = test.policy
			result, err := b.contextUsage(t.Context(), json.RawMessage(`{"sessionId":"s"}`))
			wire, marshalErr := json.Marshal(result)
			if err != nil || marshalErr != nil || string(wire) != test.want {
				t.Fatalf("usage emitted %s, want %s: %v, %v", wire, test.want, err, marshalErr)
			}
		})
	}
}

func TestMobileTurnCompletionResetsTheUsageBeforeClientsRefresh(t *testing.T) {
	target := v4MobileTarget{"session", "main"}
	head := uint64(7)
	b := &mobileBusiness{active: &mobileSubscription{
		v4MobileTarget: target,
		history:        mobileHistoryCursor{through: &head},
		lastSequence:   head,
	}}
	b.controls = []string{mobileContextUsageCapability}
	raw := json.RawMessage(`{"sessionId":"session","branchId":"main","event":{"id":"end","sequence":8,"create_at":9,"type":"turn","name":"end","data":{"turn_id":"turn"}}}`)
	for _, count := range []int{2, 0} {
		var notices []mobileNotification
		if err := b.bufferNotice(mobileBackendMessage{Method: "session.event", Params: raw}); err != nil {
			t.Fatal(err)
		}
		if err := b.flushNotices(t.Context(), func(notice mobileNotification) error {
			notices = append(notices, notice)
			return nil
		}); err != nil {
			t.Fatal(err)
		}
		if len(notices) != count {
			t.Fatalf("unexpected replay or missing usage refresh: %+v", notices)
		}
		if count != 0 && (notices[0].Method != "event/context:reset" || notices[1].Method != "event/run:ended") {
			t.Fatalf("the phone could refresh against the old snapshot: %+v", notices)
		}
	}
}
