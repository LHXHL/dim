import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const scriptPath = fileURLToPath(new URL('./check-acp-registry.mjs', import.meta.url));

test('check-acp-registry stages archives under RUNNER_TEMP, purges .sandbox before protocol_matrix, and keeps home short', { skip: process.platform === 'win32' }, (t) => {
  const root = mkdtempSync(path.join(os.tmpdir(), 'dim-acp-test-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));

  const runnerTemp = path.join(root, 'runner-temp');
  const binDir = path.join(root, 'bin');
  const upstream = path.join(root, 'upstream');
  const reportDir = path.join(root, 'report');
  const traceFile = path.join(root, 'trace.jsonl');
  mkdirSync(runnerTemp, { recursive: true });
  mkdirSync(binDir, { recursive: true });
  mkdirSync(path.join(upstream, '.github', 'workflows'), { recursive: true });

  execFileSync('git', ['init', '-q'], { cwd: upstream });
  execFileSync('git', ['config', 'user.email', 'test@example.com'], { cwd: upstream });
  execFileSync('git', ['config', 'user.name', 'Test'], { cwd: upstream });
  writeFileSync(path.join(upstream, '.github', 'workflows', 'verify_agents.py'), '');
  writeFileSync(path.join(upstream, '.github', 'workflows', 'protocol_matrix.py'), '');
  execFileSync('git', ['add', '.'], { cwd: upstream });
  execFileSync('git', ['commit', '-q', '-m', 'init'], { cwd: upstream });

  const binary = path.join(binDir, 'dimcode');
  writeFileSync(binary, `#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "dimcode 0.1.0-alpha.41-source+deadbeef"
  exit 0
fi
if [ "$1" = "--home" ] && [ "$3" = "daemon" ] && [ "$4" = "stop" ]; then
  printf '{"event":"daemon_stop","home":"%s"}\\n' "$2" >> ${JSON.stringify(traceFile)}
  exit 0
fi
exit 1
`, { mode: 0o755 });

  const uvStub = path.join(binDir, 'uv');
  writeFileSync(uvStub, `#!${process.execPath}
const fs = require('node:fs');
const path = require('node:path');
const args = process.argv.slice(2);
const targetScript = args[4];
const checkoutDir = path.resolve(path.dirname(targetScript), '..', '..');
const agentJson = JSON.parse(fs.readFileSync(path.join(checkoutDir, 'dimcode', 'agent.json'), 'utf8'));
const dist = Object.values(agentJson.distribution.binary)[0];
const sandboxDir = path.join(checkoutDir, '.sandbox');
const trace = {
  script: path.basename(targetScript),
  checkoutDir,
  archiveUrl: dist.archive,
  home: dist.args[2],
  tmpdir: process.env.TMPDIR,
  sandboxExistsAtStart: fs.existsSync(sandboxDir),
};
fs.appendFileSync(${JSON.stringify(traceFile)}, JSON.stringify(trace) + '\\n');
if (path.basename(targetScript) === 'verify_agents.py') {
  fs.mkdirSync(sandboxDir, { recursive: true });
  fs.writeFileSync(path.join(sandboxDir, 'payload.bin'), 'placeholder');
  console.log('Passed: 1\\nFailed: 0\\nSkipped: 0');
} else if (path.basename(targetScript) === 'protocol_matrix.py') {
  const outIdx = args.indexOf('--output-dir');
  const outDir = args[outIdx + 1];
  fs.writeFileSync(path.join(outDir, 'latest.json'), JSON.stringify({
    agents: [{
      id: 'dimcode',
      agentInfoVersion: '0.1.0-alpha.41-source+deadbeef',
      initialize: { status: 'success' },
      authMethods: ['terminal'],
      capabilities: { sessionFork: true },
      methodProbes: {
        'session/list': { status: 'success' },
        'session/fork': { status: 'auth_required' },
      },
    }],
  }));
} else {
  process.exit(1);
}
`, { mode: 0o755 });

  const result = spawnSync(process.execPath, [scriptPath, binary, upstream, reportDir], {
    encoding: 'utf8',
    env: {
      ...process.env,
      RUNNER_TEMP: runnerTemp,
      PATH: `${binDir}${path.delimiter}${process.env.PATH}`,
    },
  });
  assert.equal(result.status, 0, `${result.stdout}\n${result.stderr}`);

  const events = readFileSync(traceFile, 'utf8').trim().split('\n').map(line => JSON.parse(line));
  assert.equal(events.length, 3);
  const [verifyEvent, matrixEvent, stopEvent] = events;

  assert.equal(verifyEvent.script, 'verify_agents.py');
  assert(verifyEvent.checkoutDir.startsWith(runnerTemp + path.sep), `checkout must live under RUNNER_TEMP: ${verifyEvent.checkoutDir}`);
  assert(verifyEvent.tmpdir.startsWith(runnerTemp + path.sep), `child TMPDIR must live under RUNNER_TEMP: ${verifyEvent.tmpdir}`);
  assert(fileURLToPath(verifyEvent.archiveUrl).startsWith(runnerTemp + path.sep), `archive must live under RUNNER_TEMP: ${verifyEvent.archiveUrl}`);
  assert(verifyEvent.home.startsWith(os.tmpdir()), `home must stay short under os.tmpdir(): ${verifyEvent.home}`);
  assert.equal(verifyEvent.sandboxExistsAtStart, false);

  assert.equal(matrixEvent.script, 'protocol_matrix.py');
  assert.equal(matrixEvent.sandboxExistsAtStart, false, '.sandbox must be removed before protocol_matrix runs');
  assert(matrixEvent.tmpdir.startsWith(runnerTemp + path.sep), `protocol_matrix TMPDIR must live under RUNNER_TEMP: ${matrixEvent.tmpdir}`);

  assert.equal(stopEvent.event, 'daemon_stop');
  assert.equal(stopEvent.home, verifyEvent.home);
  assert.equal(existsSync(verifyEvent.home), false, 'home directory must be removed on exit');
  assert.deepEqual(readdirSync(runnerTemp), [], 'staging directory under RUNNER_TEMP must be cleaned up on exit');
});
