package main

import (
	"context"
	"encoding/json"
	"fmt"
	"strconv"
	"strings"
	"testing"
)

type testMobileEvent struct {
	sequence uint64
	wire     string
}

func testMobileUser(sequence uint64, text string) testMobileEvent {
	return testMobileEvent{sequence, fmt.Sprintf(
		`{"id":"e%d","sequence":%d,"create_at":%d,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":%q}]}}}`,
		sequence, sequence, sequence, text,
	)}
}

func testMobileTurn(sequence uint64, turn, name string) testMobileEvent {
	return testMobileEvent{sequence, fmt.Sprintf(
		`{"id":"e%d","sequence":%d,"create_at":%d,"type":"turn","name":%q,"data":{"turn_id":%q}}`,
		sequence, sequence, sequence, name, turn,
	)}
}

func testMobileText(sequence uint64, request, delta string) testMobileEvent {
	return testMobileEvent{sequence, fmt.Sprintf(
		`{"id":"e%d","sequence":%d,"create_at":%d,"type":"step","name":"text","data":{"request_id":%q,"delta":%q}}`,
		sequence, sequence, sequence, request, delta,
	)}
}

func testMobileExchange(start uint64, question, answer string) []testMobileEvent {
	input := fmt.Sprintf("input-%d", start)
	turn := fmt.Sprintf("turn-%d", start)
	request := fmt.Sprintf("request-%d", start)
	return []testMobileEvent{
		{start, fmt.Sprintf(`{"id":%q,"sequence":%d,"create_at":%d,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":%q}]},"mode":"queue"}}`, input, start, start, question)},
		{start + 1, fmt.Sprintf(`{"id":"turn-start-%d","sequence":%d,"create_at":%d,"type":"turn","name":"start","data":{"turn_id":%q}}`, start, start+1, start+1, turn)},
		{start + 2, fmt.Sprintf(`{"id":"consumed-%d","sequence":%d,"create_at":%d,"type":"input","name":"consumed","data":{"input_id":%q}}`, start, start+2, start+2, input)},
		{start + 3, fmt.Sprintf(`{"id":"text-%d","sequence":%d,"create_at":%d,"type":"step","name":"text","data":{"request_id":%q,"delta":%q}}`, start, start+3, start+3, request, answer)},
		{start + 4, fmt.Sprintf(`{"id":"turn-end-%d","sequence":%d,"create_at":%d,"type":"turn","name":"end","data":{"turn_id":%q}}`, start, start+4, start+4, turn)},
	}
}

func testMobileBranchOpen(sequence uint64, parent string, cut uint64) testMobileEvent {
	return testMobileEvent{sequence, fmt.Sprintf(
		`{"id":"open-%s-%d","sequence":%d,"create_at":%d,"type":"branch","name":"start","data":{"parent":%q,"createEvent":%d}}`,
		parent, sequence, sequence, sequence, parent, cut,
	)}
}

func testMobileConsumed(sequence uint64, input string) testMobileEvent {
	return testMobileEvent{sequence, fmt.Sprintf(
		`{"id":"consumed-at-%d","sequence":%d,"create_at":%d,"type":"input","name":"consumed","data":{"input_id":%q}}`,
		sequence, sequence, sequence, input,
	)}
}

func testMobileDefaultEvent(branch string) mobileBackendMessage {
	return mobileBackendMessage{Method: "session.event", Params: json.RawMessage(fmt.Sprintf(
		`{"sessionId":"s","branchId":"main","event":{"id":"default-%s","sequence":4,"create_at":4,"type":"branch","name":"default","data":{"branch":%q}}}`,
		branch, branch,
	))}
}

type testMobileBranch struct {
	parent string
	point  uint64
	events []testMobileEvent
}

type testMobileTree struct {
	branches  map[string]*testMobileBranch
	defaultID string
	attached  string
	workspace string
	running   bool
	calls     []string
}

func newTestMobileTree(t *testing.T, defaultID string) (*testMobileTree, *mobileBusiness) {
	t.Helper()
	tree := &testMobileTree{branches: make(map[string]*testMobileBranch), defaultID: defaultID, workspace: t.TempDir()}
	b, _ := testMobileFrames(t, func(request mobileInputTestRequest) string { return tree.handle(t, request) })
	return tree, b
}

func testMobileEditedTree(t *testing.T, cut uint64) *testMobileTree {
	t.Helper()
	tree := &testMobileTree{defaultID: "b", workspace: t.TempDir(), branches: map[string]*testMobileBranch{}}
	tree.branches["main"] = &testMobileBranch{events: testMobileExchange(1, "root", "root answer")}
	tree.branches["b"] = &testMobileBranch{
		parent: "main", point: cut,
		events: append([]testMobileEvent{testMobileBranchOpen(1, "main", cut)}, testMobileExchange(2, "edited", "edited answer")...),
	}
	return tree
}

func testMobileLongTurn(t *testing.T, end uint64) *testMobileTree {
	t.Helper()
	tree := testMobileEditedTree(t, end)
	events := []testMobileEvent{testMobileUser(1, "previous"), testMobileTurn(2, "turn", "start"), testMobileConsumed(3, "e1")}
	for sequence := uint64(4); sequence < end; sequence++ {
		events = append(events, testMobileText(sequence, "r", "x"))
	}
	tree.branches["main"].events = append(events, testMobileTurn(end, "turn", "end"))
	return tree
}

func (tree *testMobileTree) head(id string) uint64 {
	branch := tree.branches[id]
	if branch == nil || len(branch.events) == 0 {
		return 0
	}
	return branch.events[len(branch.events)-1].sequence
}

func (tree *testMobileTree) handle(t *testing.T, request mobileInputTestRequest) string {
	t.Helper()
	tree.calls = append(tree.calls, request.Method)
	switch request.Method {
	case "session.catalog":
		return fmt.Sprintf(`{"sessions":[{"sessionId":"s","cwd":%q,"createdAt":1,"updatedAt":2,"closed":false,"running":%t,"pendingApprovalCount":0,"pendingQuestionCount":0}]}`, tree.workspace, tree.running)
	case "session.attach":
		tree.attached = tree.defaultID
		return fmt.Sprintf(`{"sessionId":"s","cwd":%q,"defaultBranch":{"branchId":%q,"sequence":%d}}`, tree.workspace, tree.defaultID, tree.head(tree.defaultID))
	case "session.branches":
		var entries []string
		for id, branch := range tree.branches {
			entry := fmt.Sprintf(`{"branchId":%q`, id)
			if branch.parent != "" {
				entry += fmt.Sprintf(`,"parentBranchId":%q,"branchPoint":%d`, branch.parent, branch.point)
			}
			entries = append(entries, entry+"}")
		}
		return fmt.Sprintf(`{"branches":[%s],"defaultBranchId":%q}`, strings.Join(entries, ","), tree.defaultID)
	case "session.history":
		return tree.historyPage(t, request)
	case "session.detach":
		return "{}"
	default:
		t.Errorf("unexpected backend method: %s %s", request.Method, request.Params)
		return ""
	}
}

