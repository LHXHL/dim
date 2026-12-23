import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import {
  PrmError,
  applyReviewOutcome,
  computePriority,
  detectSiblingOverlaps,
  evaluateTriggers,
  extractAuthorActivity,
  loadState,
  main,
  patchIdOf,
  renderBrief,
  resumeRecord,
  validatePublish,
} from './prm.mjs';

const HEAD_A = 'a'.repeat(40);
const HEAD_B = 'b'.repeat(40);
const HEAD_C = 'c'.repeat(40);

function basePr(overrides = {}) {
  return {
    number: 100,
    isDraft: false,
    author: { __typename: 'User', login: 'alice' },
    headRefOid: HEAD_A,
    baseRefName: 'main',
    comments: { nodes: [] },
    reviewThreads: { nodes: [] },
    reviews: { nodes: [] },
    timelineItems: { nodes: [] },
    ...overrides,
  };
}

function baseRecord(overrides = {}) {
  return {
    number: 100,
    author: 'alice',
    own: false,
    status: 'covered',
    lastVerified: { head: HEAD_A, at: '2026-12-20T00:00:00Z', snapshotAt: '2026-12-20T00:00:00Z' },
    observed: { baseRef: 'main', draft: false, myStanding: null },
    rcHeads: [],
    manualResume: false,
    ciSeen: {},
    ...overrides,
  };
}

test('peer comments, CI failures, and own PRs do not trigger automated review', () => {
  const pr = basePr({
    comments: {
      nodes: [
        { author: { __typename: 'User', login: 'peer-reviewer' }, createdAt: '2026-12-20T01:00:00Z', url: 'u1', bodyText: 'confirmed blocker' },
      ],
    },
  });
  const authorActs = extractAuthorActivity(pr, 'reviewer-a', '2026-12-20T00:00:00Z');
  const res = evaluateTriggers({
    record: baseRecord(),
    pr,
    actor: 'reviewer-a',
    ci: { commit: HEAD_A, failing: [{ name: 'linux' }], pending: 0 },
    authorActs,
  });
  assert.deepEqual(res.triggers, []);
  assert.equal(res.needsHumanReason, null);

  const ownRes = evaluateTriggers({
    record: baseRecord({ author: 'reviewer-a', own: true, lastVerified: null }),
    pr: basePr({ author: { __typename: 'User', login: 'reviewer-a' } }),
    actor: 'reviewer-a',
    ci: { commit: HEAD_A, failing: [{ name: 'linux' }], pending: 0 },
    authorActs: [],
  });
  assert.deepEqual(ownRes.triggers, []);
});

test('author reply triggers on CHANGES_REQUESTED head but stays quiet on already-APPROVED head', () => {
  const pr = basePr({
    comments: {
      nodes: [
        { author: { __typename: 'User', login: 'alice' }, createdAt: '2026-12-20T01:00:00Z', url: 'u2', bodyText: 'Can you clarify option A?' },
      ],
    },
  });
  const authorActs = extractAuthorActivity(pr, 'reviewer-a', '2026-12-20T00:00:00Z');

  const onRc = evaluateTriggers({
    record: baseRecord({ observed: { baseRef: 'main', draft: false, myStanding: { state: 'CHANGES_REQUESTED', head: HEAD_A } } }),
    pr,
    actor: 'reviewer-a',
    ci: { commit: HEAD_A, failing: [], pending: 0 },
    authorActs,
  });
  assert.deepEqual(onRc.triggers, ['author_reply x1']);

  const onApproved = evaluateTriggers({
    record: baseRecord({ observed: { baseRef: 'main', draft: false, myStanding: { state: 'APPROVED', head: HEAD_A } } }),
    pr,
    actor: 'reviewer-a',
    ci: { commit: HEAD_A, failing: [], pending: 0 },
    authorActs,
  });
  assert.deepEqual(onApproved.triggers, []);
});

