package main

import (
	"context"
	"encoding/json"
	"fmt"
	"strings"
	"testing"
	"unicode/utf8"
)

func pointer[T any](value T) *T { return &value }

func mobileTestFits(t *testing.T, row mobileMessage) {
	t.Helper()
	wire, err := json.Marshal(row)
	if err != nil || len(wire)+1 > mobileReplyBytes {
		t.Fatalf("row does not fit the reply budget: %d bytes, %v", len(wire), err)
	}
}

func mobileTestPage(t *testing.T, rows ...mobileMessage) mobileLoadReply {
	t.Helper()
	b := mobileBusiness{}
	reply, _, err := b.historyPage(t.Context(), v4MobileTarget{}, mobileHistoryCursor{done: true, older: rows}, mobileHistoryLimit, nil)
	if err != nil {
		t.Fatal(err)
	}
	if len(reply.Messages) != len(rows) {
		t.Fatalf("a bounded row was dropped: %d of %d", len(reply.Messages), len(rows))
	}
	for _, row := range reply.Messages {
		mobileTestFits(t, row)
	}
	return reply
}

func mobileTestParentAnswerTree(t *testing.T) (*testMobileTree, *mobileBusiness) {
	t.Helper()
	tree, b := newTestMobileTree(t, "b")
	main := testMobileExchange(1, "early question", "early answer")
	main = append(main, testMobileUser(6, "long question"), testMobileTurn(7, "long-turn", "start"), testMobileConsumed(8, "e6"))
	for sequence := uint64(9); sequence < 139; sequence++ {
		main = append(main, testMobileText(sequence, "long-request", strings.Repeat("A", 4096)))
	}
	main = append(main, testMobileTurn(139, "long-turn", "end"))
	tree.branches["main"] = &testMobileBranch{events: main}
	tree.branches["b"] = &testMobileBranch{parent: "main", point: 139, events: append(
		[]testMobileEvent{testMobileBranchOpen(1, "main", 139)}, testMobileExchange(2, "child question", "child answer")...)}
	return tree, b
}

func TestMobileOversizedParentAnswerStillPages(t *testing.T) {
	for _, limit := range []int{80, 2} {
		t.Run(fmt.Sprintf("limit %d", limit), func(t *testing.T) {
			_, b := mobileTestParentAnswerTree(t)
			rows := testMobileWalk(t, b, limit)
			if len(rows) != 6 {
				t.Fatalf("paged rows: %d", len(rows))
			}
			var answer *mobileMessage
			for i := range rows {
				if strings.HasPrefix(testMobileRowText(rows[i]), "AAAA") {
					answer = &rows[i]
				}
			}
			if answer == nil {
				t.Fatal("the oversized parent answer is missing")
			}
			text := testMobileRowText(*answer)
			if !strings.Contains(text, "[Message truncated; full content is available on the host.]") || len(text) >= 512<<10 {
				t.Fatalf("the answer was not bounded with a notice: %d characters", len(text))
			}
			testMobileAssertTexts(t, rows[:3], "early question", "early answer", "long question")
		})
	}
}

func TestMobileOversizedRowIsBoundedAtEveryShape(t *testing.T) {
	long := strings.Repeat("A", 520<<10)
	for _, tc := range []struct {
		name  string
		parts []mobilePart
		check func(*testing.T, []mobilePart)
	}{
		{"thinking", []mobilePart{{Type: "thinking", Thinking: pointer(long)}, {Type: "text", Text: pointer("visible answer")}},
			func(t *testing.T, parts []mobilePart) {
				if parts[0].Thinking == nil || len(*parts[0].Thinking) >= len(long) ||
					!strings.Contains(*parts[0].Thinking, "[Thinking truncated; full content is available on the host.]") {
					t.Fatal("thinking was not truncated on its own")
				}
				if parts[1].Text == nil || *parts[1].Text != "visible answer" {
					t.Fatal("the answer was lost while trimming thinking")
				}
			}},
		{"user", []mobilePart{{Type: "text", Text: pointer(long)}},
			func(t *testing.T, parts []mobilePart) {
				if !strings.Contains(*parts[0].Text, "[Message truncated; full content is available on the host.]") {
					t.Fatal("the pasted message carries no truncation notice")
				}
			}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			reply := mobileTestPage(t, mobileMessage{ID: tc.name, Role: "assistant", Parts: tc.parts})
			tc.check(t, reply.Messages[0].Parts)
		})
	}
	t.Run("tool results", func(t *testing.T) {
		var parts []mobilePart
		for i := range 40 {
			content, _ := json.Marshal(strings.Repeat("r", 16<<10))
			structured := json.RawMessage(`{"type":"finished","path":"file.txt","diff":"` + strings.Repeat("d", 16<<10) + `"}`)
			parts = append(parts, mobilePart{Type: "tool_result", ToolUseID: fmt.Sprintf("call-%d", i), Content: content, Structured: structured})
		}
		reply := mobileTestPage(t, mobileMessage{ID: "results", Role: "tool_result", Parts: parts})
		if got := string(reply.Messages[0].Parts[0].Content); got != `"Additional tool output is available on the host."` {
			t.Fatalf("tool output kept its detail: %.120s", got)
		}
	})
	t.Run("multibyte", func(t *testing.T) {
		text := strings.Repeat("界", 180_000)
		reply := mobileTestPage(t, mobileMessage{ID: "wide", Role: "assistant", Parts: []mobilePart{{Type: "text", Text: &text}}})
		cut := *reply.Messages[0].Parts[0].Text
		if !utf8.ValidString(cut) || !strings.HasPrefix(cut, "界") {
			t.Fatal("truncation split a rune")
		}
	})
	t.Run("escapes", func(t *testing.T) {
		text := strings.Repeat("\"\n", 200_000)
		reply := mobileTestPage(t, mobileMessage{ID: "escaped", Role: "assistant", Parts: []mobilePart{{Type: "text", Text: &text}}})
		if !strings.HasPrefix(*reply.Messages[0].Parts[0].Text, "\"\n") {
			t.Fatal("escaped text lost its head")
		}
	})
	t.Run("attachments", func(t *testing.T) {
		file := mobilePart{Type: "file", FileID: "artifact-1", MediaType: "text/plain", Size: 7}
		reply := mobileTestPage(t, mobileMessage{ID: "artifact", Role: "assistant", Parts: []mobilePart{{Type: "text", Text: &long}, file}})
		parts := reply.Messages[0].Parts
		if len(parts) != 2 || parts[1].FileID != "artifact-1" || parts[1].MediaType != "text/plain" {
			t.Fatalf("the attachment reference was dropped: %+v", parts)
		}
	})
}