func (tree *testMobileTree) historyPage(t *testing.T, request mobileInputTestRequest) string {
	t.Helper()
	var params v4MobileHistoryParams
	if err := json.Unmarshal(request.Params, &params); err != nil {
		t.Errorf("invalid history request: %s", request.Params)
		return ""
	}
	branch := tree.branches[params.BranchID]
	if branch == nil {
		t.Errorf("history requested an unlisted branch: %s", request.Params)
		return ""
	}
	if params.BranchID != tree.attached && (params.Through == nil || !tree.recordedCut(params.BranchID, *params.Through)) {
		t.Errorf("inherited branch %s read without the cut its child recorded: %s", params.BranchID, request.Params)
		return ""
	}
	through := tree.head(params.BranchID)
	if params.Through != nil {
		through = *params.Through
	}
	limit := max(params.Limit, 1)
	if params.After != nil {
		var selected []testMobileEvent
		for _, event := range branch.events {
			if event.sequence > *params.After && event.sequence <= through && len(selected) < limit {
				selected = append(selected, event)
			}
		}
		next := *params.After
		if len(selected) != 0 {
			next = selected[len(selected)-1].sequence
		}
		return testMobileHistoryJSON(through, selected, next, nil, next == through)
	}
	window := uint64(1)
	if params.LatestTurn {
		window = tree.turnWindow(params.BranchID, through)
	}
	top := through
	if params.Before != nil {
		top = min(*params.Before-1, through)
	}
	var selected []testMobileEvent
	if top >= window {
		for _, event := range branch.events {
			if event.sequence >= window && event.sequence <= top {
				selected = append(selected, event)
			}
		}
		if len(selected) > limit {
			selected = selected[len(selected)-limit:]
		}
	}
	var nextBefore *uint64
	if len(selected) != 0 {
		first := selected[0].sequence
		nextBefore = &first
	}
	nextAfter := through
	if len(selected) != 0 {
		nextAfter = selected[len(selected)-1].sequence
	}
	return testMobileHistoryJSON(through, selected, nextAfter, nextBefore, nextBefore == nil || *nextBefore <= window)
}

func (tree *testMobileTree) recordedCut(parent string, point uint64) bool {
	for _, branch := range tree.branches {
		if branch.parent == parent && branch.point == point {
			return true
		}
	}
	return false
}

func (tree *testMobileTree) turnWindow(branch string, through uint64) uint64 {
	var events []productEvent
	for _, event := range tree.branches[branch].events {
		var parsed productEvent
		if json.Unmarshal([]byte(event.wire), &parsed) == nil {
			events = append(events, parsed)
		}
	}
	start := uint64(0)
	for _, event := range events {
		if event.Sequence > through {
			break
		}
		if event.Type == "turn" && event.Name == "start" {
			start = event.Sequence
		}
	}
	if start == 0 {
		return 1
	}
	window := start
	last := uint64(0)
	for _, event := range events {
		if event.Sequence <= start && event.Type == "input" && event.Name == "message" {
			last = event.Sequence
		}
	}
	if last != 0 && last < window {
		window = last
	}
	return window
}

func testMobileHistoryJSON(through uint64, events []testMobileEvent, nextAfter uint64, nextBefore *uint64, done bool) string {
	wires := make([]string, 0, len(events))
	for _, event := range events {
		wires = append(wires, event.wire)
	}
	before := "null"
	if nextBefore != nil {
		before = strconv.FormatUint(*nextBefore, 10)
	}
	return fmt.Sprintf(`{"events":[%s],"through":%d,"nextAfter":%d,"nextBefore":%s,"done":%t}`,
		strings.Join(wires, ","), through, nextAfter, before, done)
}

type testMobileWrite func([]byte) (int, error)

func (w testMobileWrite) Write(p []byte) (int, error) { return w(p) }

type testMobileClose func() error

func (c testMobileClose) Close() error { return c() }

func testMobileFrames(t *testing.T, handle func(mobileInputTestRequest) string) (*mobileBusiness, chan mobileBackendMessage) {
	t.Helper()
	frames := make(chan mobileBackendMessage, 8)
	store := newMobileInputStore(t.TempDir(), accountTicket{Generation: "frames"})
	approve := func(context.Context) error { return nil }
	b := &mobileBusiness{
		reader: frames, closer: testMobileClose(func() error { return nil }), mobileRead: true,
		input: &store, historyAuthorize: approve, inputAuthorize: approve,
	}
	b.writer = json.NewEncoder(testMobileWrite(func(p []byte) (int, error) {
		var request mobileInputTestRequest
		if err := json.Unmarshal(p, &request); err != nil {
			t.Errorf("invalid backend request: %s", p)
			return len(p), nil
		}
		raw := handle(request)
		if raw != "" {
			reply := mobileBackendMessage{Version: "2.0", ID: &request.ID, Result: json.RawMessage(raw)}
			if strings.HasPrefix(raw, `{"code":`) {
				reply.Error, reply.Result = reply.Result, nil
			}
			frames <- reply
		}
		return len(p), nil
	}))
	b.directory.call = b.call
	return b, frames
}

func testMobileRowText(row mobileMessage) string {
	var parts []string
	for _, part := range row.Parts {
		if part.Text != nil {
			parts = append(parts, *part.Text)
		}
	}
	return strings.Join(parts, "")
}

func testMobileAssertTexts(t *testing.T, rows []mobileMessage, want ...string) {
	t.Helper()
	var got []string
	for _, row := range rows {
		if row.Role == "user" || row.Role == "assistant" {
			got = append(got, testMobileRowText(row))
		}
	}
	if strings.Join(got, "\n") != strings.Join(want, "\n") {
		t.Fatalf("rows are not the inherited transcript:\n got %q\nwant %q", got, want)
	}
}

func testMobileAssertOrder(t *testing.T, rows []mobileMessage) {
	t.Helper()
	seen := make(map[string]bool, len(rows))
	for i, row := range rows {
		if i > 0 && rows[i-1].OrderKey >= row.OrderKey {
			t.Fatalf("order keys are not ascending: %q then %q", rows[i-1].OrderKey, row.OrderKey)
		}
		if seen[row.ID] {
			t.Fatalf("duplicate message %q", row.ID)
		}
		seen[row.ID] = true
	}
}

func testMobileWalk(t *testing.T, b *mobileBusiness, limit int) []mobileMessage {
	t.Helper()
	reply, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, limit)
	if err != nil {
		t.Fatal(err)
	}
	rows := reply.Messages
	for page := 0; reply.HasMore; page++ {
		if page == 400 {
			t.Fatal("paging did not finish")
		}
		next, err := b.loadOlder(t.Context(), json.RawMessage(fmt.Sprintf(`{"sessionId":"s","beforeMessageId":%q}`, reply.BeforeMessageID)))
		if err != nil {
			next, err = b.loadOlder(t.Context(), json.RawMessage(fmt.Sprintf(`{"sessionId":"s","beforeMessageId":%q}`, reply.BeforeMessageID)))
		}
		if err != nil {
			t.Fatal(err)
		}
		rows = append(next.Messages, rows...)
		reply = next
	}
	return rows
}

