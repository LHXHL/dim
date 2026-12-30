import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import https from 'node:https';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import {
  checkLicense,
  checkManifest,
  checkNonInvasiveBoundary,
  checkSafetyBaselines,
  checkUpstreamRef,
  formatReport,
  hasRuntimeRutisImport,
  validateStrictToolSchema,
  verifyPluginPort,
} from './check-plugin-port.mjs';

const SCRIPT = path.resolve(import.meta.dirname, 'check-plugin-port.mjs');
const MIT_TEXT =
  'MIT License\n\nCopyright (c) 2026 Example Author\n\nPermission is hereby granted, free of charge, to any person obtaining a copy of this software...';

function tempDir(t, prefix = 'dim-port-check-') {
  const dir = mkdtempSync(path.join(os.tmpdir(), prefix));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

function runGit(dir, args) {
  const res = spawnSync('git', ['-C', dir, ...args], { encoding: 'utf8' });
  assert.equal(res.status, 0, `git ${args.join(' ')} failed: ${res.stderr}`);
  return res.stdout.trim();
}

function initUpstreamRepo(dir) {
  mkdirSync(path.join(dir, 'lib'), { recursive: true });
  writeFileSync(path.join(dir, 'LICENSE'), MIT_TEXT);
  writeFileSync(
    path.join(dir, 'package.json'),
    JSON.stringify({ name: 'sample-plugin', version: '1.0.0', license: 'MIT' }, null, 2) + '\n',
  );
  writeFileSync(path.join(dir, 'lib', 'core.js'), 'export const greet = (name) => `hi ${name}`\n');
  runGit(dir, ['init', '-b', 'main']);
  runGit(dir, ['config', 'user.name', 'Test']);
  runGit(dir, ['config', 'user.email', 'test@example.com']);
  runGit(dir, ['add', '.']);
  runGit(dir, ['commit', '-m', 'upstream initial']);
  return runGit(dir, ['rev-parse', 'HEAD']);
}

function addCleanDimAdapter(dir) {
  mkdirSync(path.join(dir, 'dim'), { recursive: true });
  writeFileSync(
    path.join(dir, 'dim-plugin.json'),
    JSON.stringify(
      {
        name: 'sample-plugin',
        version: '1.0.0',
        description: 'Sample Dim port',
        code: { entry: 'dim/index.ts', inject: ['partRegistry'] },
      },
      null,
      2,
    ) + '\n',
  );
  writeFileSync(
    path.join(dir, 'dim', 'index.ts'),
    `import type { ProcessContext } from 'dimcode/plugin'
export default {
  name: 'Sample',
  inject: ['partRegistry'],
  async apply(ctx: ProcessContext) {
    const schemaDef = {
      name: 'sample_greet',
      inputSchema: {
        type: 'object',
        properties: { name: { type: 'string' } },
        required: ['name'],
        additionalProperties: false,
      },
    }
    void ctx
    void schemaDef
  },
}
`,
  );
}

test('passes a clean non-invasive port in both working-tree and committed --base-ref modes', (t) => {
  const dir = tempDir(t);
  const baseSha = initUpstreamRepo(dir);
  addCleanDimAdapter(dir);

  const report = verifyPluginPort(dir);
  assert.equal(report.ok, true, formatReport(report));
  assert.equal(report.pluginName, 'sample-plugin');
  assert.equal(report.checks.safety.checkedSchemas, 1);

  runGit(dir, ['add', 'dim-plugin.json', 'dim/index.ts']);
  runGit(dir, ['commit', '-m', 'add dim support']);
  const committed = verifyPluginPort(dir, { baseRef: baseSha });
  assert.equal(committed.ok, true, formatReport(committed));
  assert.deepEqual(committed.checks.boundary.changedPaths, ['dim-plugin.json', 'dim/index.ts']);

  const cli = spawnSync(process.execPath, [SCRIPT, dir, '--base-ref', baseSha, '--json'], { encoding: 'utf8' });
  assert.equal(cli.status, 0, cli.stderr);
  const parsed = JSON.parse(cli.stdout);
  assert.equal(parsed.ok, true);
  assert.equal(parsed.errors.length, 0);
});

test('flags edits outside dim-plugin.json and dim/ unless --allow-upstream-edits is passed', (t) => {
  const dir = tempDir(t);
  initUpstreamRepo(dir);
  addCleanDimAdapter(dir);
  writeFileSync(path.join(dir, 'lib', 'core.js'), 'export const greet = () => "mutated"\n');
  writeFileSync(path.join(dir, 'STRAY.md'), 'stray file\n');

  const blocked = checkNonInvasiveBoundary(dir);
  assert.equal(blocked.ok, false);
  assert.deepEqual(blocked.violations, ['STRAY.md', 'lib/core.js']);
  assert.equal(blocked.errors[0].code, 'non_invasive_boundary_violation');

  const overridden = verifyPluginPort(dir, { allowUpstreamEdits: true });
  assert.equal(overridden.ok, true, formatReport(overridden));
});

test('allows package.json/package-lock.json when dependencies is npm and relativizes subdirectory plugin paths', (t) => {
  const repo = tempDir(t, 'dim-port-subdir-');
  const pluginDir = path.join(repo, 'packages', 'my-plugin');
  mkdirSync(path.join(pluginDir, 'src'), { recursive: true });
  writeFileSync(path.join(pluginDir, 'LICENSE'), MIT_TEXT);
  writeFileSync(path.join(pluginDir, 'src', 'core.js'), 'export const ok = true\n');
  runGit(repo, ['init', '-b', 'main']);
  runGit(repo, ['config', 'user.name', 'Test']);
  runGit(repo, ['config', 'user.email', 'test@example.com']);
  runGit(repo, ['add', '.']);
  runGit(repo, ['commit', '-m', 'upstream monorepo']);

  mkdirSync(path.join(pluginDir, 'dim'), { recursive: true });
  writeFileSync(
    path.join(pluginDir, 'dim-plugin.json'),
    JSON.stringify({
      name: 'sub-plugin',
      version: '1.0.0',
      dependencies: 'npm',
      code: { entry: 'dim/index.ts', inject: ['partRegistry'] },
    }),
  );
  writeFileSync(
    path.join(pluginDir, 'dim', 'index.ts'),
    "import {\n  definePlugin,\n} from '@arcships/rutis'\nexport default definePlugin({ name: 'Sub', inject: ['partRegistry'], apply() {} })\n",
  );
  writeFileSync(
    path.join(pluginDir, 'package.json'),
    JSON.stringify({ name: 'sub-plugin', version: '1.0.0', license: 'MIT', dependencies: { '@arcships/rutis': '0.26.0' } }),
  );
  writeFileSync(
    path.join(pluginDir, 'package-lock.json'),
    JSON.stringify({
      name: 'sub-plugin',
      lockfileVersion: 3,
      packages: {
        '': { dependencies: { '@arcships/rutis': '0.26.0' } },
        'node_modules/@arcships/rutis': { version: '0.26.0' },
      },
    }),
  );

  const report = verifyPluginPort(pluginDir);
  assert.equal(report.ok, true, formatReport(report));

  mkdirSync(path.join(repo, 'packages', 'other'), { recursive: true });
  writeFileSync(path.join(repo, 'packages', 'other', 'touch.js'), 'export const x = 1\n');
  const outsideEdit = verifyPluginPort(pluginDir);
  assert.equal(outsideEdit.ok, false);
  assert.ok(outsideEdit.errors.some((e) => e.code === 'non_invasive_boundary_violation'));
});

test('validates multiline @arcships/rutis imports against dependencies and lockfile, and rejects missing or directory UI entries', (t) => {
  assert.equal(
    hasRuntimeRutisImport("import { x } from './x.js'\nimport type {\n  Plugin,\n} from '@arcships/rutis'\n"),
    false,
  );
  assert.equal(hasRuntimeRutisImport("import { type Plugin, type Context } from '@arcships/rutis'\n"), false);
  assert.equal(hasRuntimeRutisImport("import {\n  definePlugin,\n} from '@arcships/rutis'\n"), true);

  const dir = tempDir(t, 'dim-port-rutis-');
  mkdirSync(path.join(dir, 'dim', 'ui', 'subdir'), { recursive: true });
  writeFileSync(
    path.join(dir, 'dim', 'index.ts'),
    "import {\n  definePlugin,\n} from '@arcships/rutis'\nexport default definePlugin({ name: 'X', apply() {} })\n",
  );
  writeFileSync(path.join(dir, 'package.json'), JSON.stringify({ name: 'x', license: 'MIT', devDependencies: { '@arcships/rutis': '0.26.0' } }));
  writeFileSync(
    path.join(dir, 'package-lock.json'),
    JSON.stringify({ lockfileVersion: 3, packages: { '': {}, 'node_modules/@arcships/rutis': { version: '0.26.0', dev: true } } }),
  );
  writeFileSync(
    path.join(dir, 'dim-plugin.json'),
    JSON.stringify({
      name: 'rutis-no-deps-flag',
      version: '1.0.0',
      code: { entry: 'dim/index.ts' },
      ui: {
        version: 1,
        root: 'dim/ui',
        panels: [
          { id: 'missing-entry', title: { default: 'Missing' }, placement: 'session-panel', requires: [], methods: [] },
          { id: 'dir-entry', title: { default: 'Dir' }, entry: 'subdir', placement: 'session-panel', requires: [], methods: [] },
        ],
      },
    }),
  );

  const noDepsFlag = checkManifest(dir);
  assert.equal(noDepsFlag.ok, false);
  assert.ok(noDepsFlag.errors.some((e) => e.code === 'uninstalled_rutis_import'));
  assert.equal(noDepsFlag.errors.filter((e) => e.code === 'invalid_ui_entry').length, 2);

  writeFileSync(
    path.join(dir, 'dim-plugin.json'),
    JSON.stringify({
      name: 'rutis-dev-only',
      version: '1.0.0',
      dependencies: 'npm',
      code: { entry: 'dim/index.ts' },
    }),
  );
  const devOnly = checkManifest(dir);
  assert.equal(devOnly.ok, false);
  assert.ok(devOnly.errors.some((e) => e.code === 'missing_rutis_dependency'));
  assert.ok(devOnly.errors.some((e) => e.code === 'missing_rutis_in_lockfile'));
});

test('detects multi-host repos, missing npm lockfiles, runtime rutis imports, MCP cwd escapes, and UI errors', (t) => {
  const dir = tempDir(t);
  mkdirSync(path.join(dir, '.claude-plugin'), { recursive: true });
  mkdirSync(path.join(dir, 'dim', 'ui'), { recursive: true });
  writeFileSync(path.join(dir, '.claude-plugin', 'plugin.json'), '{"name":"multi"}\n');
  writeFileSync(path.join(dir, 'pnpm-lock.yaml'), 'lockfileVersion: 9.0\n');
  writeFileSync(path.join(dir, 'dim', 'index.ts'), "import { definePlugin } from '@arcships/rutis'\nexport default definePlugin({ name: 'X', apply() {} })\n");
  writeFileSync(path.join(dir, 'dim', 'mcp.json'), JSON.stringify({ mcpServers: { bad: { command: 'node', args: ['a.js'], cwd: '..' } } }));
  writeFileSync(path.join(dir, 'dim', 'ui', 'panel.js'), 'export function mount() {}\n');
  writeFileSync(
    path.join(dir, 'dim', 'hooks.json'),
    JSON.stringify({
      hooks: {
        PreToolUse: [{ hooks: [{ type: 'command', command: './dim/hook.sh' }] }],
        FutureEvent: [{ hooks: [{ type: 'command', command: 'echo hi' }] }],
      },
    }),
  );
  writeFileSync(
    path.join(dir, 'dim-plugin.json'),
    JSON.stringify({
      name: 'multi-bad',
      version: '1.0.0',
      code: { entry: 'dim/index.ts' },
      hooks: 'dim/hooks.json',
      mcp: 'dim/mcp.json',
      ui: {
        version: 1,
        root: 'dim/ui',
        panels: [
          {
            id: 'p1',
            title: { default: 'Panel' },
            entry: 'panel.js',
            placement: 'sidebar',
            requires: ['session.state', 'invalid.cap'],
            methods: [{ name: 'BadMethod', scope: 'session' }],
          },
        ],
      },
    }),
  );

  const res = checkManifest(dir);
  assert.equal(res.ok, false);
  const codes = new Set(res.errors.map((e) => e.code));
  assert.ok(codes.has('uninstalled_rutis_import'), [...codes].join(', '));
  assert.ok(codes.has('invalid_relative_hook'), [...codes].join(', '));
  assert.ok(codes.has('mcp_cwd_outside_root'), [...codes].join(', '));
  assert.ok(codes.has('invalid_ui_placement'), [...codes].join(', '));
  assert.ok(codes.has('invalid_ui_requires'), [...codes].join(', '));
  assert.ok(codes.has('invalid_ui_method_name'), [...codes].join(', '));
  assert.ok(res.warnings.some((w) => w.code === 'unsupported_hook_event'));
  assert.ok(res.notes.some((n) => n.code === 'multi_host_requires_native_flag'));

  writeFileSync(
    path.join(dir, 'dim-plugin.json'),
    JSON.stringify({ name: 'needs-lock', dependencies: 'npm', mcp: 'dim/mcp.json' }),
  );
  const missingLock = checkManifest(dir);
  assert.ok(missingLock.errors.some((e) => e.code === 'missing_npm_lockfile'));
});

test('enforces the open-source license gate and preserves attribution warnings', (t) => {
  const empty = tempDir(t);
  assert.equal(checkLicense(empty).errors[0].code, 'missing_license');

  const disallowed = tempDir(t);
  writeFileSync(path.join(disallowed, 'package.json'), JSON.stringify({ license: 'SSPL-1.0' }));
  assert.equal(checkLicense(disallowed).errors[0].code, 'disallowed_license');

  const unlicensed = tempDir(t);
  writeFileSync(path.join(unlicensed, 'package.json'), JSON.stringify({ license: 'UNLICENSED' }));
  assert.equal(checkLicense(unlicensed).errors[0].code, 'disallowed_license');

  const pkgOnly = tempDir(t);
  writeFileSync(path.join(pkgOnly, 'package.json'), JSON.stringify({ license: 'MIT OR Apache-2.0' }));
  const pkgOnlyRes = checkLicense(pkgOnly);
  assert.equal(pkgOnlyRes.ok, true);
  assert.ok(pkgOnlyRes.warnings.some((w) => w.code === 'missing_license_file'));

  const fileOnly = tempDir(t);
  writeFileSync(path.join(fileOnly, 'LICENSE'), MIT_TEXT);
  const fileOnlyRes = checkLicense(fileOnly);
  assert.equal(fileOnlyRes.ok, true);
  assert.equal(fileOnlyRes.license, 'MIT');

  const withException = tempDir(t);
  writeFileSync(path.join(withException, 'LICENSE'), MIT_TEXT);
  writeFileSync(
    path.join(withException, 'package.json'),
    JSON.stringify({ license: 'Apache-2.0 WITH LLVM-exception' }),
  );
  const withRes = checkLicense(withException);
  assert.equal(withRes.ok, true);
  assert.equal(withRes.license, 'Apache-2.0 WITH LLVM-exception');

  const disallowedWith = tempDir(t);
  writeFileSync(
    path.join(disallowedWith, 'package.json'),
    JSON.stringify({ license: 'SSPL-1.0 WITH LLVM-exception' }),
  );
  assert.equal(checkLicense(disallowedWith).errors[0].code, 'disallowed_license');
});

test('catches safety violations, runtime footguns, private rutis symbols, and non-dim entrypoints', (t) => {
  const dir = tempDir(t);
  mkdirSync(path.join(dir, 'dim'), { recursive: true });
  writeFileSync(
    path.join(dir, 'dim', 'bad.ts'),
    `const _0x1a2b = 'x'
const RUTIS = Symbol.for('rutis.leaf-plugin')
eval(atob('YWxlcnQoMSk='))
spawnSync('git', ['pull'])
ctx.use('sessionLifecycle').identity()
ctx.use('uiExtensions').register({})
const tool = {
  name: 'broken_tool',
  inputSchema: {
    type: 'object',
    oneOf: [{ type: 'object' }],
    properties: {
      badProp: { type: 'string', required: true },
      mixed: { type: 'string', anyOf: [{ type: 'string' }] },
    },
  },
}
`,
  );
  writeFileSync(path.join(dir, 'index.ts'), "const _0xfeed = 1\n");

  const res = checkSafetyBaselines(dir, { code: { entry: 'index.ts' }, ui: { version: 1 } });
  assert.equal(res.ok, false);
  const codes = new Set(res.errors.map((e) => e.code));
  assert.ok(codes.has('obfuscated_code_signature'));
  assert.ok(codes.has('encoded_eval_loader'));
  assert.ok(codes.has('silent_self_update_code'));
  assert.ok(codes.has('session_lifecycle_no_identity'));
  assert.ok(codes.has('duplicate_ui_registration'));
  assert.ok(codes.has('invalid_tool_schema'));
  assert.ok(res.warnings.some((w) => w.code === 'internal_rutis_symbol'));
  assert.ok(res.errors.some((e) => e.code === 'obfuscated_code_signature' && e.file === 'index.ts'));

  assert.equal(
    validateStrictToolSchema({
      type: 'object',
      properties: { text: { type: 'string' } },
      required: ['text'],
      additionalProperties: false,
    }).length,
    0,
  );
});

test('refuses file:// URLs and raw 40-char commit SHAs in --ref', () => {
  const fileUrl = checkUpstreamRef({ upstreamUrl: 'file:///tmp/repo.git' });
  assert.equal(fileUrl.ok, false);
  assert.equal(fileUrl.errors[0].code, 'unsupported_git_transport');

  const rawSha = checkUpstreamRef({
    upstreamUrl: 'https://github.com/example/repo.git',
    ref: 'a'.repeat(40),
  });
  assert.equal(rawSha.ok, false);
  assert.equal(rawSha.errors[0].code, 'raw_sha_ref_unsupported');
});

test('verifies https:// upstream reachability, annotated tag dereferencing, and commit matching', async (t) => {
  const execPath = spawnSync('git', ['--exec-path'], { encoding: 'utf8' }).stdout.trim();
  const httpBackend = path.join(execPath, 'git-http-backend');
  const hasOpenssl = spawnSync('openssl', ['version'], { encoding: 'utf8' }).status === 0;
  if (process.platform === 'win32' || !existsSync(httpBackend) || !hasOpenssl) {
    t.skip('requires Unix git-http-backend and openssl');
    return;
  }

  const root = tempDir(t, 'dim-port-https-');
  const work = path.join(root, 'work');
  const repos = path.join(root, 'repos');
  const bare = path.join(repos, 'sample.git');
  mkdirSync(work, { recursive: true });
  mkdirSync(repos, { recursive: true });
  const commitSha = initUpstreamRepo(work);
  runGit(work, ['tag', '-a', 'v1.0.0', '-m', 'release v1.0.0']);
  assert.equal(spawnSync('git', ['clone', '--bare', work, bare]).status, 0);
  runGit(bare, ['config', 'http.uploadpack', 'true']);

  const keyPath = path.join(root, 'server.key');
  const certPath = path.join(root, 'server.crt');
  assert.equal(
    spawnSync('openssl', [
      'req', '-x509', '-newkey', 'rsa:2048', '-nodes',
      '-keyout', keyPath, '-out', certPath, '-days', '1',
      '-subj', '/CN=127.0.0.1', '-addext', 'subjectAltName=IP:127.0.0.1',
    ]).status,
    0,
  );

  const server = https.createServer({ key: readFileSync(keyPath), cert: readFileSync(certPath) }, (req, res) => {
    const urlObj = new URL(req.url, 'https://127.0.0.1');
    const child = spawn(httpBackend, [], {
      env: {
        ...process.env,
        GIT_PROJECT_ROOT: repos,
        GIT_HTTP_EXPORT_ALL: '1',
        PATH_INFO: urlObj.pathname,
        QUERY_STRING: urlObj.search.replace(/^\?/, ''),
        REQUEST_METHOD: req.method,
        CONTENT_TYPE: req.headers['content-type'] || '',
        CONTENT_LENGTH: req.headers['content-length'] || '',
        REMOTE_ADDR: '127.0.0.1',
      },
    });
    req.pipe(child.stdin);
    const chunks = [];
    child.stdout.on('data', (c) => chunks.push(c));
    child.on('close', () => {
      const raw = Buffer.concat(chunks);
      const idx = raw.indexOf('\r\n\r\n');
      const sepLen = idx >= 0 ? 4 : 2;
      const splitAt = idx >= 0 ? idx : raw.indexOf('\n\n');
      const headers = {};
      let status = 200;
      for (const line of raw.subarray(0, splitAt).toString('utf8').split(/\r?\n/)) {
        const colon = line.indexOf(':');
        if (colon < 0) continue;
        const k = line.slice(0, colon).trim();
        const v = line.slice(colon + 1).trim();
        if (k.toLowerCase() === 'status') status = parseInt(v, 10) || 200;
        else headers[k] = v;
      }
      res.writeHead(status, headers);
      res.end(raw.subarray(splitAt + sepLen));
    });
  });

  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise((resolve) => { server.closeAllConnections?.(); server.close(resolve); }));
  const { port } = server.address();

  const runCli = (...extraArgs) =>
    new Promise((resolve, reject) => {
      const child = spawn(process.execPath, [SCRIPT, work, '--skip-git-boundary', ...extraArgs], {
        env: { ...process.env, GIT_SSL_CAINFO: certPath },
        stdio: ['ignore', 'pipe', 'pipe'],
      });
      let out = '';
      let err = '';
      child.stdout.on('data', (c) => { out += c.toString('utf8'); });
      child.stderr.on('data', (c) => { err += c.toString('utf8'); });
      child.on('error', reject);
      child.on('close', (status) => resolve({ status, out, err }));
    });

  addCleanDimAdapter(work);

  const okTag = await runCli(
    '--upstream-url', `https://127.0.0.1:${port}/sample.git`,
    '--ref', 'v1.0.0',
    '--expected-commit', commitSha,
    '--json',
  );
  assert.equal(okTag.status, 0, `${okTag.out}\n${okTag.err}`);
  assert.equal(JSON.parse(okTag.out).ok, true);

  const badCommit = await runCli(
    '--upstream-url', `https://127.0.0.1:${port}/sample.git`,
    '--ref', 'v1.0.0',
    '--expected-commit', '0'.repeat(40),
    '--json',
  );
  assert.equal(badCommit.status, 1);
  assert.ok(JSON.parse(badCommit.out).errors.some((e) => e.code === 'upstream_commit_mismatch'));

  const missingRepo = await runCli(
    '--upstream-url', `https://127.0.0.1:${port}/missing.git`,
    '--json',
  );
  assert.equal(missingRepo.status, 1);
  assert.ok(JSON.parse(missingRepo.out).errors.some((e) => e.code === 'upstream_unreachable'));
});