test('two-round convergence stop escalates PR to needs_human instead of queuing round 3', () => {
  const pr = basePr({ headRefOid: HEAD_C });
  const record = baseRecord({
    lastVerified: { head: HEAD_B, at: '2026-12-20T01:00:00Z', snapshotAt: '2026-12-20T01:00:00Z' },
    rcHeads: [HEAD_A, HEAD_B],
  });
  const res = evaluateTriggers({
    record,
    pr,
    actor: 'reviewer-a',
    ci: { commit: HEAD_C, failing: [], pending: 0 },
    authorActs: [],
    maxRcRounds: 2,
  });
  assert.match(res.needsHumanReason || '', /2-round convergence limit/);
});

test('needs_human stays paused on arbitrary comments (including maintainer chatter) until explicit resume', () => {
  const record = baseRecord({
    status: 'needs_human',
    decisionPending: true,
    needsHumanReason: 'awaiting API shape decision',
    needsHumanSince: '2026-12-20T01:00:00Z',
    rcHeads: [HEAD_A, HEAD_B],
  });
  const prWithComments = basePr({
    headRefOid: HEAD_B,
    comments: {
      nodes: [
        { author: { __typename: 'User', login: 'alice' }, createdAt: '2026-12-20T01:30:00Z', url: 'u1', bodyText: 'bump' },
        { author: { __typename: 'User', login: 'maintainer' }, createdAt: '2026-12-20T02:00:00Z', url: 'u2', bodyText: 'will look tonight' },
        { author: { __typename: 'User', login: 'outsider' }, createdAt: '2026-12-20T02:15:00Z', url: 'u3', bodyText: 'looks fine to me' },
      ],
    },
  });

  const stillPaused = evaluateTriggers({
    record,
    pr: prWithComments,
    actor: 'reviewer-a',
    ci: { commit: HEAD_B, failing: [], pending: 0 },
    authorActs: extractAuthorActivity(prWithComments, 'reviewer-a', '2026-12-20T00:00:00Z'),
  });
  assert.deepEqual(stillPaused.triggers, []);
  assert.equal(stillPaused.needsHumanReason, 'awaiting API shape decision');

  const blockedPublish = validatePublish({
    record,
    actor: 'reviewer-a',
    event: 'APPROVE',
    head: HEAD_B,
    existingReviews: [],
  });
  assert.equal(blockedPublish.ok, false);
  assert.match(blockedPublish.error, /needs_human/);

  resumeRecord(record, { note: 'Option A confirmed by maintainer', resumedAt: '2026-12-20T03:00:00Z' });
  assert.equal(record.status, 'queued');
  assert.equal(record.manualResume, true);
  assert.deepEqual(record.rcHeads, []);

  const afterResume = evaluateTriggers({
    record,
    pr: basePr({ headRefOid: HEAD_A }),
    actor: 'reviewer-a',
    ci: { commit: HEAD_A, failing: [], pending: 0 },
    authorActs: [],
  });
  assert.ok(afterResume.triggers.includes('maintainer_resumed'));
  assert.equal(afterResume.needsHumanReason, null);
  assert.equal(computePriority({ ...record, triggers: afterResume.triggers }), 0);
});