func TestMobileInheritedHistoryReadsTheParentUpToTheCut(t *testing.T) {
	tree, b := newTestMobileTree(t, "b")
	main := testMobileExchange(1, "old question", "old answer")
	main = append(main, testMobileExchange(6, "kept question", "kept answer")...)
	main = append(main, testMobileExchange(11, "replaced question", "old round")...)
	tree.branches["main"] = &testMobileBranch{events: main}
	tree.branches["b"] = &testMobileBranch{parent: "main", point: 10, events: testMobileExchange(1, "edited question", "new answer")}
	rows := testMobileWalk(t, b, 3)
	testMobileAssertTexts(t, rows,
		"old question", "old answer", "kept question", "kept answer", "edited question", "new answer")
	testMobileAssertOrder(t, rows)
	for _, row := range rows {
		if text := testMobileRowText(row); text == "replaced question" || text == "old round" {
			t.Fatalf("history leaked the replaced round: %q", text)
		}
	}
}

func TestMobileInheritedHistorySkipsZeroCuts(t *testing.T) {
	tree, b := newTestMobileTree(t, "second")
	main := testMobileExchange(1, "root question", "root answer")
	main = append(main, testMobileExchange(6, "kept question", "kept answer")...)
	main = append(main, testMobileExchange(11, "replaced once", "old round")...)
	tree.branches["main"] = &testMobileBranch{events: main}
	tree.branches["first"] = &testMobileBranch{parent: "main", point: 10, events: testMobileExchange(1, "first edit", "first answer")}
	tree.branches["second"] = &testMobileBranch{parent: "first", point: 0, events: testMobileExchange(1, "second edit", "second answer")}
	rows := testMobileWalk(t, b, 80)
	testMobileAssertTexts(t, rows,
		"root question", "root answer", "kept question", "kept answer", "second edit", "second answer")
	testMobileAssertOrder(t, rows)
}

func TestMobileInheritedInputsFollowConsumedAcrossSegments(t *testing.T) {
	tree, b := newTestMobileTree(t, "b")
	main := []testMobileEvent{
		{1, `{"id":"dup","sequence":1,"create_at":1,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":"parent kept"}]},"mode":"queue"}}`},
		testMobileConsumed(2, "dup"),
		{3, `{"id":"pending","sequence":3,"create_at":3,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":"parent pending"}]},"mode":"queue"}}`},
		testMobileTurn(4, "t", "start"),
		{5, `{"id":"steer","sequence":5,"create_at":5,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":"parent steer"}]},"mode":"steer"}}`},
		testMobileConsumed(6, "steer"),
		testMobileText(7, "r", "parent answer"),
		testMobileTurn(8, "t", "end"),
	}
	child := []testMobileEvent{{1, `{"id":"del","sequence":1,"create_at":1,"type":"input","name":"deleted","data":{"input_id":"dup"}}`}}
	child = append(child, testMobileExchange(2, "edited", "edited answer")...)
	tree.branches["main"] = &testMobileBranch{events: main}
	tree.branches["b"] = &testMobileBranch{parent: "main", point: 8, events: child}
	rows := testMobileWalk(t, b, 80)
	testMobileAssertTexts(t, rows, "parent kept", "parent steer", "parent answer", "edited", "edited answer")
	testMobileAssertOrder(t, rows)
	count := 0
	for _, row := range rows {
		if testMobileRowText(row) == "parent kept" {
			count++
		}
	}
	if count != 1 {
		t.Fatalf("the inherited row was shown %d times", count)
	}
}

func TestMobileRootSnapshotGapFailsWithoutInstallingTheStaleSnapshot(t *testing.T) {
	tree := testMobileEditedTree(t, 5)
	tree.defaultID = "main"
	b, _ := testMobileFrames(t, func(request mobileInputTestRequest) string {
		if request.Method != "session.attach" {
			return tree.handle(t, request)
		}
		stale := tree.handle(t, request)
		tree.defaultID = "b"
		return stale
	})
	if _, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 80); err != errMobileHistoryIncomplete {
		t.Fatalf("a stale snapshot opened: %v", err)
	}
	if b.active != nil {
		t.Fatalf("a stale snapshot was installed: %+v", b.active)
	}
}

func TestMobileSlowAncestorSkipsWithoutClosing(t *testing.T) {
	tree := testMobileEditedTree(t, 5)
	b, _ := testMobileFrames(t, func(request mobileInputTestRequest) string {
		if request.Method == "session.history" && strings.Contains(string(request.Params), `"branchId":"main"`) {
			t.Errorf("the ancestor was read with no reply reserve left: %s", request.Params)
		}
		return tree.handle(t, request)
	})
	closed := false
	b.closer = testMobileClose(func() error { closed = true; return nil })
	ctx, cancel := context.WithTimeout(t.Context(), mobileHistoryReplyReserve)
	defer cancel()
	reply, err := b.loadSession(ctx, mobileLoadParams{SessionID: "s"}, 80)
	if err != nil {
		t.Fatal(err)
	}
	if closed {
		t.Fatal("skipping a slow ancestor closed the backend")
	}
	if len(reply.Messages) == 0 || !reply.HasMore {
		t.Fatalf("the current segment was not opened: %+v", reply)
	}
}

func TestMobileAncestorReadErrorsHaveTwoKinds(t *testing.T) {
	t.Run("rpc error degrades", func(t *testing.T) {
		tree := testMobileEditedTree(t, 5)
		detaches := 0
		b, _ := testMobileFrames(t, func(request mobileInputTestRequest) string {
			if request.Method == "session.history" && strings.Contains(string(request.Params), `"branchId":"main"`) {
				return `{"code":-32000,"message":"retry"}`
			}
			if request.Method == "session.detach" {
				detaches++
			}
			return tree.handle(t, request)
		})
		reply, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 80)
		if err != nil || !reply.HasMore || len(reply.Messages) == 0 {
			t.Fatalf("an RPC error closed the current segment: %+v %v", reply, err)
		}
		if detaches != 0 {
			t.Fatalf("a degraded open detached the session: %d", detaches)
		}
	})
	for _, scenario := range []string{"closed", "cancel", "unexpected"} {
		t.Run(scenario, func(t *testing.T) {
			tree := testMobileEditedTree(t, 5)
			ctx, cancel := context.WithCancel(t.Context())
			detaches := 0
			var frames chan mobileBackendMessage
			b, wire := testMobileFrames(t, func(request mobileInputTestRequest) string {
				if request.Method == "session.detach" {
					detaches++
				}
				if request.Method == "session.history" && strings.Contains(string(request.Params), `"branchId":"main"`) {
					switch scenario {
					case "closed":
						close(frames)
					case "cancel":
						cancel()
					case "unexpected":
						id := uint64(700)
						frames <- mobileBackendMessage{ID: &id, Result: json.RawMessage("{}")}
					}
					return ""
				}
				return tree.handle(t, request)
			})
			frames = wire
			if _, err := b.loadSession(ctx, mobileLoadParams{SessionID: "s"}, 80); err != errMobileBackendRead {
				t.Fatalf("%s: err=%v", scenario, err)
			}
			if b.active != nil || detaches != 0 {
				t.Fatalf("%s: active=%v detaches=%d", scenario, b.active != nil, detaches)
			}
		})
	}
}

