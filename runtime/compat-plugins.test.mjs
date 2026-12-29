import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import fs from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'

import compatPlugins from './plugins/compat-plugins/index.mts'
import { checkBundleUpdate, installBundle, removeOwnedBundle } from './plugins/compat-plugins/installer.mts'
import { discoverBundles, inspectBundleDir, readManifest } from './plugins/compat-plugins/manifest.mts'
import { MarketplaceRegistry } from './plugins/compat-plugins/marketplace.mts'
import { translateHooksConfig, translateMcpConfig, translateMcpServers } from './plugins/compat-plugins/translate.mts'

async function withTempDir(fn) {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'dim-compat-test-'))
  try {
    return await fn(dir)
  } finally {
    await fs.rm(dir, { recursive: true, force: true })
  }
}

async function writeJson(filePath, value) {
  await fs.mkdir(path.dirname(filePath), { recursive: true })
  await fs.writeFile(filePath, `${JSON.stringify(value, null, 2)}\n`, 'utf8')
}

function git(cwd, args) {
  execFileSync('git', args, {
    cwd,
    stdio: 'pipe',
    env: {
      ...process.env,
      GIT_AUTHOR_NAME: 'Test',
      GIT_AUTHOR_EMAIL: 'test@example.com',
      GIT_COMMITTER_NAME: 'Test',
      GIT_COMMITTER_EMAIL: 'test@example.com',
    },
  })
}

function createMemoryMarketplaceStore() {
  let current = { version: 1, marketplaces: {} }
  return {
    async read() {
      return structuredClone(current)
    },
    async update(change) {
      const result = await change(structuredClone(current))
      current = result.state
      return result.value
    },
  }
}

test('manifest precedence favors codex over claude and validates paths', async () => {
  await withTempDir(async tmp => {
    const dir = path.join(tmp, 'dual')
    await writeJson(path.join(dir, '.codex-plugin', 'plugin.json'), {
      name: 'dual-kit',
      version: '1.2.3',
      interface: { displayName: 'Dual Kit', shortDescription: 'Codex wins' },
    })
    await writeJson(path.join(dir, '.claude-plugin', 'plugin.json'), {
      name: 'claude-shadowed',
      description: 'Claude loses',
    })
    const manifest = await readManifest(dir)
    assert.equal(manifest.format, 'codex')
    assert.equal(manifest.name, 'dual-kit')
    assert.equal(manifest.description, 'Codex wins')
    assert.equal(manifest.interface?.displayName, 'Dual Kit')

    const claudeOnly = path.join(tmp, 'claude-only')
    await writeJson(path.join(claudeOnly, '.claude-plugin', 'plugin.json'), {
      name: 'claude-kit',
      description: 'From Claude',
    })
    const claudeManifest = await readManifest(claudeOnly)
    assert.equal(claudeManifest.format, 'claude')
    assert.equal(claudeManifest.name, 'claude-kit')
  })
})

test('discovery scans owned root ahead of read-only shared root and shadows duplicates', async () => {
  await withTempDir(async tmp => {
    const owned = path.join(tmp, 'owned')
    const shared = path.join(tmp, 'shared')

    await writeJson(path.join(owned, 'alpha', '.codex-plugin', 'plugin.json'), {
      name: 'alpha',
      version: '2.0.0',
    })
    await writeJson(path.join(shared, 'alpha', '.claude-plugin', 'plugin.json'), {
      name: 'alpha',
      version: '1.0.0',
    })
    await writeJson(path.join(shared, 'beta', '.claude-plugin', 'plugin.json'), {
      name: 'beta',
      version: '0.5.0',
    })
    await fs.mkdir(path.join(shared, '.installing-temp', '.codex-plugin'), { recursive: true })
    await writeJson(path.join(shared, '.installing-temp', '.codex-plugin', 'plugin.json'), {
      name: 'ignored-staging',
    })

    const result = await discoverBundles([
      { dir: owned, origin: 'installed', readOnly: false },
      { dir: shared, origin: 'shared', readOnly: true },
    ])
    assert.deepEqual(
      result.bundles.map(b => [b.name, b.origin, b.readOnly, b.manifest.version]),
      [
        ['alpha', 'installed', false, '2.0.0'],
        ['beta', 'shared', true, '0.5.0'],
      ],
    )
    await assert.rejects(
      () => removeOwnedBundle(owned, result.bundles[1]),
      err => err.code === 'read_only_plugin',
    )
  })
})

