package main

import (
	"context"
	"encoding/json"
)

const (
	legacyHistory          = "session.history.mobile"
	legacyStoreSubmit      = "session.submit.store"
	legacyStoreAttachments = "session.submit.store.attachments"
)

func translateLegacyFeatures(features []string) {
	for i, name := range features {
		switch name {
		case legacyHistory:
			features[i] = "session.history.display.portable"
		case "session.history.mobile.forward":
			features[i] = mobileHistoryForwardFeature
		case "session.attach.mobile.approvals":
			features[i] = "session.attach.approvalReplay"
		case "session.attach.mobile.questions":
			features[i] = "session.attach.questions"
		}
	}
}

func (b *mobileBusiness) submitLegacyStore(ctx context.Context, input v4MobileSubmit, receipt *v4MobileInputReceipt) error {
	auth := input.Authorization
	if input.Mode != "queue" || auth.ReadOnly || auth.ProviderID != iosProviderID || auth.Claims.ClientPolicy.Name != iosStorePolicy {
		return errIOSMobilePolicy
	}
	var params struct {
		v4MobileInputLookup
		Text     string             `json:"text,omitempty"`
		User     *v4MobileUserInput `json:"user,omitempty"`
		Identity struct {
			Owner   string `json:"owner"`
			Issuer  string `json:"issuer"`
			Subject string `json:"subject"`
		} `json:"identity"`
	}
	params.v4MobileInputLookup, params.Text, params.User = input.v4MobileInputLookup, input.Text, input.User
	params.Identity.Owner = auth.Claims.Owner
	params.Identity.Issuer = auth.Claims.ClientPolicy.Issuer
	params.Identity.Subject = auth.Claims.ClientPolicy.Subject
	return b.call(ctx, legacyStoreSubmit, params, receipt)
}

func (b *mobileBusiness) attachTranscript(ctx context.Context, sessionID, cwd string, attached *v4MobileAttached) error {
	if !b.legacy {
		return b.call(ctx, "session.attach", v4MobileAttach{SessionID: sessionID, Cwd: cwd, Portable: true}, attached)
	}
	params := struct {
		SessionID string `json:"sessionId"`
		Cwd       string `json:"expectedCwd"`
		Mobile    bool   `json:"mobile"`
	}{sessionID, cwd, true}
	reply := struct {
		*v4MobileAttached
		Replay bool `json:"mobileApprovalReplay"`
	}{v4MobileAttached: attached}
	if err := b.call(ctx, "session.attach", params, &reply); err != nil {
		return err
	}
	attached.ApprovalReplay = reply.Replay
	return nil
}

type legacyMobileFact struct {
	v4MobileFact
	Text []string `json:"text"`
}

func (event legacyMobileFact) transcript() v4MobileFact {
	fact := event.v4MobileFact
	fact.Content = nil
	for _, text := range event.Text {
		fact.Content = append(fact.Content, v4TranscriptPart{Type: "text", Text: text})
	}
	return fact
}

func (b *mobileBusiness) readTranscript(ctx context.Context, params v4MobileHistoryParams, page *v4MobilePage) error {
	if !b.legacy {
		return b.call(ctx, "session.history.display", params, page)
	}
	params.PortableBytes = 0
	reply := struct {
		*v4MobilePage
		Items []legacyMobileFact `json:"items"`
	}{v4MobilePage: page}
	if err := b.call(ctx, legacyHistory, params, &reply); err != nil {
		return err
	}
	if reply.Items == nil {
		return errMobileHistoryIncomplete
	}
	page.Items = make([]v4MobileFact, len(reply.Items))
	for i, event := range reply.Items {
		page.Items[i] = event.transcript()
	}
	return nil
}

func decodeLegacyEvent(message mobileBackendMessage, notice *v4MobileNotice) error {
	var wire struct {
		v4MobileTarget
		Fact legacyMobileFact `json:"event"`
	}
	if json.Unmarshal(message.Params, &wire) != nil || (message.Method == "session.mobile.steer") != (wire.Fact.Kind == "steer_inserted") {
		return errMobileHistoryIncomplete
	}
	notice.v4MobileTarget, notice.Fact = wire.v4MobileTarget, wire.Fact.transcript()
	return nil
}