func TestMobileMoveWhileAuthorizingWritesNothing(t *testing.T) {
	for _, method := range []string{"session.send_input", "session.steer", "session.cancel", "session.set_model", "session.set_permission_preset", "session.set_goal_mode"} {
		t.Run(method, func(t *testing.T) {
			tree := testMobileEditedTree(t, 5)
			var frames chan mobileBackendMessage
			writes := 0
			b, wire := testMobileFrames(t, func(request mobileInputTestRequest) string {
				switch request.Method {
				case "session.submit", "session.stop", "session.model.update", "session.permission.update",
					"session.goal.set", "session.goal.pause", "session.goal.resume":
					writes++
					t.Errorf("write %s reached the old branch", request.Method)
					return `{}`
				case "session.methods":
					return `{"methods":[{"name":"session.goal.get","mutating":false},{"name":"session.goal.set","mutating":true},{"name":"session.goal.pause","mutating":true},{"name":"session.goal.resume","mutating":true}]}`
				case "session.goal.get":
					return `{"branchId":"b","through":"5","goal":null}`
				case "session.permission.get":
					return `{"version":1,"policy":{"preset":"read-only"}}`
				}
				return tree.handle(t, request)
			})
			frames = wire
			b.controls = []string{mobileSteerCapability, mobileCancelCapability, mobileModelSelectCapability, mobilePermissionUpdateCapability, mobileGoalCapability}
			if _, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 80); err != nil {
				t.Fatal(err)
			}
			if method == "session.set_permission_preset" {
				b.active.permission = &mobilePermissionLimit{version: 1, rank: 2}
			}
			b.inputAuthorize = func(context.Context) error {
				frames <- testMobileDefaultEvent("c")
				return nil
			}
			raw := `{"sessionId":"s","branchId":"b"}`
			switch method {
			case "session.send_input":
				raw = fmt.Sprintf(`{"target":{"sessionId":"s","branchId":"b"},"clientMessageId":%q,"message":"mobile"}`, fixtureInputID)
			case "session.steer":
				raw = `{"sessionId":"s","branchId":"b","clientMessageId":"insert","message":"hello"}`
			case "session.set_model":
				raw = `{"sessionId":"s","branchId":"b","providerId":"p","modelId":"m"}`
			case "session.set_permission_preset":
				raw = `{"sessionId":"s","branchId":"b","expectedVersion":1,"preset":"workspace-write"}`
			case "session.set_goal_mode":
				raw = `{"sessionId":"s","branchId":"b","mode":"goal","status":"none","currentGoal":"","objective":"go"}`
			}
			reply := b.respond(t.Context(), mobileRequest{Method: method, Params: json.RawMessage(raw)})
			if writes != 0 {
				t.Fatalf("%s wrote after the default moved: %+v", method, reply)
			}
		})
	}
}

func TestMobileAttachmentImportMoveWritesNothing(t *testing.T) {
	tree := testMobileEditedTree(t, 5)
	var frames chan mobileBackendMessage
	submits := 0
	b, wire := testMobileFrames(t, func(request mobileInputTestRequest) string {
		if request.Method == "session.submit" {
			submits++
			return `{"code":-32000,"message":"unexpected"}`
		}
		return tree.handle(t, request)
	})
	frames = wire
	b.attachments = &mobileAttachmentStore{dir: t.TempDir()}
	if _, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 80); err != nil {
		t.Fatal(err)
	}
	nativeID, err := b.input.operationID(fixtureInputID, false)
	if err != nil {
		t.Fatal(err)
	}
	id := mobileAttachmentID(nativeID, 0)
	ref := mobileInputAttachment{ID: id, Name: "notes.txt", MediaType: "text/plain", Size: 5}
	target := mobileInputTarget{SessionID: "s", BranchID: "b"}
	importing := v4MobileTarget{"s", "b"}
	record := mobileAttachmentRecord{
		Slot:   mobileAttachmentSlot{Operation: nativeID, Index: 0, Target: target, Ref: ref, Digest: "sha256:" + strings.Repeat("0", 64)},
		Offset: 5, Staged: true, Importing: &importing,
		Imported: &mobileNativeFile{Path: "notes.txt"},
	}
	if err := b.attachments.save(record); err != nil {
		t.Fatal(err)
	}
	authorizations := 0
	b.inputAuthorize = func(context.Context) error {
		authorizations++
		if authorizations == 2 {
			frames <- testMobileDefaultEvent("c")
		}
		return nil
	}
	raw := fmt.Sprintf(`{"target":{"sessionId":"s","branchId":"b"},"clientMessageId":%q,"message":"with file","attachments":[{"uploadId":%q,"name":"notes.txt","mediaType":"text/plain","size":5}]}`, fixtureInputID, id)
	response := b.respond(t.Context(), mobileRequest{Version: "2.0", ID: json.RawMessage(`1`), Method: "session.send_input", Params: json.RawMessage(raw)})
	if response.Error != nil {
		t.Fatalf("attachment move response: %s", response.Error.Message)
	}
	reply, _ := response.Result.(mobileInputReply)
	if reply.State != "notWritten" || reply.Reason != "target_changed" || submits != 0 {
		t.Fatalf("the attachment import wrote to the old branch: %+v submits=%d", reply, submits)
	}
}

func TestMobileLongTurnPagingSurvivesReadBudgets(t *testing.T) {
	for _, end := range []uint64{2050, 4200} {
		t.Run(fmt.Sprint(end), func(t *testing.T) {
			tree := testMobileLongTurn(t, end)
			b, _ := testMobileFrames(t, func(request mobileInputTestRequest) string { return tree.handle(t, request) })
			rows := testMobileWalk(t, b, 80)
			testMobileAssertOrder(t, rows)
			if len(rows) != 4 || len(testMobileRowText(rows[1])) != int(end)-4 {
				var lengths []int
				for _, row := range rows {
					lengths = append(lengths, len(testMobileRowText(row)))
				}
				t.Fatalf("end=%d lengths=%v", end, lengths)
			}
		})
	}
}

func TestMobileLongTurnRecoversAfterAFailedFirstAncestorRead(t *testing.T) {
	tree := testMobileLongTurn(t, 2050)
	failed := false
	b, _ := testMobileFrames(t, func(request mobileInputTestRequest) string {
		if !failed && request.Method == "session.history" && strings.Contains(string(request.Params), `"branchId":"main"`) {
			failed = true
			return `{"code":-32000,"message":"retry"}`
		}
		return tree.handle(t, request)
	})
	reply, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 80)
	if err != nil || !reply.HasMore {
		t.Fatalf("open: %+v %v", reply, err)
	}
	rows := reply.Messages
	name := reply.BeforeMessageID
	for page := 0; reply.HasMore; page++ {
		if page == 40 {
			t.Fatal("the failed first ancestor read never recovered")
		}
		next, err := b.loadOlder(t.Context(), json.RawMessage(fmt.Sprintf(`{"sessionId":"s","beforeMessageId":%q}`, name)))
		if err != nil {
			continue
		}
		rows = append(next.Messages, rows...)
		reply, name = next, next.BeforeMessageID
	}
	if len(rows) != 4 || len(testMobileRowText(rows[1])) != 2046 {
		t.Fatalf("recovered lengths: %d", len(rows))
	}
}