test('interrupted removal keeps a previously enabled shared copy inactive on restart', async () => {
  await withTempDir(async home => {
    const shared = path.join(home, '.agents', 'plugins', 'kit')
    const source = path.join(home, 'source')
    for (const dir of [shared, source]) {
      await writeJson(path.join(dir, '.codex-plugin', 'plugin.json'), { name: 'kit' })
    }
    await fs.mkdir(path.join(shared, 'bin'))
    const state = new Map()
    let interruptAfterRemoval
    let active = false
    const start = async () => {
      let dispatch
      const services = {
        hostPlatform: { info: async () => ({ home }) },
        managementMethods: {
          register(namespace, _, handler) {
            if (namespace === 'compat_plugin') dispatch = handler
          },
        },
        pluginFiles: {
          async createDirectory({ name }) {
            const dir = path.join(home, name)
            await fs.mkdir(dir, { recursive: true })
            return dir
          },
          async withLock({ name }, change) {
            if (interruptAfterRemoval && !existsSync(interruptAfterRemoval)) {
              throw new Error('interrupted after deletion')
            }
            const { text, value } = await change(state.get(name) ?? null)
            if (text !== undefined) state.set(name, text)
            return value
          },
        },
        toolchains: {
          async registerRuntime() { active = true },
          async withdrawRuntime() { active = false },
        },
      }
      await compatPlugins.apply({ use: name => services[name] })
      return (action, params = {}) => dispatch({ method: `compat_plugin.${action}`, params })
    }
    const call = await start()
    assert.equal((await call('enable', { name: 'kit' })).value.enabled, true)
    assert.equal(active, true)
    assert.equal((await call('remove', { name: 'kit' })).code, 'read_only_plugin')
    assert.equal(active, true)
    const installed = await call('install', { source, enable: false })
    assert.equal(installed.value.plugin.origin, 'installed')
    assert.equal(active, false)
    interruptAfterRemoval = installed.value.plugin.root
    const removed = await call('remove', { name: 'kit' })
    assert.equal(removed.message, 'interrupted after deletion')
    interruptAfterRemoval = undefined
    const restarted = await start()
    const [fallback] = (await restarted('list')).value.plugins
    assert.equal(fallback.origin, 'shared')
    assert.equal(fallback.enabled, false)
    assert.equal(active, false)
  })
})

test('MCP translator applies compat transforms with per-server fault isolation', async () => {
  await withTempDir(async tmp => {
    const root = await fs.realpath(tmp)
    const sub = path.join(root, 'srv')
    await fs.mkdir(sub, { recursive: true })
    const mcpPath = path.join(root, '.mcp.json')
    await writeJson(mcpPath, {
      mcpServers: {
        stdioOk: {
          command: '${CLAUDE_PLUGIN_ROOT}/bin/tool',
          args: ['--root', '${CODEX_PLUGIN_ROOT}', '--data', '${CLAUDE_PLUGIN_DATA}'],
          cwd: 'srv',
          env: {
            PLUGIN_DIR: '${CLAUDE_PLUGIN_ROOT}',
            DATA_DIR: '${CLAUDE_PLUGIN_DATA}',
          },
        },
        httpInferred: {
          url: 'https://example.com/mcp',
          http_headers: { Authorization: 'Bearer tok' },
          oauth_resource: 'https://example.com/resource',
        },
        headerConflict: {
          url: 'https://example.com/conflict',
          headers: { A: '1' },
          http_headers: { B: '2' },
        },
        badOauth: {
          url: 'https://example.com/bad',
          oauth_resource: 'not-a-url',
        },
        escapingCwd: {
          command: 'node',
          cwd: '../..',
        },
      },
    })

    const dataDir = path.join(root, 'plugin-data')
    const translated = await translateMcpConfig(mcpPath, root, dataDir)
    assert.ok(translated.document)
    assert.deepEqual(Object.keys(translated.document.mcpServers).sort(), ['httpInferred', 'stdioOk'])
    assert.deepEqual(translated.document.mcpServers.stdioOk, {
      type: 'stdio',
      command: `${root}/bin/tool`,
      args: ['--root', root, '--data', dataDir],
      env: { PLUGIN_DIR: root, DATA_DIR: dataDir },
      cwd: 'srv',
    })
    assert.deepEqual(translated.document.mcpServers.httpInferred, {
      type: 'http',
      url: 'https://example.com/mcp',
      headers: { Authorization: 'Bearer tok' },
    })
    assert.equal(translated.warnings.length, 3)

    const bareMcpPath = path.join(root, '.bare-mcp.json')
    await writeJson(bareMcpPath, {
      'nowledge-mem': {
        type: 'http',
        url: 'http://127.0.0.1:14242/mcp',
        headers: { APP: 'DimAgent' },
      },
    })
    const bareTranslated = await translateMcpConfig(bareMcpPath, root)
    assert.ok(bareTranslated.document)
    assert.equal(bareTranslated.warnings.length, 0)
    assert.deepEqual(bareTranslated.document.mcpServers['nowledge-mem'], {
      type: 'http',
      url: 'http://127.0.0.1:14242/mcp',
      headers: { APP: 'DimAgent' },
    })
  })
})