func TestMobileOversizedLiveUserMessageIsBounded(t *testing.T) {
	active := &mobileSubscription{v4MobileTarget: v4MobileTarget{"s", "b"}}
	event := v4MobileFact{
		ID: "paste", Kind: "user", Sequence: 1, Created: pointer(uint64(1)),
		Content: []v4TranscriptPart{{Type: "text", Text: strings.Repeat("P", 520<<10)}},
	}
	notification, err := active.project(event)
	if err != nil {
		t.Fatal(err)
	}
	message := notification.Params.(mobileUserNotice).Message
	mobileTestFits(t, message)
	if !strings.Contains(testMobileRowText(message), "[Message truncated; full content is available on the host.]") {
		t.Fatal("the live row carries no truncation notice")
	}
}

func TestMobileOversizedUserMessageSyncsWithoutAReset(t *testing.T) {
	target := v4MobileTarget{"s", "real-branch"}
	tokens := newMobileHistoryTokens([]byte(strings.Repeat("k", 32)), accountTicket{Generation: "g"})
	checkpoint := tokens.seal(mobileHistoryPosition{v4MobileTarget: target, After: 4})
	large, _ := json.Marshal(strings.Repeat("P", 520<<10))
	frames := make(chan mobileBackendMessage, 1)
	b := mobileBusiness{
		active: &mobileSubscription{v4MobileTarget: target}, historyTokens: &tokens, reader: frames,
		closer:           testMobileClose(func() error { return nil }),
		historyAuthorize: func(context.Context) error { return nil },
	}
	b.writer = json.NewEncoder(testMobileWrite(func(p []byte) (int, error) {
		frames <- mobileBackendMessage{ID: pointer(uint64(1)), Result: json.RawMessage(
			`{"events":[{"id":"paste","sequence":5,"create_at":5,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":` + string(large) + `}]}}}],"through":5,"nextAfter":5,"done":true}`)}
		return len(p), nil
	}))
	b.directory.call = b.call
	reply := b.respond(t.Context(), mobileRequest{Version: "2.0", ID: json.RawMessage(`1`), Method: "session.history.sync",
		Params: json.RawMessage(fmt.Sprintf(`{"sessionId":"s","branchId":"real-branch","checkpoint":%q}`, checkpoint))})
	delta, ok := reply.Result.(mobileHistoryDelta)
	if !ok || reply.Error != nil || len(delta.Changes) != 1 {
		t.Fatalf("an oversized user message was not synced: %+v", reply)
	}
	mobileTestFits(t, *delta.Changes[0].Message)
	if !strings.Contains(testMobileRowText(*delta.Changes[0].Message), "[Message truncated; full content is available on the host.]") {
		t.Fatal("the synced row carries no truncation notice")
	}
}

func TestMobileSyntheticFirstPageCursorContinues(t *testing.T) {
	tree := testMobileEditedTree(t, 1)
	tree.defaultID = "main"
	delete(tree.branches, "b")
	events := testMobileExchange(2, "earlier", "earlier answer")
	for sequence := uint64(7); sequence < 2099; sequence++ {
		events = append(events, testMobileText(sequence, "r", "x"))
	}
	tree.branches["main"].events = append(events, testMobileTurn(2099, "turn", "end"))
	b, _ := testMobileFrames(t, func(request mobileInputTestRequest) string { return tree.handle(t, request) })
	page, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 64)
	if err != nil {
		t.Fatal(err)
	}
	if len(page.Messages) != 0 || !page.HasMore || page.BeforeMessageID != mobileMessageID(v4MobileTarget{"s", "main"}, "before", "0") {
		t.Fatalf("first page is not empty with a synthetic cursor: %+v", page)
	}
	older, err := b.loadOlder(t.Context(), json.RawMessage(fmt.Sprintf(`{"sessionId":"s","beforeMessageId":%q,"limit":64}`, page.BeforeMessageID)))
	if err != nil {
		t.Fatal(err)
	}
	if len(older.Messages) != 3 || testMobileRowText(older.Messages[0]) != "earlier" ||
		testMobileRowText(older.Messages[1]) != "earlier answer" ||
		!strings.Contains(testMobileRowText(older.Messages[2]), strings.Repeat("x", 2000)) {
		t.Fatalf("the synthetic cursor does not reach the earlier conversation: %d rows", len(older.Messages))
	}
}