func TestMobileOversizedPartialPageAdvances(t *testing.T) {
	tree := testMobileEditedTree(t, 200)
	var events []testMobileEvent
	for j := range 10 {
		events = append(events, testMobileExchange(uint64(1+j*5), strings.Repeat("x", 330000), "answer")...)
	}
	events = append(events, testMobileExchange(51, "previous", "")[:3]...)
	for i := uint64(54); i < 200; i++ {
		events = append(events, testMobileText(i, "r", "x"))
	}
	tree.branches["main"].events = append(events, testMobileTurn(200, "turn-51", "end"))
	b, _ := testMobileFrames(t, func(request mobileInputTestRequest) string { return tree.handle(t, request) })
	rows := testMobileWalk(t, b, 80)
	if len(rows) != 24 {
		t.Fatalf("large partial page returned %d rows", len(rows))
	}
	testMobileAssertOrder(t, rows)
}

func TestMobileLongRunningRootReportsRunning(t *testing.T) {
	tree := testMobileLongTurn(t, 2100)
	tree.defaultID = "main"
	delete(tree.branches, "b")
	tree.branches["main"].events = tree.branches["main"].events[:2099]
	b, _ := testMobileFrames(t, func(request mobileInputTestRequest) string { return tree.handle(t, request) })
	reply, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 80)
	if err != nil {
		t.Fatal(err)
	}
	if reply.Session.Execution != "running" {
		t.Fatalf("open turn reported %q", reply.Session.Execution)
	}
}

func TestMobileDefaultMovesDuringReadsReturnNoStaleSuccess(t *testing.T) {
	t.Run("detach", func(t *testing.T) {
		tree := testMobileEditedTree(t, 5)
		var frames chan mobileBackendMessage
		b, wire := testMobileFrames(t, func(request mobileInputTestRequest) string {
			if request.Method == "session.detach" && strings.Contains(string(request.Params), "other") {
				frames <- testMobileDefaultEvent("main")
				tree.defaultID = "main"
			}
			return tree.handle(t, request)
		})
		frames = wire
		b.active = &mobileSubscription{v4MobileTarget: v4MobileTarget{"other", "main"}}
		b.holdDefault("other", "main")
		reply, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s", IncludeTarget: true}, 80)
		if err == nil && reply.BranchID != tree.defaultID {
			t.Fatalf("returned %s while the default was %s", reply.BranchID, tree.defaultID)
		}
	})
	t.Run("load older authorization", func(t *testing.T) {
		tree := testMobileEditedTree(t, 5)
		b, frames := testMobileFrames(t, func(request mobileInputTestRequest) string { return tree.handle(t, request) })
		b.controls = []string{mobileArtifactCapability}
		if _, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 1); err != nil {
			t.Fatal(err)
		}
		checks := 0
		b.historyAuthorize = func(context.Context) error {
			checks++
			if checks == 2 {
				frames <- testMobileDefaultEvent("main")
			}
			return nil
		}
		_, err := b.loadOlder(t.Context(), json.RawMessage(fmt.Sprintf(`{"sessionId":"s","beforeMessageId":%q}`, b.active.history.name)))
		if checks != 2 || err != errMobileHistoryCursor || len(frames) != 0 {
			t.Fatalf("checks=%d err=%v queued=%d", checks, err, len(frames))
		}
	})
	t.Run("mounted sync last check", func(t *testing.T) {
		tree := testMobileEditedTree(t, 5)
		tree.defaultID = "b"
		tokens := newMobileHistoryTokens([]byte("sync"), accountTicket{Generation: "window"})
		b, frames := testMobileFrames(t, func(request mobileInputTestRequest) string { return tree.handle(t, request) })
		b.historyTokens = &tokens
		load, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s", IncludeCheckpoint: true}, 80)
		if err != nil {
			t.Fatal(err)
		}
		tree.branches["b"].events = append(tree.branches["b"].events, testMobileUser(tree.head("b")+1, "old update"))
		checks := 0
		b.historyAuthorize = func(context.Context) error {
			checks++
			if checks == 2 {
				tree.defaultID = "main"
				frames <- testMobileDefaultEvent("main")
			}
			return nil
		}
		params := mobileHistorySyncParams{v4MobileTarget: b.active.v4MobileTarget, Checkpoint: load.Checkpoint}
		raw, _ := json.Marshal(params)
		result, err := b.historySync(t.Context(), raw)
		if checks != 2 || err != nil {
			t.Fatalf("checks=%d err=%v", checks, err)
		}
		if _, ok := result.(mobileHistoryDelta); ok {
			t.Fatalf("mounted sync returned the old branch: %+v", result)
		}
		if reset, ok := result.(mobileHistoryReset); !ok || reset.Reason != "target_changed" {
			t.Fatalf("mounted sync result: %+v", result)
		}
	})
}

func TestMobileCheckpointOrderSeparatesOldProjections(t *testing.T) {
	for _, branch := range []string{"main", "b"} {
		t.Run(branch, func(t *testing.T) {
			tree := testMobileEditedTree(t, 5)
			tree.defaultID, tree.attached = branch, branch
			tokens := newMobileHistoryTokens([]byte("order"), accountTicket{Generation: "checkpoint"})
			b, _ := testMobileFrames(t, func(request mobileInputTestRequest) string { return tree.handle(t, request) })
			b.historyTokens = &tokens
			target := v4MobileTarget{"s", branch}
			params := mobileHistorySyncParams{v4MobileTarget: target, Checkpoint: tokens.seal(mobileHistoryPosition{v4MobileTarget: target, After: tree.head(branch)})}
			raw, _ := json.Marshal(params)
			result, err := b.historySync(t.Context(), raw)
			if err != nil {
				t.Fatal(err)
			}
			if branch == "main" {
				if _, ok := result.(mobileHistoryDelta); !ok {
					t.Fatalf("root checkpoint reset: %+v", result)
				}
			} else if reset, ok := result.(mobileHistoryReset); !ok || reset.Reason != "projection_changed" {
				t.Fatalf("child checkpoint mixed orders: %+v", result)
			}
		})
	}
}

func testMobileOlder(t *testing.T, b *mobileBusiness, before string, limit int) (mobileLoadReply, error) {
	t.Helper()
	return b.loadOlder(t.Context(), json.RawMessage(fmt.Sprintf(`{"sessionId":"s","beforeMessageId":%q,"limit":%d}`, before, limit)))
}