test('Hooks translator exports quoted POSIX root/data env without fragile splicing, substitutes on win32, and isolates invalid entries', async () => {
  await withTempDir(async tmp => {
    const trickyRoot = path.join(tmp, "bundle$HOME'dir")
    const trickyData = path.join(tmp, 'data$USER')
    await fs.mkdir(trickyRoot, { recursive: true })
    await fs.mkdir(trickyData, { recursive: true })
    const root = await fs.realpath(trickyRoot)
    const dataDir = await fs.realpath(trickyData)
    const hooksPath = path.join(root, 'hooks.json')
    await writeJson(hooksPath, {
      hooks: {
        PreToolUse: [
          {
            matcher: 'exec',
            hooks: [
              {
                command: 'printf "%s|%s|%s" "$CLAUDE_PLUGIN_ROOT" "${CODEX_PLUGIN_ROOT}" "$CLAUDE_PLUGIN_DATA"',
                commandWindows: '"%CLAUDE_PLUGIN_ROOT%\\bin\\check.cmd" "$env:PLUGIN_ROOT" "%CLAUDE_PLUGIN_DATA%"',
                timeout: 1.2,
                onFailure: 'block',
              },
              {
                type: 'command',
                command: 'echo bad',
                timeout: -5,
              },
            ],
          },
        ],
      },
    })
    const posixTranslated = await translateHooksConfig(hooksPath, root, {
      platform: 'darwin',
      dataDir,
    })
    assert.ok(posixTranslated.document)
    assert.equal(posixTranslated.warnings.length, 1)
    const quotedRoot = `'${root.replaceAll("'", "'\\''")}'`
    const quotedData = `'${dataDir.replaceAll("'", "'\\''")}'`
    const expectedPosixCmd =
      `export CLAUDE_PLUGIN_ROOT=${quotedRoot} CODEX_PLUGIN_ROOT=${quotedRoot} PLUGIN_ROOT=${quotedRoot} CLAUDE_PLUGIN_DATA=${quotedData}; ` +
      'printf "%s|%s|%s" "$CLAUDE_PLUGIN_ROOT" "${CODEX_PLUGIN_ROOT}" "$CLAUDE_PLUGIN_DATA"'
    assert.deepEqual(posixTranslated.document.hooks.PreToolUse, [
      {
        matcher: 'exec',
        hooks: [
          {
            type: 'command',
            command: expectedPosixCmd,
            commandWindows: `"${root}\\bin\\check.cmd" "${root}" "${dataDir}"`,
            timeout: 2,
            onFailure: 'block',
          },
        ],
      },
    ])

    if (process.platform !== 'win32') {
      const rendered = execFileSync('/bin/sh', ['-c', expectedPosixCmd], { encoding: 'utf8' })
      assert.equal(rendered, `${root}|${root}|${dataDir}`)
    }

    const winTranslated = await translateHooksConfig(hooksPath, root, {
      platform: 'win32',
      dataDir,
    })
    assert.ok(winTranslated.document)
    assert.equal(
      winTranslated.document.hooks.PreToolUse[0].hooks[0].command,
      `printf "%s|%s|%s" "${root}" "${root}" "${dataDir}"`,
    )
  })
})

