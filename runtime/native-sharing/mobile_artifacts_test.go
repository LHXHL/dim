package main

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"image"
	"image/png"
	"os"
	"path/filepath"
	"testing"
	"time"
)

func TestMobileArtifactOnlyServesCompletedInScopeOutputs(t *testing.T) {
	cwd := t.TempDir()
	out := filepath.Join(cwd, "outputs")
	if err := os.Mkdir(out, 0700); err != nil {
		t.Fatal(err)
	}
	var content bytes.Buffer
	if err := png.Encode(&content, image.NewRGBA(image.Rect(0, 0, 2, 2))); err != nil {
		t.Fatal(err)
	}
	now := time.Now().Truncate(time.Millisecond)
	write := func(path string, when time.Time) {
		t.Helper()
		if err := os.WriteFile(path, content.Bytes(), 0600); err != nil {
			t.Fatal(err)
		}
		if err := os.Chtimes(path, when, when); err != nil {
			t.Fatal(err)
		}
	}
	good := filepath.Join(out, "picture.png")
	write(good, now)
	write(filepath.Join(out, "earlier.png"), now.Add(-time.Minute))
	outside := filepath.Join(cwd, "private.png")
	write(outside, now)
	_ = os.Symlink(outside, filepath.Join(out, "link.png"))
	write(filepath.Join(out, "hidden-in-code.png"), now)

	b := &mobileBusiness{
		active:           &mobileSubscription{v4MobileTarget: v4MobileTarget{"s", "main"}, cwd: cwd},
		controls:         []string{mobileArtifactCapability},
		historyAuthorize: func(context.Context) error { return nil },
	}
	stamp := uint64(now.UnixMilli())
	start, end := stamp-100, stamp+100
	facts := []v4MobileFact{
		{ID: "start", Sequence: 1, Created: &start, Kind: "turn_start", TurnID: "turn"},
		{ID: "response", Sequence: 2, Created: &stamp, Kind: "text", RequestID: "assistant",
			Delta: "Result: ![image](outputs/picture.png)\n[old](outputs/earlier.png)\n[symlink](outputs/link.png)\n[escape](outputs/../private.png)\n\x60\x60\x60\n[code](outputs/hidden-in-code.png)\n\x60\x60\x60"},
	}
	project := func() []mobileMessage {
		t.Helper()
		rows, err := mobileHistoryRows(b.active.v4MobileTarget, facts, 0)
		if err != nil {
			t.Fatal(err)
		}
		b.active.projectArtifacts(t.Context(), rows)
		return rows
	}
	if rows := project(); len(rows[0].Parts) != 1 {
		t.Fatal("unsettled assistant text published a file")
	}
	facts = append(facts, v4MobileFact{ID: "end", Sequence: 3, Created: &end, Kind: "turn_end", TurnID: "turn"})
	rows := project()
	if len(rows[0].Parts) != 2 || rows[0].Parts[1].Source == nil {
		t.Fatalf("expected just the new in-scope picture: %+v", rows[0].Parts)
	}
	id := rows[0].Parts[1].Source.FileID
	fetch := func(session string, offset int64) mobileResponse {
		t.Helper()
		params, _ := json.Marshal(map[string]any{
			"sessionId": session, "fileId": id, "length": mobileArtifactChunk, "offset": offset,
		})
		return b.respond(t.Context(), mobileRequest{ID: json.RawMessage("1"), Method: "file.fetch", Params: params})
	}
	reply := fetch("s", 0)
	chunk, ok := reply.Result.(mobileArtifactChunkReply)
	if !ok || reply.Error != nil || !chunk.EOF || chunk.Base64 != base64.StdEncoding.EncodeToString(content.Bytes()) {
		t.Fatalf("unexpected file download result: %+v", reply)
	}
	if fetch("other", 0).Error == nil || fetch("s", chunk.Total).Error == nil {
		t.Fatal("invalid session or range served bytes")
	}
	write(good, now.Add(time.Second))
	if failure := fetch("s", 0).Error; failure == nil || failure.Code != -32013 {
		t.Fatalf("changed file accepted under the old identity: %+v", failure)
	}
}

func TestMobileArtifactIsUpsertedWhenOnlyTurnEndArrivesAfterTheCheckpoint(t *testing.T) {
	cwd := t.TempDir()
	if err := os.Mkdir(filepath.Join(cwd, "outputs"), 0700); err != nil {
		t.Fatal(err)
	}
	file := filepath.Join(cwd, "outputs", "result.pdf")
	if err := os.WriteFile(file, []byte("%PDF-1.4\n%%EOF\n"), 0600); err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(file)
	if err != nil {
		t.Fatal(err)
	}
	ts := info.ModTime().UnixMilli()
	start := fmt.Sprintf(`{"id":"start","sequence":1,"create_at":%d,"type":"turn","name":"start","data":{"turn_id":"turn"}}`, ts-1)
	text := fmt.Sprintf(`{"id":"text","sequence":2,"create_at":%d,"type":"step","name":"text","data":{"request_id":"assistant","delta":"[PDF](outputs/result.pdf)"}}`, ts)
	end := fmt.Sprintf(`{"id":"end","sequence":3,"create_at":%d,"type":"turn","name":"end","data":{"turn_id":"turn"}}`, ts+1)
	b := inputTestBusiness(t, mobileInputStore{}, func(request mobileInputTestRequest) string {
		if request.Method != "session.history" {
			t.Errorf("unexpected method %s", request.Method)
			return ""
		}
		var params v4MobileHistoryParams
		if err := json.Unmarshal(request.Params, &params); err != nil {
			t.Error(err)
			return ""
		}
		events := end
		if params.After == nil {
			events = start + "," + text + "," + end
		}
		return `{"events":[` + events + `],"through":3,"nextAfter":3,"done":true}`
	})
	b.active.cwd = cwd
	b.controls = []string{mobileArtifactCapability}
	b.historyAuthorize = func(context.Context) error { return nil }
	key := bytes.Repeat([]byte{7}, 32)
	tokens := newMobileHistoryTokens(key, accountTicket{ClientDeviceID: "device"})
	b.historyTokens = &tokens
	checkpoint := tokens.seal(mobileHistoryPosition{v4MobileTarget: b.active.v4MobileTarget, After: 2})
	params, _ := json.Marshal(mobileHistorySyncParams{v4MobileTarget: b.active.v4MobileTarget, Checkpoint: checkpoint})
	reply := b.respond(t.Context(), mobileRequest{ID: json.RawMessage("1"), Method: "session.history.sync", Params: params})
	delta, ok := reply.Result.(mobileHistoryDelta)
	if !ok || reply.Error != nil || len(delta.Changes) != 1 {
		t.Fatalf("turn settlement did not publish the PDF: %+v", reply)
	}
	parts := delta.Changes[0].Message.Parts
	if len(parts) != 2 || parts[1].Type != "file" || parts[1].Name != "result.pdf" || parts[1].FileID == "" {
		t.Fatalf("terminal replay did not produce a fetchable file card: %+v", parts)
	}
}