func TestMobileNoticeStreamFailureBlocksBranchWrites(t *testing.T) {
	tree := testMobileEditedTree(t, 5)
	b, _ := testMobileFrames(t, func(request mobileInputTestRequest) string { return tree.handle(t, request) })
	if _, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 80); err != nil {
		t.Fatal(err)
	}
	submits := 0
	wire := make(chan mobileBackendMessage, 1)
	b.reader = wire
	b.writer = json.NewEncoder(testMobileWrite(func(data []byte) (int, error) {
		var request mobileInputTestRequest
		var input v4MobileSubmit
		if json.Unmarshal(data, &request) != nil || request.Method != "session.submit" || json.Unmarshal(request.Params, &input) != nil {
			t.Fatal("submit")
		}
		submits++
		reply := mobileBackendMessage{ID: &request.ID, Result: json.RawMessage(fmt.Sprintf(`{"event":{"id":"saved","type":"input","name":"message","data":{"submission_id":%q}}}`, input.UUID))}
		go func() { wire <- reply }()
		return len(data), nil
	}))
	wire <- mobileBackendMessage{Method: "session.event", Params: json.RawMessage(fmt.Sprintf(`{"sessionId":"s","branchId":"b","event":%s}`, testMobileUser(7, strings.Repeat("x", mobileHistoryBytes)).wire))}
	b.inputAuthorize = func(context.Context) error {
		tree.defaultID = "main"
		wire <- testMobileDefaultEvent("main")
		return nil
	}
	b.respond(t.Context(), mobileRequest{Method: "session.send_input", Params: json.RawMessage(fmt.Sprintf(`{"target":{"sessionId":"s","branchId":"b"},"clientMessageId":%q,"message":"new"}`, fixtureInputID))})
	if submits != 0 {
		t.Fatalf("sent with an unusable notice stream")
	}
}

func TestMobilePageFailureKeepsTheCursor(t *testing.T) {
	tree := testMobileEditedTree(t, 600)
	tree.defaultID = "main"
	tree.branches["main"].events = nil
	for i := range 120 {
		tree.branches["main"].events = append(tree.branches["main"].events, testMobileExchange(uint64(1+i*5), fmt.Sprintf("q%d", i), fmt.Sprintf("a%d", i))...)
	}
	reads, fail := 0, false
	b, _ := testMobileFrames(t, func(request mobileInputTestRequest) string {
		if fail && request.Method == "session.history" {
			reads++
			if reads == 2 {
				return `{"code":-32000,"message":"retry"}`
			}
		}
		return tree.handle(t, request)
	})
	page, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 50)
	if err != nil || !page.HasMore {
		t.Fatal(err)
	}
	before := *b.active.history.segments[0].before
	fail = true
	if _, err := testMobileOlder(t, b, page.BeforeMessageID, 80); err == nil {
		t.Fatal("failure not exercised")
	}
	if now := *b.active.history.segments[0].before; now != before {
		t.Fatalf("failed page moved the cursor %d -> %d", before, now)
	}
	fail = false
	rows := page.Messages
	for n := 0; page.HasMore; n++ {
		if n > 20 {
			t.Fatal("stuck")
		}
		page, err = testMobileOlder(t, b, page.BeforeMessageID, 80)
		if err != nil {
			t.Fatal(err)
		}
		rows = append(page.Messages, rows...)
	}
	reference, _ := testMobileFrames(t, func(request mobileInputTestRequest) string { return tree.handle(t, request) })
	want := testMobileWalk(t, reference, 80)
	actual, _ := json.Marshal(rows)
	expected, _ := json.Marshal(want)
	if string(actual) != string(expected) {
		t.Fatalf("retry got %d rows, want %d", len(rows), len(want))
	}
}

func TestMobileLiveWithdrawalRemovesPartial(t *testing.T) {
	tree := testMobileLongTurn(t, 2100)
	tree.defaultID = "main"
	tree.branches["main"].events = tree.branches["main"].events[:2099]
	tree.branches["main"].events[1999] = testMobileUser(2000, "withdrawn")
	b, wire := testMobileFrames(t, func(request mobileInputTestRequest) string { return tree.handle(t, request) })
	page, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 80)
	if err != nil || !page.HasMore {
		t.Fatal(err)
	}
	wire <- mobileBackendMessage{Method: "session.event", Params: json.RawMessage(`{"sessionId":"s","branchId":"main","event":{"id":"removed","sequence":2100,"create_at":2100,"type":"input","name":"deleted","data":{"input_id":"e2000"}}}`)}
	deleted := ""
	if err := b.flushNotices(t.Context(), func(notice mobileNotification) error {
		deleted = notice.Params.(mobileMessageRemovedNotice).MessageID
		return nil
	}); err != nil || deleted == "" {
		t.Fatal(err)
	}
	page, err = testMobileOlder(t, b, page.BeforeMessageID, 80)
	if err != nil {
		t.Fatal(err)
	}
	for _, row := range page.Messages {
		if row.ID == deleted {
			t.Fatalf("removed %s came back from partial", deleted)
		}
	}
}

func TestMobileSettledQuestionAtFinalDrain(t *testing.T) {
	tree := testMobileEditedTree(t, 5)
	tree.branches["b"].events = append(tree.branches["b"].events[:5],
		testMobileEvent{6, `{"id":"outer","sequence":6,"create_at":6,"type":"step","name":"tool-call","data":{"request_id":"outer","calls":[{"id":"parent","name":"code","input":{}}]}}`},
		testMobileEvent{7, `{"id":"open","sequence":7,"create_at":7,"type":"step","name":"tool-call","parent_call_id":"parent","data":{"request_id":"r","calls":[{"name":"ask_user","id":"c","input":{"questions":[{"question":"Continue?","options":[{"label":"Yes"},{"label":"No"}]}]}}]}}`})
	var wire chan mobileBackendMessage
	pending := 0
	b, frames := testMobileFrames(t, func(request mobileInputTestRequest) string {
		switch request.Method {
		case "session.methods":
			return `{"methods":[{"name":"session.question.pending","mutating":false},{"name":"session.question.respond","mutating":true}]}`
		case "session.question.pending":
			pending++
			if pending > 1 {
				return `{"branchId":"b","through":8,"batches":[],"next":null}`
			}
			wire <- mobileBackendMessage{ID: &request.ID, Result: json.RawMessage(`{"branchId":"b","through":7,"batches":[{"eventId":"open","sequence":7,"requestId":"r","calls":[{"name":"ask_user","id":"c","input":{"questions":[{"question":"Continue?","options":[{"label":"Yes"},{"label":"No"}]}]}}]}],"next":null}`)}
			wire <- mobileBackendMessage{Method: "session.event", Params: json.RawMessage(`{"sessionId":"s","branchId":"b","event":{"id":"settle","sequence":8,"create_at":8,"type":"step","name":"tool-result","data":{"request_id":"r","call_event_id":"open"},"parent_call_id":"parent"}}`)}
			return ""
		}
		return tree.handle(t, request)
	})
	wire = frames
	b.controls = []string{mobileQuestionCapability}
	if _, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 80); err != nil {
		t.Fatal(err)
	}
	if err := b.flushNotices(t.Context(), func(mobileNotification) error { return nil }); err != nil {
		t.Fatal(err)
	}
	if len(b.active.questions.cards) > 0 {
		t.Fatalf("settled question still pending=%d", len(b.active.questions.cards))
	}
}