test('Git installer installs bundle, sets bin +x, records provenance, and checks updates', async () => {
  await withTempDir(async tmp => {
    const repoDir = path.join(tmp, 'remote-repo')
    const ownedDir = path.join(tmp, 'owned')
    await writeJson(path.join(repoDir, '.codex-plugin', 'plugin.json'), {
      name: 'git-kit',
      version: '0.1.0',
    })
    await fs.mkdir(path.join(repoDir, 'bin'), { recursive: true })
    await fs.writeFile(path.join(repoDir, 'bin', 'hello'), '#!/bin/sh\necho hi\n', { mode: 0o644 })
    git(repoDir, ['init', '-b', 'main'])
    git(repoDir, ['add', '.'])
    git(repoDir, ['commit', '-m', 'init'])

    const installed = await installBundle({
      ownedDir,
      source: `file://${repoDir}`,
    })
    assert.equal(installed.name, 'git-kit')
    assert.ok(installed.provenance?.resolvedRevision)
    assert.ok(installed.binDir)
    if (process.platform !== 'win32') {
      const binStat = await fs.stat(path.join(installed.binDir, 'hello'))
      assert.ok((binStat.mode & 0o111) !== 0)
    }

    const currentCheck = await checkBundleUpdate(installed)
    assert.equal(currentCheck.status, 'current')

    await writeJson(path.join(repoDir, '.codex-plugin', 'plugin.json'), {
      name: 'git-kit',
      version: '0.2.0',
    })
    git(repoDir, ['add', '.'])
    git(repoDir, ['commit', '-m', 'bump'])

    const outdatedCheck = await checkBundleUpdate(installed)
    assert.equal(outdatedCheck.status, 'outdated')
    assert.notEqual(outdatedCheck.currentRevision, outdatedCheck.latestRevision)
  })
})

test('marketplace management pages preserve exact targets and reject stale or ambiguous reads', async () => {
  await withTempDir(async home => {
    const state = new Map()
    let dispatch
    const services = {
      hostPlatform: { info: async () => ({ home }) },
      managementMethods: {
        register(namespace, declarations, handler) {
          if (namespace !== 'compat_marketplace') return
          assert.equal(declarations.find(d => d.name === 'compat_marketplace.page').mutating, false)
          dispatch = handler
        },
      },
      pluginFiles: {
        async createDirectory({ name }) {
          const dir = path.join(home, name)
          await fs.mkdir(dir, { recursive: true })
          return dir
        },
        async withLock({ name }, change) {
          const { text, value } = await change(state.get(name) ?? null)
          if (text !== undefined) state.set(name, text)
          return value
        },
      },
    }
    await compatPlugins.apply({ use: name => services[name] })
    const call = (action, params) => dispatch({ method: `compat_marketplace.${action}`, params })
    const source = path.join(home, 'market')
    const file = path.join(source, '.agents', 'plugins', 'marketplace.json')
    const marketplace = 'acme'
    const filters = { marketplace, query: ' Match ', category: ' Tools ' }
    const plugins = Array.from({ length: 10_000 }, (_, i) => ({
      name: `kit-${i}`, version: '1.0', category: 'tools', description: `Match ${i}`, source: './kit',
    }))
    await writeJson(file, { plugins: [] })
    assert.equal((await call('add', { source, name: marketplace })).kind, 'value')
    for (const count of [0, 1, 47, 48, 49, 10_000]) {
      const entries = plugins.slice(0, count)
      if (count < 10_000) entries.unshift(
        { name: 'hidden', category: 'tools' }, { name: 'match', category: 'other' },
      )
      await writeJson(file, { plugins: entries })
      const { items } = (await call('items', filters)).value
      assert.equal(items.length, count)
      const cards = []
      let continuation = {}
      do {
        const { value: page } = await call('page', { ...filters, ...continuation })
        assert.equal(page.total, count)
        assert.equal(page.cards.length, Math.min(48, count - cards.length))
        if (cards.length) assert.equal(page.revision, continuation.revision)
        cards.push(...page.cards)
        assert.equal('next' in page, cards.length < count)
        continuation = { after: page.next, revision: page.revision }
      } while (continuation.after)
      assert.deepEqual(cards, items.map(({ marketplace, name, version, category, description }) =>
        ({ marketplace, name, version, category, description })))
    }

    const entries = plugins.slice(0, 49)
    await writeJson(file, { plugins: entries })
    const { next: after, revision } = (await call('page', { ...filters, limit: 2 })).value
    const request = { marketplace, query: 'match', category: 'tools', limit: 2, after, revision }
    assert.equal((await call('page', request)).value.cards[0].name, 'kit-2')
    for (const limit of [0, -1, 49, 1.5, '2', null]) {
      assert.equal((await call('page', { marketplace, limit })).code, 'invalid_params')
    }
    for (const change of [
      { marketplace: '' }, { marketplace: 'other' }, { query: 'kit' }, { category: 'other' }, { limit: 3 },
      { after: undefined }, { after: 2 }, { after: `4${after.slice(1)}` }, { after: null },
      { revision: undefined }, { revision: '' }, { revision: 1 }, { revision: '0'.repeat(64) },
    ]) {
      assert.equal((await call('page', { ...request, ...change })).code, 'invalid_params')
    }
    await fs.writeFile(file, '{', 'utf8')
    assert.equal((await call('page', request)).code, 'invalid_marketplace')
    await fs.rename(source, `${source}-unavailable`)
    assert.equal((await call('page', request)).code, 'ENOENT')
    await fs.rename(`${source}-unavailable`, source)

    entries[48] = { ...entries[48], source: './alt' }
    await writeJson(file, { plugins: entries })
    assert.equal((await call('page', request)).code, 'catalog_changed')

    await writeJson(file, { plugins: plugins.slice(0, 49) })
    await compatPlugins.apply({ use: name => services[name] })
    assert.equal((await call('page', request)).code, 'catalog_changed')

    entries[0] = { name: 'kit-48', category: 'other', version: 'first' }
    await writeJson(file, { plugins: entries })
    const onlyLast = { ...filters, query: 'match 48' }
    assert.equal((await call('items', onlyLast)).value.items.length, 1)
    const failed = await call('page', onlyLast)
    assert.equal(failed.code, 'ambiguous_target')
    assert.match(failed.message, /kit-48@acme/)
    const target = 'kit-48@acme'
    assert.equal((await call('info', { target })).value.version, 'first')
    assert.equal((await call('install', { target })).code, 'unsupported_source')

    await writeJson(file, { plugins: plugins.slice(0, 49) })
    const first = (await call('page', filters)).value
    assert.equal(first.cards.length, 48)
    assert.ok(first.next)
    assert.equal((await call('remove', { name: marketplace })).kind, 'value')
    assert.equal((await call('page', { ...filters, after: first.next, revision: first.revision })).code, 'catalog_changed')
    assert.equal((await call('page', filters)).code, 'marketplace_not_found')
  })
})