test('validatePublish blocks repeat same-head verdicts, allows state transitions, and allows needs_decision COMMENT', () => {
  const record = baseRecord();
  const existing = [{ id: 1, user: { login: 'reviewer-a' }, commit_id: HEAD_A, state: 'CHANGES_REQUESTED', html_url: 'https://example/1' }];

  const dupRc = validatePublish({
    record,
    actor: 'reviewer-a',
    event: 'REQUEST_CHANGES',
    head: HEAD_A,
    existingReviews: existing,
  });
  assert.equal(dupRc.ok, false);
  assert.match(dupRc.error, /one-review-per-head/);

  const override = validatePublish({
    record,
    actor: 'reviewer-a',
    event: 'REQUEST_CHANGES',
    head: HEAD_A,
    existingReviews: existing,
    allowSameHead: true,
  });
  assert.equal(override.ok, true);

  const flipToApprove = validatePublish({
    record,
    actor: 'reviewer-a',
    event: 'APPROVE',
    head: HEAD_A,
    existingReviews: existing,
  });
  assert.equal(flipToApprove.ok, true);

  const needsDecision = validatePublish({
    record,
    actor: 'reviewer-a',
    event: 'COMMENT',
    outcome: 'needs_decision',
    head: HEAD_A,
    existingReviews: [],
  });
  assert.equal(needsDecision.ok, true);
  assert.equal(needsDecision.outcome, 'needs_decision');

  const dupDecision = validatePublish({
    record: baseRecord({ decisionPending: true, lastReviewed: { head: HEAD_A } }),
    actor: 'reviewer-a',
    event: 'COMMENT',
    outcome: 'needs_decision',
    head: HEAD_A,
    existingReviews: [],
  });
  assert.equal(dupDecision.ok, false);
  assert.match(dupDecision.error, /needs_decision/);

  const selfApprove = validatePublish({
    record: baseRecord({ author: 'reviewer-a' }),
    actor: 'reviewer-a',
    event: 'APPROVE',
    head: HEAD_A,
    existingReviews: [],
  });
  assert.equal(selfApprove.ok, false);
});

test('applyReviewOutcome counts recovered REQUEST_CHANGES once per head and resets on APPROVE', () => {
  const record = baseRecord();
  applyReviewOutcome(record, { event: 'REQUEST_CHANGES', outcome: 'request_changes', head: HEAD_A });
  applyReviewOutcome(record, { event: 'REQUEST_CHANGES', outcome: 'request_changes', head: HEAD_A });
  applyReviewOutcome(record, { event: 'REQUEST_CHANGES', outcome: 'request_changes', head: HEAD_B });
  assert.deepEqual(record.rcHeads, [HEAD_A, HEAD_B]);

  const override = applyReviewOutcome(record, { event: 'COMMENT', outcome: 'needs_decision', head: HEAD_B, reason: 'API choice' });
  assert.equal(override, 'needs_human');
  assert.equal(record.decisionPending, true);

  applyReviewOutcome(record, { event: 'APPROVE', outcome: 'approve', head: HEAD_B });
  assert.deepEqual(record.rcHeads, []);
  assert.equal(record.decisionPending, false);
});

test('prm CLI exposes no push command, refuses prepare while running, and rejects state repo/actor mismatch', () => {
  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'prm-test-'));
  const prevRoot = process.env.PRM_ROOT;
  const prevActor = process.env.PRM_ACTOR;
  try {
    const stateFile = path.join(tmpRoot, 'state.json');
    fs.writeFileSync(
      stateFile,
      JSON.stringify({
        version: 2,
        repo: 'arcships/dim',
        actor: 'reviewer-a',
        prs: {
          '100': baseRecord({ status: 'running', task: { head: HEAD_A, kind: 'review' } }),
        },
      }),
    );
    process.env.PRM_ROOT = tmpRoot;
    process.env.PRM_ACTOR = 'reviewer-a';

    assert.throws(() => main(['push', '100']), (err) => err instanceof PrmError && /unknown command push/.test(err.message));
    assert.throws(() => main(['prepare', '100']), (err) => err instanceof PrmError && /already has a task running/.test(err.message));
    assert.throws(
      () => loadState({ stateFile, repo: 'other/repo', actor: 'reviewer-a' }),
      (err) => err instanceof PrmError && /belongs to repo/.test(err.message),
    );
    assert.throws(
      () => loadState({ stateFile, repo: 'arcships/dim', actor: 'reviewer-b' }),
      (err) => err instanceof PrmError && /belongs to actor/.test(err.message),
    );
  } finally {
    if (prevRoot === undefined) delete process.env.PRM_ROOT;
    else process.env.PRM_ROOT = prevRoot;
    if (prevActor === undefined) delete process.env.PRM_ACTOR;
    else process.env.PRM_ACTOR = prevActor;
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  }
});