func TestMobileFailedLoadCleanupEdges(t *testing.T) {
	t.Run("detach reinserts the key", func(t *testing.T) {
		tree := testMobileEditedTree(t, 5)
		var frames chan mobileBackendMessage
		detaches := 0
		b, wire := testMobileFrames(t, func(request mobileInputTestRequest) string {
			if request.Method == "session.history" {
				return `{"code":-32000,"message":"retry"}`
			}
			if request.Method == "session.detach" {
				detaches++
				frames <- testMobileDefaultEvent("main")
			}
			return tree.handle(t, request)
		})
		frames = wire
		b.active = &mobileSubscription{v4MobileTarget: v4MobileTarget{"other", "main"}}
		b.holdDefault("other", "main")
		if _, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 80); err == nil {
			t.Fatal("expected failure")
		}
		if detaches != 1 || len(b.defaults) != 1 || b.defaults["other"] != "main" {
			t.Fatalf("detaches=%d defaults=%v", detaches, b.defaults)
		}
	})
	t.Run("directory backend error", func(t *testing.T) {
		tree := testMobileEditedTree(t, 5)
		detaches := 0
		var frames chan mobileBackendMessage
		b, wire := testMobileFrames(t, func(request mobileInputTestRequest) string {
			if request.Method == "session.branches" {
				close(frames)
				return ""
			}
			if request.Method == "session.detach" {
				detaches++
			}
			return tree.handle(t, request)
		})
		frames = wire
		b.active = &mobileSubscription{v4MobileTarget: v4MobileTarget{"other", "main"}}
		b.holdDefault("other", "main")
		if _, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 80); err != errMobileBackendRead {
			t.Fatalf("err=%v", err)
		}
		if detaches != 0 || b.active == nil {
			t.Fatalf("detaches=%d active=%v", detaches, b.active != nil)
		}
	})
}

func TestMobileMoveWhileLookingUpLiveReceipt(t *testing.T) {
	tree := testMobileEditedTree(t, 5)
	var frames chan mobileBackendMessage
	b, wire := testMobileFrames(t, func(request mobileInputTestRequest) string {
		if request.Method == "session.input_lookup" {
			tree.defaultID = "main"
			frames <- testMobileDefaultEvent("main")
			return `{"status":"unknown"}`
		}
		if request.Method == "session.submit" {
			return `{"code":-32000,"message":"unconfirmed"}`
		}
		return tree.handle(t, request)
	})
	frames = wire
	if _, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 80); err != nil {
		t.Fatal(err)
	}
	got := inputTestCall(t, b, "session.send_input", fmt.Sprintf(`{"target":{"sessionId":"s","branchId":"b"},"clientMessageId":%q,"message":"new"}`, fixtureInputID))
	if got.State != "unknown" {
		t.Fatal(got)
	}
	event := mobileBackendMessage{Method: "session.event", Params: json.RawMessage(fmt.Sprintf(`{"sessionId":"s","branchId":"b","event":%s}`, testMobileUser(7, "other message").wire))}
	if err := b.bufferNotice(event); err != nil {
		t.Fatal(err)
	}
	var notices []string
	err := b.flushNotices(t.Context(), func(notice mobileNotification) error {
		notices = append(notices, notice.Method)
		return nil
	})
	if err == nil {
		t.Fatalf("flush kept the old stream after lookup, notices=%v", notices)
	}
}

func TestMobileUnreadQueuedSuffixUsesDirectoryStatus(t *testing.T) {
	for _, running := range []bool{false, true} {
		t.Run(fmt.Sprint(running), func(t *testing.T) {
			tree := testMobileEditedTree(t, 2100)
			tree.defaultID, tree.running = "main", running
			tree.branches["main"].events = nil
			for n := uint64(1); n <= 2099; n++ {
				tree.branches["main"].events = append(tree.branches["main"].events, testMobileUser(n, "queued"))
			}
			b, _ := testMobileFrames(t, func(request mobileInputTestRequest) string { return tree.handle(t, request) })
			load, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 80)
			if err != nil {
				t.Fatal(err)
			}
			want := "idle"
			if running {
				want = "running"
			}
			if load.Session.Execution != want || !load.HasMore {
				t.Fatalf("execution=%s want=%s hasMore=%t", load.Session.Execution, want, load.HasMore)
			}
		})
	}
}

func TestMobileMovedBranchReadsFail(t *testing.T) {
	const methods = `{"methods":[{"name":"session.goal.get","mutating":false},{"name":"session.goal.set","mutating":true},{"name":"session.goal.pause","mutating":true},{"name":"session.goal.resume","mutating":true},{"name":"session.input.pending","mutating":false}]}`
	const model = `{"branchId":"main","through":29,"configuration":{"model":{"providerId":"p","modelId":"old-model"}}}`
	cases := []struct {
		name, params, moveAt, want, request string
	}{
		{"model.list", `{"sessionId":"s"}`, "session.goal.get", "Reopen the session", ""},
		{"session.context_usage", `{"sessionId":"s"}`, mobileNativeModelGet, "Reopen the session", ""},
		{"session.input.pending", `{"sessionId":"s","branchId":"main"}`, "session.input.pending", "Reopen the session", ""},
		{"session.set_permission_preset", `{"sessionId":"s","branchId":"main","expectedVersion":7,"preset":"read-only"}`, mobileNativePermissionGet, "no longer authorized", ""},
		{"session.set_goal_mode", `{"sessionId":"s","branchId":"main","mode":"goal","status":"active","currentGoal":"old-objective","objective":"old-objective"}`, "session.goal.get", "no longer authorized", ""},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			tree := testMobileEditedTree(t, 5)
			tree.defaultID = "main"
			frames := make(chan mobileBackendMessage, 8)
			b, wire := testMobileFrames(t, func(request mobileInputTestRequest) string {
				move := func() {
					tree.defaultID = "b"
					frames <- testMobileDefaultEvent("b")
				}
				switch request.Method {
				case mobileModelQuery:
					return `{"models":[{"providerId":"p","providerName":"Provider","model":{"id":"old-model","name":"Old"}}]}`
				case mobileNativeContextUsage:
					return `{"through":29,"estimatedInputTokens":75,"contextWindow":10000}`
				case mobileNativeModelGet:
					if tc.moveAt == mobileNativeModelGet {
						move()
					}
					return model
				case mobileNativePermissionGet:
					if tc.moveAt == mobileNativePermissionGet {
						move()
					}
					return `{"version":7,"policy":{"preset":"read-only"}}`
				case "session.methods":
					return methods
				case "session.goal.get":
					if tc.moveAt == "session.goal.get" {
						move()
					}
					return `{"branchId":"main","through":29,"goal":{"status":{"kind":"active"},"objective":"old-objective"}}`
				case "session.input.pending":
					if tc.moveAt == "session.input.pending" {
						move()
					}
					return `{"branchId":"main","inputs":[{"inputId":"queued","mode":"queue","user":{"content":[{"type":"text","text":"old-draft"}]}}]}`
				}
				return tree.handle(t, request)
			})
			frames = wire
			head := uint64(29)
			b.active = &mobileSubscription{v4MobileTarget: v4MobileTarget{"s", "main"}, history: mobileHistoryCursor{through: &head}, lastSequence: head, permission: &mobilePermissionLimit{version: 7, rank: 2}}
			b.holdDefault("s", "main")
			b.modelQuery = true
			b.controls = []string{mobileModelSelectCapability, mobilePermissionUpdateCapability, mobileGoalCapability, mobileContextUsageCapability, mobilePermissionPresetCapability, mobileSessionToolsCapability}
			reply := b.respond(t.Context(), mobileRequest{Version: "2.0", ID: json.RawMessage("1"), Method: tc.name, Params: json.RawMessage(tc.params)})
			if reply.Error == nil || !strings.Contains(reply.Error.Message, tc.want) || reply.Result != nil {
				t.Fatalf("reply=%+v message=%s", reply, reply.Error.Message)
			}
		})
	}
}