test('MarketplaceRegistry parses Codex/Claude catalogs, synthesizes loose skills, and rejects npm install', async () => {
  await withTempDir(async tmp => {
    const mktDir = path.join(tmp, 'local-market')
    const cacheDir = path.join(tmp, 'marketplaces')
    const ownedDir = path.join(tmp, 'owned')

    await writeJson(path.join(mktDir, '.claude-plugin', 'marketplace.json'), {
      name: 'acme',
      description: 'Acme catalog',
      plugins: [
        {
          name: 'bundle-one',
          description: 'Regular local bundle',
          source: './plugins/bundle-one',
          category: 'dev',
        },
        {
          name: 'loose-pack',
          description: 'Loose skill synthesis',
          strict: false,
          skills: ['./loose/skill-a', './loose/skill-b'],
          category: 'skills',
        },
        {
          name: 'npm-only',
          source: { source: 'npm', package: '@acme/tool' },
        },
      ],
    })
    await writeJson(path.join(mktDir, 'plugins', 'bundle-one', '.claude-plugin', 'plugin.json'), {
      name: 'bundle-one',
      version: '1.0.0',
    })
    await fs.mkdir(path.join(mktDir, 'loose', 'skill-a'), { recursive: true })
    await fs.writeFile(
      path.join(mktDir, 'loose', 'skill-a', 'SKILL.md'),
      '---\nname: skill-a\ndescription: Skill A\n---\nBody A\n',
    )
    await fs.mkdir(path.join(mktDir, 'loose', 'skill-b'), { recursive: true })
    await fs.writeFile(
      path.join(mktDir, 'loose', 'skill-b', 'SKILL.md'),
      '---\nname: skill-b\ndescription: Skill B\n---\nBody B\n',
    )

    const registry = new MarketplaceRegistry({
      store: createMemoryMarketplaceStore(),
      marketplacesDir: cacheDir,
      ownedBundlesDir: ownedDir,
    })

    const added = await registry.add({
      source: path.join(mktDir, '.claude-plugin', 'marketplace.json'),
    })
    assert.equal(added.marketplace.name, 'acme')
    assert.equal(added.itemCount, 3)

    const items = await registry.items({ marketplace: 'acme' })
    assert.equal(items.length, 3)
    assert.equal(items.find(i => i.name === 'npm-only')?.installable, false)

    const installedRegular = await registry.install({ target: 'bundle-one@acme' })
    assert.equal(installedRegular.name, 'bundle-one')
    assert.equal(installedRegular.provenance?.marketplace, 'acme')

    const installedLoose = await registry.install({ target: 'loose-pack@acme' })
    assert.equal(installedLoose.name, 'loose-pack')
    assert.equal(installedLoose.provenance?.generated, true)
    assert.ok(installedLoose.skillsDir)
    const skillDirs = (await fs.readdir(installedLoose.skillsDir)).sort()
    assert.deepEqual(skillDirs, ['skill-a', 'skill-b'])

    await assert.rejects(
      () => registry.install({ target: 'npm-only@acme' }),
      err => err.code === 'unsupported_source',
    )
  })
})

