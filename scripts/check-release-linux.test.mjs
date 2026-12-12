import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { readFileSync } from 'node:fs';
import { once } from 'node:events';
import path from 'node:path';
import { test } from 'node:test';
import {
  LINUX_CHECK_NAME,
  evaluateLinuxCheckRuns,
  verifyReleaseLinux,
} from './check-release-linux.mjs';

const root = path.resolve(import.meta.dirname, '..');
const sha = 'a'.repeat(40);

test('evaluateLinuxCheckRuns fails closed when no check-runs or only non-Linux checks exist', () => {
  const empty = evaluateLinuxCheckRuns([], sha);
  assert.equal(empty.ok, false);
  assert.match(empty.reason, /verify \(linux\)/);
  assert.match(empty.reason, /gh workflow run ci\.yml --ref main/);
  assert.match(empty.reason, /observed: none/);

  const ciOkOnly = evaluateLinuxCheckRuns(
    [
      { id: 1, name: 'ci-ok', status: 'completed', conclusion: 'success', completed_at: '2026-12-12T01:00:00Z' },
      { id: 2, name: 'verify (macos)', status: 'completed', conclusion: 'success', completed_at: '2026-12-12T01:00:00Z' },
    ],
    sha,
  );
  assert.equal(ciOkOnly.ok, false);
  assert.match(ciOkOnly.reason, /observed: none/);
});

test('evaluateLinuxCheckRuns rejects in-progress, failed, skipped, and regressed runs', () => {
  for (const run of [
    { id: 1, name: LINUX_CHECK_NAME, status: 'in_progress', conclusion: null },
    { id: 2, name: LINUX_CHECK_NAME, status: 'queued', conclusion: null },
    { id: 3, name: LINUX_CHECK_NAME, status: 'completed', conclusion: 'failure', completed_at: '2026-12-12T01:00:00Z' },
    { id: 4, name: LINUX_CHECK_NAME, status: 'completed', conclusion: 'skipped', completed_at: '2026-12-12T01:00:00Z' },
    { id: 5, name: LINUX_CHECK_NAME, status: 'completed', conclusion: 'cancelled', completed_at: '2026-12-12T01:00:00Z' },
  ]) {
    const verdict = evaluateLinuxCheckRuns([run], sha);
    assert.equal(verdict.ok, false, JSON.stringify(run));
  }

  const regressed = evaluateLinuxCheckRuns(
    [
      { id: 10, name: LINUX_CHECK_NAME, status: 'completed', conclusion: 'success', completed_at: '2026-12-12T01:00:00Z' },
      { id: 11, name: LINUX_CHECK_NAME, status: 'completed', conclusion: 'failure', completed_at: '2026-12-12T02:00:00Z' },
    ],
    sha,
  );
  assert.equal(regressed.ok, false);
});

test('evaluateLinuxCheckRuns accepts a newer completed success and ignores concurrent in-progress reruns', () => {
  const recovered = evaluateLinuxCheckRuns(
    [
      { id: 10, name: LINUX_CHECK_NAME, status: 'completed', conclusion: 'failure', completed_at: '2026-12-12T01:00:00Z' },
      {
        id: 11,
        name: LINUX_CHECK_NAME,
        status: 'completed',
        conclusion: 'success',
        completed_at: '2026-12-12T02:00:00Z',
        html_url: 'https://github.com/arcships/dim/actions/runs/1/job/11',
      },
      { id: 12, name: LINUX_CHECK_NAME, status: 'in_progress', conclusion: null },
    ],
    sha,
  );
  assert.equal(recovered.ok, true);
  assert.equal(recovered.run.id, 11);
});

test('verifyReleaseLinux paginates GitHub check-runs and fails closed on API errors', async (t) => {
  const requests = [];
  let mode = 'paginated';
  const server = createServer((req, res) => {
    requests.push({ url: req.url, auth: req.headers.authorization });
    if (mode === 'error') {
      res.writeHead(403, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ message: 'Resource not accessible by integration' }));
      return;
    }
    const page = Number(new URL(req.url, 'http://127.0.0.1').searchParams.get('page') ?? '1');
    if (page === 1) {
      const filler = Array.from({ length: 100 }, (_, index) => ({
        id: index + 1,
        name: LINUX_CHECK_NAME,
        status: 'completed',
        conclusion: 'failure',
        completed_at: '2026-12-12T01:00:00Z',
      }));
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ total_count: 101, check_runs: filler }));
      return;
    }
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(
      JSON.stringify({
        total_count: 101,
        check_runs: [
          {
            id: 101,
            name: LINUX_CHECK_NAME,
            status: 'completed',
            conclusion: 'success',
            completed_at: '2026-12-12T03:00:00Z',
            html_url: 'https://github.com/arcships/dim/actions/runs/2/job/101',
          },
        ],
      }),
    );
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  t.after(() => server.close());
  const apiBase = `http://127.0.0.1:${server.address().port}`;

  const run = await verifyReleaseLinux({
    repository: 'arcships/dim',
    sha,
    token: 'test-token',
    apiBase,
  });
  assert.equal(run.id, 101);
  assert.equal(requests.length, 2);
  assert.equal(requests[0].auth, 'Bearer test-token');
  assert.match(requests[0].url, /check_name=verify%20\(linux\)/);

  mode = 'error';
  await assert.rejects(
    verifyReleaseLinux({ repository: 'arcships/dim', sha, token: 'test-token', apiBase }),
    /GitHub check-runs request failed \(403\)/,
  );
});

test('release preflight wires checks: read and the main-dispatch Linux evidence gate, and ci schedule avoids :00', () => {
  const releaseWorkflow = readFileSync(path.join(root, '.github/workflows/release.yml'), 'utf8');
  assert.match(releaseWorkflow, /preflight:[\s\S]*?permissions:\n\s+contents: read\n\s+checks: read/);
  assert.match(
    releaseWorkflow,
    /name: Verify Linux CI evidence for main commit\n\s+if: github\.event_name == 'workflow_dispatch' && inputs\.tag == ''[\s\S]*?run: node scripts\/check-release-linux\.mjs/,
  );

  const ciWorkflow = readFileSync(path.join(root, '.github/workflows/ci.yml'), 'utf8');
  const cron = /schedule:\n(?:\s+#[^\n]*\n)*\s+- cron: '([^']+)'/.exec(ciWorkflow);
  assert.ok(cron, 'ci.yml defines a daily schedule cron');
  assert.notEqual(cron[1].split(/\s+/)[0], '0', 'daily sweep cron should avoid :00 UTC contention');
});