func TestMobileToolResultAfterLongTurnOpen(t *testing.T) {
	for _, branch := range []string{"main", "b"} {
		for _, pageFirst := range []bool{false, true} {
			t.Run(fmt.Sprintf("%s/older=%t", branch, pageFirst), func(t *testing.T) {
				tree := testMobileEditedTree(t, 5)
				tree.defaultID = branch
				if branch == "main" {
					delete(tree.branches, "b")
				}
				tree.running = true
				own := tree.branches[branch]
				own.events = own.events[:len(own.events)-2]
				turn := fmt.Sprintf("turn-%d", tree.head(branch)-2)
				for range 2052 {
					seq := tree.head(branch) + 1
					own.events = append(own.events, testMobileEvent{seq, fmt.Sprintf(`{"id":"txt-%d","sequence":%d,"create_at":%d,"type":"step","name":"text","data":{"turn_id":%q,"request_id":"r","delta":"x"}}`, seq, seq, seq, turn)})
				}
				dispatch := tree.head(branch) + 1
				own.events = append(own.events, testMobileEvent{dispatch, fmt.Sprintf(`{"id":"batch","sequence":%d,"create_at":3000,"type":"step","name":"tool-call","data":{"turn_id":%q,"request_id":"r","calls":[{"id":"c","name":"exec","input":{"title":"build"}}]}}`, dispatch, turn)})
				b, _ := testMobileFrames(t, func(request mobileInputTestRequest) string { return tree.handle(t, request) })
				page, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 80)
				if err != nil {
					t.Fatal(err)
				}
				if pageFirst {
					for i := 0; page.HasMore; i++ {
						if i > 3 {
							t.Fatal("no progress")
						}
						page, err = testMobileOlder(t, b, page.BeforeMessageID, 80)
						if err != nil {
							t.Fatal(err)
						}
					}
					encoded, _ := json.Marshal(page.Messages)
					if !strings.Contains(string(encoded), "tool_use") {
						t.Fatalf("tool not in history: %d messages", len(page.Messages))
					}
				}
				event := mobileBackendMessage{Method: "session.event", Params: json.RawMessage(fmt.Sprintf(`{"sessionId":"s","branchId":%q,"event":{"id":"done","sequence":%d,"create_at":3020,"type":"step","name":"tool-result","data":{"turn_id":%q,"request_id":"r","call_event_id":"batch","results":[{"call_id":"c","result":{"content":"done","isError":false}}]}}}`, branch, dispatch+1, turn))}
				if err := b.bufferNotice(event); err != nil {
					t.Fatal(err)
				}
				var sent []string
				if err := b.flushNotices(t.Context(), func(notice mobileNotification) error {
					sent = append(sent, notice.Method)
					return nil
				}); err != nil || len(sent) != 1 || sent[0] != "event/tool:completed" {
					t.Fatalf("notices=%v err=%v", sent, err)
				}
			})
		}
	}
}

func TestMobileConsumedAtChildStartAndLiveOrder(t *testing.T) {
	tree := testMobileEditedTree(t, 6)
	tree.branches["main"].events = append(tree.branches["main"].events, testMobileEvent{6, `{"id":"append","sequence":6,"create_at":6,"type":"input","name":"message","data":{"mode":"append","user":{"content":[{"type":"text","text":"adopted"}]}}}`})
	tree.branches["b"].events = append([]testMobileEvent{testMobileBranchOpen(1, "main", 6), testMobileConsumed(2, "append")}, testMobileExchange(3, "new", "answer")...)
	b, frames := testMobileFrames(t, func(request mobileInputTestRequest) string { return tree.handle(t, request) })
	rows := testMobileWalk(t, b, 1)
	var texts []string
	for _, row := range rows {
		texts = append(texts, testMobileRowText(row))
	}
	if strings.Join(texts, ",") != "root,root answer,adopted,new,answer" {
		t.Fatalf("rows=%v", texts)
	}
	frames <- mobileBackendMessage{Method: "session.event", Params: json.RawMessage(fmt.Sprintf(`{"sessionId":"s","branchId":"b","event":%s}`, testMobileUser(8, "live").wire))}
	var order string
	if err := b.flushNotices(t.Context(), func(notice mobileNotification) error {
		order = notice.Params.(mobileUserNotice).Message.OrderKey
		return nil
	}); err != nil || order != "0000000000000014" {
		t.Fatalf("order=%s err=%v", order, err)
	}
}

func TestMobileUnreadWithdrawalDoesNotReturn(t *testing.T) {
	tree := testMobileLongTurn(t, 2100)
	tree.defaultID = "main"
	tree.branches["main"].events = tree.branches["main"].events[:2099]
	tree.branches["main"].events[6] = testMobileUser(7, "drop")
	b, frames := testMobileFrames(t, func(request mobileInputTestRequest) string { return tree.handle(t, request) })
	page, err := b.loadSession(t.Context(), mobileLoadParams{SessionID: "s"}, 80)
	if err != nil || !page.HasMore {
		t.Fatal(err)
	}
	frames <- mobileBackendMessage{Method: "session.event", Params: json.RawMessage(`{"sessionId":"s","branchId":"main","event":{"id":"remove","sequence":2100,"create_at":2100,"type":"input","name":"deleted","data":{"input_id":"e7"}}}`)}
	if err := b.flushNotices(t.Context(), func(mobileNotification) error { return nil }); err != nil {
		t.Fatal(err)
	}
	for n := 0; page.HasMore; n++ {
		if n > 5 {
			t.Fatal("stuck")
		}
		page, err = testMobileOlder(t, b, page.BeforeMessageID, 80)
		if err != nil {
			t.Fatal(err)
		}
		for _, row := range page.Messages {
			if testMobileRowText(row) == "drop" {
				t.Fatal("unread withdrawn row returned")
			}
		}
	}
}