test('MarketplaceRegistry honors sha/commit pins and records git marketplace revision for local items', async () => {
  await withTempDir(async tmp => {
    const pinnedRepo = path.join(tmp, 'pinned-repo')
    const gitMktRepo = path.join(tmp, 'git-market-repo')
    const cacheDir = path.join(tmp, 'cache')
    const ownedDir = path.join(tmp, 'owned')

    await writeJson(path.join(pinnedRepo, '.claude-plugin', 'plugin.json'), {
      name: 'pinned-kit',
      version: '1.0.0',
    })
    git(pinnedRepo, ['init', '-b', 'main'])
    git(pinnedRepo, ['add', '.'])
    git(pinnedRepo, ['commit', '-m', 'v1'])
    const commit1 = execFileSync('git', ['rev-parse', 'HEAD'], {
      cwd: pinnedRepo,
      encoding: 'utf8',
    }).trim()

    await writeJson(path.join(pinnedRepo, '.claude-plugin', 'plugin.json'), {
      name: 'pinned-kit',
      version: '2.0.0',
    })
    git(pinnedRepo, ['add', '.'])
    git(pinnedRepo, ['commit', '-m', 'v2'])

    await writeJson(path.join(gitMktRepo, '.claude-plugin', 'marketplace.json'), {
      name: 'git-mkt',
      plugins: [
        {
          name: 'pinned-kit',
          source: { source: 'url', url: `file://${pinnedRepo}`, commit: commit1 },
        },
        {
          name: 'local-member',
          source: './plugins/local-member',
        },
      ],
    })
    await writeJson(path.join(gitMktRepo, 'plugins', 'local-member', '.codex-plugin', 'plugin.json'), {
      name: 'local-member',
      version: '0.3.0',
    })
    git(gitMktRepo, ['init', '-b', 'main'])
    git(gitMktRepo, ['add', '.'])
    git(gitMktRepo, ['commit', '-m', 'market v1'])
    const mktCommit = execFileSync('git', ['rev-parse', 'HEAD'], {
      cwd: gitMktRepo,
      encoding: 'utf8',
    }).trim()

    const registry = new MarketplaceRegistry({
      store: createMemoryMarketplaceStore(),
      marketplacesDir: cacheDir,
      ownedBundlesDir: ownedDir,
    })

    await registry.add({ source: `file://${gitMktRepo}` })

    const installedPinned = await registry.install({ target: 'pinned-kit@git-mkt' })
    assert.equal(installedPinned.manifest.version, '1.0.0')
    assert.equal(installedPinned.provenance?.resolvedRevision, commit1)
    const pinnedCheck = await checkBundleUpdate(installedPinned)
    assert.equal(pinnedCheck.status, 'current')

    const installedMember = await registry.install({ target: 'local-member@git-mkt' })
    assert.equal(installedMember.provenance?.resolvedRevision, mktCommit)
    const memberCheck = await checkBundleUpdate(installedMember)
    assert.equal(memberCheck.status, 'current')
  })
})