test('patchIdOf distinguishes whitespace changes inside string literals', () => {
  const tmpRepo = fs.mkdtempSync(path.join(os.tmpdir(), 'prm-patchid-'));
  const git = (args) => execFileSync('git', args, { cwd: tmpRepo, encoding: 'utf8', stdio: ['pipe', 'pipe', 'pipe'] }).trim();
  try {
    git(['init', '-b', 'main']);
    git(['config', 'user.email', 'test@example.com']);
    git(['config', 'user.name', 'Test']);
    fs.writeFileSync(path.join(tmpRepo, 'sample.txt'), 'const s = "x";\n');
    git(['add', 'sample.txt']);
    git(['commit', '-m', 'base']);
    const base = git(['rev-parse', 'HEAD']);

    git(['checkout', '-b', 'branch-a']);
    fs.writeFileSync(path.join(tmpRepo, 'sample.txt'), 'const s = "a b";\n');
    git(['commit', '-am', 'spaced']);
    const headA = git(['rev-parse', 'HEAD']);

    git(['checkout', '-b', 'branch-b', base]);
    fs.writeFileSync(path.join(tmpRepo, 'sample.txt'), 'const s = "ab";\n');
    git(['commit', '-am', 'compact']);
    const headB = git(['rev-parse', 'HEAD']);

    const pidA = patchIdOf(tmpRepo, base, headA);
    const pidB = patchIdOf(tmpRepo, base, headB);
    assert.ok(pidA && pidB);
    assert.notEqual(pidA, pidB);
  } finally {
    fs.rmSync(tmpRepo, { recursive: true, force: true });
  }
});

test('detectSiblingOverlaps ranks overlapping open PRs by shared file count', () => {
  const map = new Map([
    ['100', ['a.rs', 'b.rs', 'c.rs']],
    ['101', ['x.rs']],
    ['102', ['b.rs']],
    ['103', ['a.rs', 'c.rs', 'z.rs']],
  ]);
  const overlaps = detectSiblingOverlaps(100, map);
  assert.deepEqual(overlaps, [
    { pr: 103, sharedCount: 2, sample: ['a.rs', 'c.rs'] },
    { pr: 102, sharedCount: 1, sample: ['b.rs'] },
  ]);
});

test('renderBrief stays concise and surfaces patch-id hint and sibling overlaps', () => {
  const text = renderBrief({
    prNumber: 42,
    title: 'fix(cli): clarify error',
    url: 'https://github.com/arcships/dim/pull/42',
    author: 'alice',
    cross: false,
    headRepo: 'arcships/dim',
    headRef: 'fix/error',
    head: HEAD_B,
    baseRef: 'main',
    base: HEAD_A,
    mergeBase: HEAD_A,
    commitCount: '1',
    diffstat: '1 file changed, 5 insertions(+)',
    round: 2,
    lastReviewed: { decision: 'APPROVED', head: HEAD_A, url: 'https://example/r1' },
    rcRounds: 0,
    maxRcRounds: 2,
    patchEquivalent: true,
    incrementStat: 'no content change',
    triggers: ['new_head aaaaaaa->bbbbbbb'],
    authorActivity: [],
    localMergeProbe: 'clean (tree 1234567)',
    siblingOverlaps: [{ pr: 45, sharedCount: 1, sample: ['crates/dim-cli/src/lib.rs'] }],
    ciSummary: 'passing',
    worktree: '/tmp/wt/pr-42',
    runDir: '/tmp/runs/pr-42',
    actor: 'reviewer-a',
    generatedAt: '2026-12-21T00:00:00Z',
  });
  assert.match(text, /PATCH_ID_MATCH/);
  assert.match(text, /#45 \(1 files: crates\/dim-cli\/src\/lib\.rs\)/);
  assert.match(text, /AI review on behalf of @reviewer-a/);
  assert.ok(text.split('\n').length < 40);
});