test('inspectBundleDir and compat_plugin.inspect warn on unsupported Claude/Codex components without failing', async () => {
  await withTempDir(async home => {
    const bundleDir = path.join(home, 'bundle')
    await writeJson(path.join(bundleDir, '.claude-plugin', 'plugin.json'), {
      name: 'rich-kit',
      version: '1.0.0',
      commands: './custom-commands',
      agents: './agents',
      statusLine: { type: 'command', command: 'echo status' },
      lspServers: { rust: { command: 'rust-analyzer' } },
      outputStyles: './styles',
    })
    await fs.mkdir(path.join(bundleDir, 'agents'), { recursive: true })
    await fs.mkdir(path.join(bundleDir, 'commands'), { recursive: true })

    const bundle = await inspectBundleDir(bundleDir, 'installed', false)
    assert.deepEqual(bundle.warnings, [
      "Unsupported component 'commands' ignored; use skills/ in Dim",
      "Unsupported component 'agents' ignored; use skills/ in Dim",
      "Unsupported component 'statusLine' ignored; not supported in Dim",
      "Unsupported component 'lspServers' ignored; not supported in Dim",
      "Unsupported component 'outputStyles' ignored; use skills/ in Dim",
    ])

    const dirOnly = path.join(home, 'dir-only')
    await writeJson(path.join(dirOnly, '.codex-plugin', 'plugin.json'), {
      name: 'dir-only-kit',
    })
    await fs.mkdir(path.join(dirOnly, 'agents'), { recursive: true })
    await fs.mkdir(path.join(dirOnly, 'outputStyles'), { recursive: true })
    const dirOnlyBundle = await inspectBundleDir(dirOnly, 'installed', false)
    assert.deepEqual(dirOnlyBundle.warnings, [
      "Unsupported component 'agents' ignored; use skills/ in Dim",
      "Unsupported component 'outputStyles' ignored; use skills/ in Dim",
    ])

    const state = new Map()
    let dispatch
    const services = {
      hostPlatform: { info: async () => ({ home }) },
      managementMethods: {
        register(namespace, _, handler) {
          if (namespace === 'compat_plugin') dispatch = handler
        },
      },
      pluginFiles: {
        async createDirectory({ name }) {
          const dir = path.join(home, name)
          await fs.mkdir(dir, { recursive: true })
          return dir
        },
        async withLock({ name }, change) {
          const { text, value } = await change(state.get(name) ?? null)
          if (text !== undefined) state.set(name, text)
          return value
        },
      },
    }
    await compatPlugins.apply({ use: name => services[name] })
    const call = (action, params = {}) => dispatch({ method: `compat_plugin.${action}`, params })
    const installed = await call('install', { source: bundleDir, enable: false })
    assert.equal(installed.kind, 'value')
    assert.deepEqual(installed.value.plugin.warnings, bundle.warnings)

    const inspected = await call('inspect', { name: 'rich-kit' })
    assert.equal(inspected.kind, 'value')
    assert.deepEqual(inspected.value.warnings, bundle.warnings)
  })
})

test('inline mcpServers object map in .claude-plugin/plugin.json translates and registers runtime MCP servers', async () => {
  await withTempDir(async home => {
    const bundleDir = path.join(home, 'ts-stack')
    await writeJson(path.join(bundleDir, '.claude-plugin', 'plugin.json'), {
      name: 'ts-stack',
      version: '1.2.0',
      mcpServers: {
        'ts-helper': {
          command: 'node',
          args: ['${CLAUDE_PLUGIN_ROOT}/mcp/server.js', '--data', '${CLAUDE_PLUGIN_DATA}'],
          env: {
            PLUGIN_ROOT: '${CLAUDE_PLUGIN_ROOT}',
          },
        },
        broken: 'not-an-object',
      },
    })
    await writeJson(path.join(bundleDir, '.mcp.json'), {
      mcpServers: {
        shadowed: { command: 'echo', args: ['should-not-load'] },
      },
    })

    const manifest = await readManifest(bundleDir)
    assert.equal(manifest.format, 'claude')
    assert.ok(manifest.mcpServers && typeof manifest.mcpServers === 'object')

    const bundle = await inspectBundleDir(bundleDir, 'installed', false)
    assert.equal(bundle.mcpPath, undefined)
    assert.ok(bundle.inlineMcpServers)
    assert.deepEqual(Object.keys(bundle.inlineMcpServers).sort(), ['broken', 'ts-helper'])

    const dataDir = path.join(home, 'data-dir')
    const translated = await translateMcpServers(bundle.inlineMcpServers, bundle.realRoot, dataDir)
    assert.ok(translated.document)
    assert.deepEqual(Object.keys(translated.document.mcpServers), ['ts-helper'])
    assert.deepEqual(translated.document.mcpServers['ts-helper'], {
      type: 'stdio',
      command: 'node',
      args: [`${bundle.realRoot}/mcp/server.js`, '--data', dataDir],
      env: { PLUGIN_ROOT: bundle.realRoot },
    })
    assert.equal(translated.warnings.length, 1)
    assert.match(translated.warnings[0], /broken/)

    const badDir = path.join(home, 'bad-mcp-type')
    await writeJson(path.join(badDir, '.claude-plugin', 'plugin.json'), {
      name: 'bad-mcp-type',
      mcpServers: ['not-valid'],
    })
    await assert.rejects(
      () => readManifest(badDir),
      err => err.code === 'invalid_manifest' && /mcpServers must be a string or JSON object/.test(err.message),
    )

    const registeredMcp = []
    const state = new Map()
    let dispatch
    const services = {
      hostPlatform: { info: async () => ({ home }) },
      managementMethods: {
        register(namespace, _, handler) {
          if (namespace === 'compat_plugin') dispatch = handler
        },
      },
      pluginFiles: {
        async createDirectory({ name }) {
          const dir = path.join(home, name)
          await fs.mkdir(dir, { recursive: true })
          return dir
        },
        async withLock({ name }, change) {
          const { text, value } = await change(state.get(name) ?? null)
          if (text !== undefined) state.set(name, text)
          return value
        },
      },
      skillsCatalog: {
        async pluginSkills() { return [] },
      },
      mcpService: {
        async registerRuntime(req) { registeredMcp.push(req) },
        async withdrawRuntime() {},
      },
    }
    await compatPlugins.apply({ use: name => services[name] })
    const call = (action, params = {}) => dispatch({ method: `compat_plugin.${action}`, params })
    const installed = await call('install', { source: bundleDir, enable: true })
    assert.equal(installed.kind, 'value')
    assert.equal(installed.value.plugin.components.mcp, true)
    assert.equal(registeredMcp.length, 1)
    assert.equal(registeredMcp[0].plugin, 'compat:ts-stack')
    assert.deepEqual(Object.keys(registeredMcp[0].document.mcpServers), ['ts-helper'])
    assert.equal(registeredMcp[0].document.mcpServers['ts-helper'].command, 'node')
    assert.ok(registeredMcp[0].document.mcpServers['ts-helper'].args[0].endsWith('/mcp/server.js'))

    const inspected = await call('inspect', { name: 'ts-stack' })
    assert.equal(inspected.kind, 'value')
    assert.equal(inspected.value.components.mcp, true)
    assert.ok(inspected.value.warnings.some(w => w.includes('broken')))
  })
})

test('translateMcpServers oauth_resource validation matches shared fixtures', async () => {
  const fixtures = JSON.parse(
    await fs.readFile(new URL('./fixtures/oauth-resource-urls.json', import.meta.url), 'utf8'),
  )
  await withTempDir(async home => {
    const servers = {}
    fixtures.valid.forEach((url, index) => {
      servers[`valid-${index}`] = { command: 'node', args: ['server.js'], oauth_resource: url }
    })
    fixtures.invalid.forEach((url, index) => {
      servers[`invalid-${index}`] = { command: 'node', args: ['server.js'], oauth_resource: url }
    })

    const translated = await translateMcpServers(servers, home, path.join(home, 'data'))
    assert.ok(translated.document)
    fixtures.valid.forEach((url, index) => {
      const id = `valid-${index}`
      assert.equal(
        translated.document.mcpServers[id]?.command,
        'node',
        `expected valid oauth_resource ${url} to keep ${id}`,
      )
    })
    fixtures.invalid.forEach((url, index) => {
      const id = `invalid-${index}`
      assert.equal(
        translated.document.mcpServers[id],
        undefined,
        `expected invalid oauth_resource ${url} to omit ${id}`,
      )
      assert.ok(
        translated.warnings.some(w => w.includes(id) && w.includes('oauth_resource must be an absolute http(s) URL')),
        `expected oauth_resource warning for ${id} (${url}): ${JSON.stringify(translated.warnings)}`,
      )
    })
  })
})
