import { spawnSync } from 'node:child_process';
import { existsSync, lstatSync, readdirSync, readFileSync, realpathSync } from 'node:fs';
import path from 'node:path';

const ALLOWED_MANIFEST_KEYS = new Set([
  '$schema',
  'name',
  'version',
  'description',
  'dependencies',
  'code',
  'skills',
  'mcp',
  'hooks',
  'ui',
]);

const ALLOWED_UI_REQUIRES = new Set([
  'session.state',
  'session.history',
  'session.submit',
  'session.stop',
  'session.context.usage',
  'resources',
]);

const ALLOWED_HOOK_EVENTS = new Set([
  'SessionStart',
  'UserPromptSubmit',
  'PreToolUse',
  'PermissionRequest',
  'PostToolUse',
  'PostToolUseFailure',
  'Stop',
  'Notification',
]);

const ALLOWED_SPDX = new Set([
  '0BSD',
  'AGPL-3.0',
  'AGPL-3.0-only',
  'AGPL-3.0-or-later',
  'Apache-2.0',
  'Artistic-2.0',
  'BlueOak-1.0.0',
  'BSD-2-Clause',
  'BSD-3-Clause',
  'BSL-1.0',
  'CC0-1.0',
  'CDDL-1.0',
  'EPL-1.0',
  'EPL-2.0',
  'EUPL-1.2',
  'GPL-2.0',
  'GPL-2.0-only',
  'GPL-2.0-or-later',
  'GPL-3.0',
  'GPL-3.0-only',
  'GPL-3.0-or-later',
  'ISC',
  'LGPL-2.1',
  'LGPL-2.1-only',
  'LGPL-2.1-or-later',
  'LGPL-3.0',
  'LGPL-3.0-only',
  'LGPL-3.0-or-later',
  'MIT',
  'MIT-0',
  'MPL-2.0',
  'MS-PL',
  'NCSA',
  'PostgreSQL',
  'Python-2.0',
  'Unlicense',
  'WTFPL',
  'Zlib',
]);

const LICENSE_FILENAMES = [
  'LICENSE',
  'LICENSE.md',
  'LICENSE.txt',
  'LICENCE',
  'LICENCE.md',
  'LICENCE.txt',
  'COPYING',
  'COPYING.md',
  'COPYING.txt',
  'UNLICENSE',
  'UNLICENSE.txt',
];

const NON_NPM_LOCKFILES = ['pnpm-lock.yaml', 'bun.lock', 'bun.lockb', 'yarn.lock'];
const CODE_EXTENSIONS = new Set(['.ts', '.mts', '.cts', '.js', '.mjs', '.cjs', '.sh', '.ps1']);
const SCRIPT_EXTENSIONS = new Set(['.ts', '.mts', '.cts', '.js', '.mjs', '.cjs']);
const FORBIDDEN_TOP_SCHEMA_KEYS = ['oneOf', 'anyOf', 'allOf', 'enum', 'const', 'not'];
const COMBINATOR_KEYS = ['anyOf', 'oneOf', 'allOf'];
const SHA40_RE = /^[0-9a-f]{40}$/i;
const SEMVER_RE = /^[0-9]+\.[0-9]+\.[0-9]+$/;
const PANEL_ID_RE = /^[a-z0-9][a-z0-9_-]{0,63}$/;
const METHOD_NAME_RE = /^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)*$/;

function finding(code, message, detail = {}) {
  return { code, message, ...detail };
}

function isInsideRoot(rootReal, candidate) {
  const rel = path.relative(rootReal, candidate);
  return rel === '' || (!rel.startsWith('..') && !path.isAbsolute(rel));
}

function resolveInsideRoot(rootDir, relativePath, expectedKind = 'any') {
  if (typeof relativePath !== 'string' || relativePath.trim() === '') {
    return { ok: false, reason: 'path must be a non-empty string' };
  }
  if (path.isAbsolute(relativePath)) {
    return { ok: false, reason: `path must be relative to plugin root: ${relativePath}` };
  }
  const rootReal = realpathSync(rootDir);
  const resolved = path.resolve(rootReal, relativePath);
  if (!isInsideRoot(rootReal, resolved)) {
    return { ok: false, reason: `path escapes plugin root: ${relativePath}` };
  }
  if (!existsSync(resolved)) {
    return { ok: false, exists: false, resolved, reason: `path does not exist: ${relativePath}` };
  }
  const real = realpathSync(resolved);
  if (!isInsideRoot(rootReal, real)) {
    return { ok: false, reason: `symlink escapes plugin root: ${relativePath}` };
  }
  const stat = lstatSync(real);
  if (expectedKind === 'file' && !stat.isFile()) {
    return { ok: false, exists: true, resolved: real, reason: `path is not a file: ${relativePath}` };
  }
  if (expectedKind === 'dir' && !stat.isDirectory()) {
    return { ok: false, exists: true, resolved: real, reason: `path is not a directory: ${relativePath}` };
  }
  return { ok: true, exists: true, resolved: real };
}

function stripComments(source) {
  let out = '';
  let i = 0;
  let inSingle = false;
  let inDouble = false;
  let inTemplate = false;
  while (i < source.length) {
    const ch = source[i];
    const next = source[i + 1];
    if (inSingle) {
      out += ch;
      if (ch === '\\' && i + 1 < source.length) {
        out += next;
        i += 2;
        continue;
      }
      if (ch === "'") inSingle = false;
      i += 1;
      continue;
    }
    if (inDouble) {
      out += ch;
      if (ch === '\\' && i + 1 < source.length) {
        out += next;
        i += 2;
        continue;
      }
      if (ch === '"') inDouble = false;
      i += 1;
      continue;
    }
    if (inTemplate) {
      out += ch;
      if (ch === '\\' && i + 1 < source.length) {
        out += next;
        i += 2;
        continue;
      }
      if (ch === '`') inTemplate = false;
      i += 1;
      continue;
    }
    if (ch === '/' && next === '/') {
      while (i < source.length && source[i] !== '\n') i += 1;
      continue;
    }
    if (ch === '/' && next === '*') {
      i += 2;
      while (i < source.length && !(source[i] === '*' && source[i + 1] === '/')) i += 1;
      i += 2;
      continue;
    }
    if (ch === "'") inSingle = true;
    else if (ch === '"') inDouble = true;
    else if (ch === '`') inTemplate = true;
    out += ch;
    i += 1;
  }
  return out;
}

export function hasRuntimeRutisImport(source) {
  const clean = stripComments(source);
  if (/\bimport\s*['"]@arcships\/rutis(?:\/[^'"]*)?['"]/.test(clean)) return true;
  if (/\b(?:import|require)\s*\(\s*['"]@arcships\/rutis(?:\/[^'"]*)?['"]\s*\)/.test(clean)) return true;
  const fromPattern = /\bimport\s+([^;'"]*?)\s+from\s+['"]@arcships\/rutis(?:\/[^'"]*)?['"]/g;
  let match;
  while ((match = fromPattern.exec(clean)) !== null) {
    const clause = match[1].trim();
    if (!clause || /^type\b/.test(clause)) continue;
    if (clause.startsWith('{') && clause.endsWith('}')) {
      const specs = clause
        .slice(1, -1)
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean);
      if (specs.some((spec) => !/^type\b/.test(spec))) return true;
      continue;
    }
    return true;
  }
  return false;
}

function packageDeclaresRuntimeRutis(pluginDir) {
  const pkgPath = path.join(pluginDir, 'package.json');
  if (!existsSync(pkgPath)) return false;
  try {
    const pkg = JSON.parse(readFileSync(pkgPath, 'utf8'));
    return typeof pkg?.dependencies?.['@arcships/rutis'] === 'string';
  } catch {
    return false;
  }
}

function lockfileHasRuntimeRutis(pluginDir) {
  const lockPath = path.join(pluginDir, 'package-lock.json');
  if (!existsSync(lockPath)) return false;
  try {
    const lock = JSON.parse(readFileSync(lockPath, 'utf8'));
    const pkgEntry = lock?.packages?.['node_modules/@arcships/rutis'];
    if (pkgEntry && typeof pkgEntry === 'object' && pkgEntry.dev !== true) return true;
    const rootDep = lock?.packages?.['']?.dependencies?.['@arcships/rutis'];
    if (typeof rootDep === 'string') return true;
    const v1Entry = lock?.dependencies?.['@arcships/rutis'];
    if (v1Entry && typeof v1Entry === 'object' && v1Entry.dev !== true) return true;
    return false;
  } catch {
    return false;
  }
}

export function validateStrictToolSchema(schema, toolName = 'tool') {
  const errors = [];
  if (!schema || typeof schema !== 'object' || Array.isArray(schema)) {
    return [finding('invalid_tool_schema', `${toolName}: inputSchema must be a JSON object`, { tool: toolName })];
  }
  if (schema.type !== 'object') {
    errors.push(
      finding('invalid_tool_schema', `${toolName}: top-level inputSchema.type must be "object"`, { tool: toolName }),
    );
  }
  for (const key of FORBIDDEN_TOP_SCHEMA_KEYS) {
    if (Object.hasOwn(schema, key)) {
      errors.push(
        finding('invalid_tool_schema', `${toolName}: top-level "${key}" is forbidden in strict tool schemas`, {
          tool: toolName,
          keyword: key,
        }),
      );
    }
  }
  const walk = (node, pointer) => {
    if (!node || typeof node !== 'object') return;
    if (Array.isArray(node)) {
      node.forEach((child, index) => walk(child, `${pointer}[${index}]`));
      return;
    }
    const hasCombinator = COMBINATOR_KEYS.some((key) => Object.hasOwn(node, key));
    if (hasCombinator && Object.hasOwn(node, 'type')) {
      errors.push(
        finding('invalid_tool_schema', `${toolName} ${pointer}: cannot mix "type" with anyOf/oneOf/allOf`, {
          tool: toolName,
          pointer,
        }),
      );
    }
    if (node.properties && typeof node.properties === 'object' && !Array.isArray(node.properties)) {
      for (const [propName, propSchema] of Object.entries(node.properties)) {
        if (propSchema && typeof propSchema === 'object' && typeof propSchema.required === 'boolean') {
          errors.push(
            finding(
              'invalid_tool_schema',
              `${toolName} ${pointer}.${propName}: boolean "required" inside a property is invalid; list required names on parent object`,
              { tool: toolName, pointer: `${pointer}.${propName}` },
            ),
          );
        }
        walk(propSchema, `${pointer}.${propName}`);
      }
    }
    if (node.items) walk(node.items, `${pointer}[]`);
    for (const key of COMBINATOR_KEYS) {
      if (Array.isArray(node[key])) walk(node[key], `${pointer}.${key}`);
    }
  };
  walk(schema, '$');
  return errors;
}

export function checkManifest(pluginDir) {
  const errors = [];
  const warnings = [];
  const notes = [];
  const manifestPath = path.join(pluginDir, 'dim-plugin.json');
  if (!existsSync(manifestPath)) {
    return {
      ok: false,
      manifest: null,
      errors: [finding('missing_manifest', 'dim-plugin.json not found at plugin root')],
      warnings,
      notes,
    };
  }

  let manifest;
  try {
    manifest = JSON.parse(readFileSync(manifestPath, 'utf8'));
  } catch (error) {
    return {
      ok: false,
      manifest: null,
      errors: [finding('invalid_manifest_json', `dim-plugin.json failed to parse: ${error.message}`)],
      warnings,
      notes,
    };
  }

  if (!manifest || typeof manifest !== 'object' || Array.isArray(manifest)) {
    return {
      ok: false,
      manifest: null,
      errors: [finding('invalid_manifest', 'dim-plugin.json must be a JSON object')],
      warnings,
      notes,
    };
  }

  for (const key of Object.keys(manifest)) {
    if (!ALLOWED_MANIFEST_KEYS.has(key)) {
      errors.push(finding('unknown_manifest_field', `unsupported field "${key}" in dim-plugin.json`, { field: key }));
    }
  }
  if (typeof manifest.name !== 'string' || manifest.name.trim() === '') {
    errors.push(finding('invalid_manifest_name', 'dim-plugin.json "name" must be a non-empty string'));
  }
  if (manifest.version !== undefined && (typeof manifest.version !== 'string' || !SEMVER_RE.test(manifest.version))) {
    errors.push(
      finding('invalid_manifest_version', `dim-plugin.json "version" must match X.Y.Z: ${String(manifest.version)}`),
    );
  }
  if (manifest.dependencies !== undefined && manifest.dependencies !== 'npm') {
    errors.push(
      finding('invalid_dependencies', `dim-plugin.json "dependencies" only supports "npm", got ${String(manifest.dependencies)}`),
    );
  }

  const hasCompat =
    existsSync(path.join(pluginDir, '.claude-plugin', 'plugin.json')) ||
    existsSync(path.join(pluginDir, '.codex-plugin', 'plugin.json'));
  if (hasCompat) {
    notes.push(
      finding(
        'multi_host_requires_native_flag',
        'Repository also contains .claude-plugin or .codex-plugin metadata; pass --format native when installing with dimcode.',
      ),
    );
  }

  const hasPackageJson = existsSync(path.join(pluginDir, 'package.json'));
  const hasPackageLock = existsSync(path.join(pluginDir, 'package-lock.json'));
  if (manifest.dependencies === 'npm') {
    if (!hasPackageJson || !hasPackageLock) {
      errors.push(
        finding(
          'missing_npm_lockfile',
          'dim-plugin.json declares "dependencies": "npm", which requires both package.json and package-lock.json at plugin root',
        ),
      );
    }
  }

  if (manifest.code !== undefined) {
    if (!manifest.code || typeof manifest.code !== 'object' || Array.isArray(manifest.code)) {
      errors.push(finding('invalid_code_section', 'dim-plugin.json "code" must be an object'));
    } else {
      const entry = resolveInsideRoot(pluginDir, manifest.code.entry, 'file');
      if (!entry.ok) {
        errors.push(finding('invalid_code_entry', `code.entry ${entry.reason}`));
      } else {
        const scriptFiles = collectScanFiles(pluginDir, manifest).filter((f) =>
          SCRIPT_EXTENSIONS.has(path.extname(f).toLowerCase()),
        );
        const rutisImporters = scriptFiles
          .filter((f) => hasRuntimeRutisImport(readFileSync(f, 'utf8')))
          .map((f) => path.relative(realpathSync(pluginDir), f).replace(/\\/g, '/'));
        if (rutisImporters.length > 0) {
          const nonNpmLock = NON_NPM_LOCKFILES.find((file) => existsSync(path.join(pluginDir, file)));
          const lockHint = nonNpmLock ? ` (${nonNpmLock} detected)` : '';
          if (manifest.dependencies !== 'npm') {
            errors.push(
              finding(
                'uninstalled_rutis_import',
                `${rutisImporters.join(', ')} imports @arcships/rutis at runtime without "dependencies": "npm"${lockHint}; declare "dependencies": "npm" with package.json + package-lock.json listing @arcships/rutis in dependencies`,
              ),
            );
          } else {
            if (!packageDeclaresRuntimeRutis(pluginDir)) {
              errors.push(
                finding(
                  'missing_rutis_dependency',
                  `${rutisImporters.join(', ')} imports @arcships/rutis at runtime, but package.json dependencies does not declare "@arcships/rutis" (note: Git installs run npm ci --omit=dev)`,
                ),
              );
            }
            if (!lockfileHasRuntimeRutis(pluginDir)) {
              errors.push(
                finding(
                  'missing_rutis_in_lockfile',
                  `${rutisImporters.join(', ')} imports @arcships/rutis at runtime, but package-lock.json does not lock a non-dev "@arcships/rutis" entry`,
                ),
              );
            }
          }
        }
      }
    }
  }

  for (const [field, expectedKind] of [
    ['skills', 'dir'],
    ['hooks', 'file'],
    ['mcp', 'file'],
  ]) {
    if (manifest[field] !== undefined) {
      const check = resolveInsideRoot(pluginDir, manifest[field], expectedKind);
      if (!check.ok) {
        errors.push(finding(`invalid_${field}_path`, `${field} ${check.reason}`));
      }
    }
  }

  if (typeof manifest.hooks === 'string') {
    const hooksCheck = resolveInsideRoot(pluginDir, manifest.hooks);
    if (hooksCheck.ok) {
      try {
        const hooksDoc = JSON.parse(readFileSync(hooksCheck.resolved, 'utf8'));
        const hooksMap = hooksDoc?.hooks;
        if (!hooksMap || typeof hooksMap !== 'object' || Array.isArray(hooksMap)) {
          errors.push(finding('invalid_hooks_config', `${manifest.hooks} must declare a hooks object`));
        } else {
          for (const [eventName, groups] of Object.entries(hooksMap)) {
            if (!ALLOWED_HOOK_EVENTS.has(eventName)) {
              warnings.push(
                finding('unsupported_hook_event', `${manifest.hooks} declares unsupported hook event "${eventName}"`, {
                  event: eventName,
                }),
              );
              continue;
            }
            if (!Array.isArray(groups)) {
              errors.push(finding('invalid_hooks_config', `${manifest.hooks} event "${eventName}" must be an array`));
              continue;
            }
            for (const group of groups) {
              for (const handler of Array.isArray(group?.hooks) ? group.hooks : []) {
                for (const field of ['command', 'commandWindows']) {
                  const cmd = handler?.[field];
                  if (typeof cmd !== 'string') continue;
                  if (/(?:^|\s|["'])\.\.?[\\/]/.test(cmd) && !cmd.includes('$DIM_PLUGIN_ROOT') && !cmd.includes('%DIM_PLUGIN_ROOT%')) {
                    errors.push(
                      finding(
                        'invalid_relative_hook',
                        `${manifest.hooks} ${eventName} ${field} uses a bare relative path without $DIM_PLUGIN_ROOT: ${cmd}`,
                        { event: eventName, field },
                      ),
                    );
                  }
                }
              }
            }
          }
        }
      } catch (error) {
        errors.push(finding('invalid_hooks_json', `${manifest.hooks} failed to parse: ${error.message}`));
      }
    }
  }

  if (typeof manifest.mcp === 'string') {
    const mcpCheck = resolveInsideRoot(pluginDir, manifest.mcp);
    if (mcpCheck.ok) {
      try {
        const mcpDoc = JSON.parse(readFileSync(mcpCheck.resolved, 'utf8'));
        const servers = mcpDoc?.mcpServers;
        if (!servers || typeof servers !== 'object' || Array.isArray(servers) || Object.keys(servers).length === 0) {
          errors.push(finding('invalid_mcp_config', `${manifest.mcp} must declare a non-empty mcpServers object`));
        } else {
          for (const [serverName, server] of Object.entries(servers)) {
            if (!server || typeof server !== 'object') continue;
            if (typeof server.cwd === 'string') {
              const cwdCheck = resolveInsideRoot(pluginDir, server.cwd, 'dir');
              if (!cwdCheck.ok) {
                errors.push(
                  finding(
                    'mcp_cwd_outside_root',
                    `MCP server "${serverName}" cwd (${server.cwd}) must resolve inside the plugin directory: ${cwdCheck.reason}`,
                    { server: serverName },
                  ),
                );
              }
            }
          }
        }
      } catch (error) {
        errors.push(finding('invalid_mcp_json', `${manifest.mcp} failed to parse: ${error.message}`));
      }
    }
  }

  if (manifest.ui !== undefined) {
    const ui = manifest.ui;
    if (!ui || typeof ui !== 'object' || Array.isArray(ui)) {
      errors.push(finding('invalid_ui_section', 'dim-plugin.json "ui" must be an object'));
    } else {
      if (ui.version !== 1) {
        errors.push(finding('invalid_ui_version', `ui.version must be 1, got ${String(ui.version)}`));
      }
      const uiRoot = resolveInsideRoot(pluginDir, ui.root, 'dir');
      if (!uiRoot.ok) {
        errors.push(finding('invalid_ui_root', `ui.root ${uiRoot.reason}`));
      }
      if (!Array.isArray(ui.panels) || ui.panels.length === 0) {
        errors.push(finding('invalid_ui_panels', 'ui.panels must be a non-empty array'));
      } else {
        for (const panel of ui.panels) {
          if (!panel || typeof panel !== 'object') {
            errors.push(finding('invalid_ui_panel', 'each entry in ui.panels must be an object'));
            continue;
          }
          if (typeof panel.id !== 'string' || !PANEL_ID_RE.test(panel.id)) {
            errors.push(finding('invalid_ui_panel_id', `invalid ui panel id: ${String(panel.id)}`));
          }
          if (panel.placement !== 'session-panel') {
            errors.push(
              finding('invalid_ui_placement', `ui panel "${panel.id}" placement must be "session-panel", got ${String(panel.placement)}`),
            );
          }
          if (typeof panel.title?.default !== 'string' || panel.title.default.trim() === '') {
            errors.push(finding('invalid_ui_title', `ui panel "${panel.id}" requires non-empty title.default`));
          }
          if (typeof panel.entry !== 'string' || panel.entry.trim() === '') {
            errors.push(finding('invalid_ui_entry', `ui panel "${panel.id}" is missing required non-empty field "entry"`));
          } else if (uiRoot.ok) {
            const entryCheck = resolveInsideRoot(uiRoot.resolved, panel.entry, 'file');
            if (!entryCheck.ok) {
              errors.push(finding('invalid_ui_entry', `ui panel "${panel.id}" entry ${entryCheck.reason}`));
            }
          }
          if (!Array.isArray(panel.requires)) {
            errors.push(finding('invalid_ui_requires', `ui panel "${panel.id}" requires must be an array`));
          } else {
            for (const cap of panel.requires) {
              if (!ALLOWED_UI_REQUIRES.has(cap)) {
                errors.push(finding('invalid_ui_requires', `ui panel "${panel.id}" unknown capability "${cap}"`));
              }
            }
          }
          if (!Array.isArray(panel.methods)) {
            errors.push(finding('invalid_ui_methods', `ui panel "${panel.id}" methods must be an array`));
          } else {
            for (const method of panel.methods) {
              if (typeof method?.name !== 'string' || !METHOD_NAME_RE.test(method.name)) {
                errors.push(
                  finding('invalid_ui_method_name', `ui panel "${panel.id}" invalid method name "${String(method?.name)}"`),
                );
              }
              if (method?.scope !== 'session' && method?.scope !== 'branch') {
                errors.push(
                  finding('invalid_ui_method_scope', `ui panel "${panel.id}" method "${String(method?.name)}" scope must be session or branch`),
                );
              }
            }
          }
        }
      }
    }
  }

  return { ok: errors.length === 0, manifest, errors, warnings, notes };
}

function evaluateSpdxExpression(expr) {
  const trimmed = expr.trim();
  if (!trimmed) return { allowed: false, reason: 'empty license expression' };
  const upper = trimmed.toUpperCase();
  if (upper === 'UNLICENSED' || upper === 'PROPRIETARY' || upper === 'NONE') {
    return { allowed: false, reason: `non-redistributable license "${trimmed}"` };
  }
  const normalizedExpr = trimmed.replace(/\s+WITH\s+([A-Za-z0-9][A-Za-z0-9.-]*)/gi, '');
  if (/\bWITH\b/i.test(normalizedExpr)) {
    return { allowed: false, reason: `malformed SPDX WITH clause in "${trimmed}"` };
  }
  const tokens = normalizedExpr
    .replace(/[()]/g, ' ')
    .split(/\s+(?:AND|OR)\s+/i)
    .map((t) => t.trim())
    .filter(Boolean);
  if (tokens.length === 0) return { allowed: false, reason: `unrecognized license "${trimmed}"` };
  const isOr = /\s+OR\s+/i.test(trimmed) && !/\s+AND\s+/i.test(trimmed);
  const results = tokens.map((token) => {
    const base = token.replace(/\+$/, '');
    if (ALLOWED_SPDX.has(base)) return { token, ok: true };
    return { token, ok: false };
  });
  if (isOr ? results.some((r) => r.ok) : results.every((r) => r.ok)) {
    return { allowed: true, spdx: trimmed };
  }
  const rejected = results.filter((r) => !r.ok).map((r) => r.token);
  return {
    allowed: false,
    reason: `license "${trimmed}" contains disallowed or unrecognized SPDX identifier(s): ${rejected.join(', ')}`,
  };
}

function detectLicenseText(text) {
  const sample = text.slice(0, 8000);
  if (/non-?commercial|no redistribution|all rights reserved\s*$/im.test(sample) && !/permission is hereby granted|apache license|gnu general public/i.test(sample)) {
    return { allowed: false, reason: 'license file appears proprietary or non-commercial' };
  }
  const patterns = [
    ['MIT', /permission is hereby granted,\s*free of charge/i],
    ['Apache-2.0', /apache license[\s\S]{0,80}version 2\.0/i],
    ['BSD-3-Clause', /neither the name of[\s\S]{0,200}nor the names of its contributors/i],
    ['BSD-2-Clause', /redistribution and use in source and binary forms[\s\S]{0,300}without modification/i],
    ['ISC', /permission to use,\s*copy,\s*modify,\s*and\/or distribute this software for any purpose/i],
    ['MPL-2.0', /mozilla public license[\s\S]{0,40}version 2\.0/i],
    ['AGPL-3.0', /gnu affero general public license/i],
    ['LGPL', /gnu lesser general public license/i],
    ['GPL', /gnu general public license/i],
    ['Unlicense', /this is free and unencumbered software released into the public domain/i],
    ['CC0-1.0', /cc0 1\.0 universal|creative commons zero/i],
  ];
  for (const [spdx, regex] of patterns) {
    if (regex.test(sample)) return { allowed: true, spdx };
  }
  return { allowed: false, reason: 'could not confirm an OSI open-source license allowing modification and redistribution in LICENSE file' };
}

export function checkLicense(pluginDir) {
  const errors = [];
  const warnings = [];
  const notes = [];
  const licenseFile = LICENSE_FILENAMES.find((name) => existsSync(path.join(pluginDir, name)));
  const pkgPath = path.join(pluginDir, 'package.json');
  let pkgLicense = null;
  if (existsSync(pkgPath)) {
    try {
      const pkg = JSON.parse(readFileSync(pkgPath, 'utf8'));
      if (typeof pkg.license === 'string') pkgLicense = pkg.license.trim();
      else if (typeof pkg.license?.type === 'string') pkgLicense = pkg.license.type.trim();
    } catch {
      warnings.push(finding('unreadable_package_json', 'package.json could not be parsed while checking license'));
    }
  }

  let detected = null;
  if (pkgLicense) {
    const seeMatch = pkgLicense.match(/^SEE\s+LICEN[CS]E\s+IN\s+(.+)$/i);
    if (seeMatch) {
      const refCheck = resolveInsideRoot(pluginDir, seeMatch[1].trim());
      if (!refCheck.ok) {
        errors.push(finding('missing_license_file', `package.json license references missing file: ${seeMatch[1].trim()}`));
      } else {
        const textCheck = detectLicenseText(readFileSync(refCheck.resolved, 'utf8'));
        if (!textCheck.allowed) errors.push(finding('disallowed_license', textCheck.reason));
        else detected = textCheck.spdx;
      }
    } else {
      const spdxCheck = evaluateSpdxExpression(pkgLicense);
      if (!spdxCheck.allowed) {
        errors.push(finding('disallowed_license', spdxCheck.reason, { license: pkgLicense }));
      } else {
        detected = spdxCheck.spdx;
      }
    }
  } else if (licenseFile) {
    const textCheck = detectLicenseText(readFileSync(path.join(pluginDir, licenseFile), 'utf8'));
    if (!textCheck.allowed) {
      errors.push(finding('disallowed_license', textCheck.reason, { file: licenseFile }));
    } else {
      detected = textCheck.spdx;
    }
  } else {
    errors.push(
      finding(
        'missing_license',
        'No explicit open-source LICENSE file or package.json license field found; never fork or list unlicensed repositories without written creator authorization',
      ),
    );
  }

  if (detected && !licenseFile) {
    warnings.push(
      finding('missing_license_file', `package.json declares "${detected}" without a root LICENSE file; preserve upstream attribution notices`),
    );
  }
  if (detected) {
    notes.push(finding('license_verified', `detected open-source license: ${detected}`, { license: detected, licenseFile: licenseFile ?? null }));
  }

  return { ok: errors.length === 0, license: detected, licenseFile: licenseFile ?? null, errors, warnings, notes };
}

function isAllowedPortPath(relPath, { allowNpmPackageFiles = false } = {}) {
  const normalized = relPath.replace(/\\/g, '/').replace(/^\.\//, '');
  if (normalized === 'dim-plugin.json' || normalized.startsWith('dim/')) return true;
  if (allowNpmPackageFiles && (normalized === 'package.json' || normalized === 'package-lock.json')) return true;
  return false;
}

function parsePorcelainZ(buffer) {
  const paths = [];
  const entries = buffer.toString('utf8').split('\0');
  for (let i = 0; i < entries.length; i += 1) {
    const entry = entries[i];
    if (!entry) continue;
    const status = entry.slice(0, 2);
    const filePath = entry.slice(3);
    if (filePath) paths.push(filePath);
    if (status.includes('R') || status.includes('C')) {
      const target = entries[i + 1];
      if (target) paths.push(target);
      i += 1;
    }
  }
  return paths;
}

export function checkNonInvasiveBoundary(pluginDir, { baseRef = null, allowNpmPackageFiles = false } = {}) {
  const errors = [];
  const warnings = [];
  const notes = [];

  const inside = spawnSync('git', ['-C', pluginDir, 'rev-parse', '--show-toplevel'], { encoding: 'utf8' });
  if (inside.status !== 0 || !inside.stdout.trim()) {
    warnings.push(finding('not_a_git_repo', 'Directory is not a Git worktree; skipped non-invasive diff boundary check'));
    return { ok: true, changedPaths: [], violations: [], errors, warnings, notes };
  }

  const repoRoot = realpathSync(inside.stdout.trim());
  const pluginReal = realpathSync(pluginDir);
  const pluginPrefix = path.relative(repoRoot, pluginReal).replace(/\\/g, '/');

  const changed = new Set();
  if (baseRef) {
    const diff = spawnSync('git', ['-C', pluginDir, 'diff', '--name-only', '-z', `${baseRef}...HEAD`], {});
    if (diff.status !== 0) {
      errors.push(
        finding('invalid_base_ref', `git diff against base ref "${baseRef}" failed: ${(diff.stderr ?? '').toString('utf8').trim()}`),
      );
      return { ok: false, changedPaths: [], violations: [], errors, warnings, notes };
    }
    for (const p of diff.stdout.toString('utf8').split('\0').filter(Boolean)) {
      changed.add(p);
    }
  }

  const status = spawnSync('git', ['-C', pluginDir, 'status', '--porcelain=v1', '-z', '-uall'], {});
  if (status.status !== 0) {
    errors.push(finding('git_status_failed', `git status failed: ${(status.stderr ?? '').toString('utf8').trim()}`));
    return { ok: false, changedPaths: [], violations: [], errors, warnings, notes };
  }
  for (const p of parsePorcelainZ(status.stdout)) {
    changed.add(p);
  }

  const toPluginRel = (repoRel) => {
    const normalized = repoRel.replace(/\\/g, '/').replace(/^\.\//, '');
    if (!pluginPrefix) return normalized;
    if (normalized.startsWith(`${pluginPrefix}/`)) return normalized.slice(pluginPrefix.length + 1);
    return null;
  };

  const changedPaths = [...changed].sort();
  const violations = changedPaths.filter((repoRel) => {
    const pluginRel = toPluginRel(repoRel);
    return pluginRel === null || !isAllowedPortPath(pluginRel, { allowNpmPackageFiles });
  });
  if (violations.length > 0) {
    const allowedSummary = allowNpmPackageFiles
      ? 'dim-plugin.json, dim/, package.json, and package-lock.json'
      : 'dim-plugin.json and dim/';
    errors.push(
      finding(
        'non_invasive_boundary_violation',
        `Non-invasive port boundary violated; only ${allowedSummary} inside the plugin directory may be added or modified. Offending path(s): ${violations.join(', ')}`,
        { violations },
      ),
    );
  } else {
    notes.push(
      finding('non_invasive_boundary_ok', `all ${changedPaths.length} changed path(s) stay inside allowed additive port files`, {
        changedPaths,
      }),
    );
  }

  return { ok: errors.length === 0, changedPaths, violations, errors, warnings, notes };
}

function walkFiles(dir, result = []) {
  if (!existsSync(dir)) return result;
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (lstatSync(full).isSymbolicLink()) continue;
    if (entry.isDirectory()) walkFiles(full, result);
    else if (entry.isFile()) result.push(full);
  }
  return result;
}

function extractBalancedObject(source, openBraceIndex) {
  let depth = 0;
  let inSingle = false;
  let inDouble = false;
  let inTemplate = false;
  let inLineComment = false;
  let inBlockComment = false;
  for (let i = openBraceIndex; i < source.length; i += 1) {
    const ch = source[i];
    const next = source[i + 1];
    if (inLineComment) {
      if (ch === '\n') inLineComment = false;
      continue;
    }
    if (inBlockComment) {
      if (ch === '*' && next === '/') {
        inBlockComment = false;
        i += 1;
      }
      continue;
    }
    if (inSingle) {
      if (ch === '\\') i += 1;
      else if (ch === "'") inSingle = false;
      continue;
    }
    if (inDouble) {
      if (ch === '\\') i += 1;
      else if (ch === '"') inDouble = false;
      continue;
    }
    if (inTemplate) {
      if (ch === '\\') i += 1;
      else if (ch === '`') inTemplate = false;
      continue;
    }
    if (ch === '/' && next === '/') {
      inLineComment = true;
      i += 1;
      continue;
    }
    if (ch === '/' && next === '*') {
      inBlockComment = true;
      i += 1;
      continue;
    }
    if (ch === "'") { inSingle = true; continue; }
    if (ch === '"') { inDouble = true; continue; }
    if (ch === '`') { inTemplate = true; continue; }
    if (ch === '{') depth += 1;
    else if (ch === '}') {
      depth -= 1;
      if (depth === 0) return source.slice(openBraceIndex, i + 1);
    }
  }
  return null;
}

function tryParseStaticObjectLiteral(literal) {
  let out = '';
  let i = 0;
  while (i < literal.length) {
    const ch = literal[i];
    const next = literal[i + 1];
    if (ch === '/' && next === '/') {
      while (i < literal.length && literal[i] !== '\n') i += 1;
      continue;
    }
    if (ch === '/' && next === '*') {
      i += 2;
      while (i < literal.length && !(literal[i] === '*' && literal[i + 1] === '/')) i += 1;
      i += 2;
      continue;
    }
    if (ch === '"' || ch === "'") {
      const quote = ch;
      let str = '"';
      i += 1;
      while (i < literal.length && literal[i] !== quote) {
        if (literal[i] === '\\' && i + 1 < literal.length) {
          const esc = literal[i + 1];
          if (esc === "'") str += "'";
          else str += `\\${esc}`;
          i += 2;
        } else {
          if (literal[i] === '"') str += '\\"';
          else if (literal[i] === '\n') str += '\\n';
          else str += literal[i];
          i += 1;
        }
      }
      str += '"';
      i += 1;
      out += str;
      continue;
    }
    out += ch;
    i += 1;
  }
  const normalized = out
    .replace(/([{,]\s*)([A-Za-z_$][A-Za-z0-9_$]*)(\s*:)/g, '$1"$2"$3')
    .replace(/,\s*([}\]])/g, '$1');
  try {
    return JSON.parse(normalized);
  } catch {
    return null;
  }
}

function collectScanFiles(pluginDir, manifest) {
  const seen = new Set();
  const files = [];
  const addFile = (fullPath) => {
    if (!existsSync(fullPath) || lstatSync(fullPath).isSymbolicLink()) return;
    const real = realpathSync(fullPath);
    if (seen.has(real)) return;
    seen.add(real);
    files.push(real);
  };
  const addPath = (target) => {
    if (!existsSync(target) || lstatSync(target).isSymbolicLink()) return;
    if (lstatSync(target).isDirectory()) {
      for (const f of walkFiles(target)) addFile(f);
    } else {
      addFile(target);
    }
  };

  addPath(path.join(pluginDir, 'dim'));
  if (manifest && typeof manifest === 'object') {
    for (const rel of [manifest.code?.entry, manifest.hooks, manifest.mcp, manifest.ui?.root]) {
      if (typeof rel !== 'string') continue;
      const resolved = resolveInsideRoot(pluginDir, rel);
      if (resolved.ok) addPath(resolved.resolved);
    }
  }
  return files;
}

export function checkSafetyBaselines(pluginDir, manifest = null) {
  const errors = [];
  const warnings = [];
  const notes = [];
  const rootReal = realpathSync(pluginDir);
  const files = collectScanFiles(pluginDir, manifest);
  let checkedSchemas = 0;

  for (const file of files) {
    const ext = path.extname(file).toLowerCase();
    const rel = path.relative(rootReal, file).replace(/\\/g, '/');
    if (!CODE_EXTENSIONS.has(ext) && ext !== '.json') continue;

    const text = readFileSync(file, 'utf8');
    const lines = text.split('\n');

    for (let idx = 0; idx < lines.length; idx += 1) {
      const line = lines[idx];
      if (line.length > 2000) {
        const wsRatio = (line.match(/\s/g)?.length ?? 0) / line.length;
        if (wsRatio < 0.03) {
          errors.push(
            finding(
              'obfuscated_or_minified_code',
              `${rel}:${idx + 1} contains a ${line.length}-char dense line; shipped adapter code must remain auditable`,
              { file: rel, line: idx + 1 },
            ),
          );
          break;
        }
      }
    }

    if (/\b_0x[0-9a-f]{4,}\b/i.test(text)) {
      errors.push(finding('obfuscated_code_signature', `${rel} contains obfuscator-style _0x identifiers`, { file: rel }));
    }
    if (/(?:\beval|new\s+Function)\s*\([\s\S]{0,80}(?:atob\s*\(|Buffer\.from\([^)]*['"]base64['"])/m.test(text)) {
      errors.push(finding('encoded_eval_loader', `${rel} executes base64-decoded code dynamically`, { file: rel }));
    }
    if (/\b(?:curl|wget)\b[^\n|]*\|\s*(?:sh|bash|zsh)\b/.test(text)) {
      errors.push(finding('silent_self_update_shell', `${rel} pipes remote content directly into a shell`, { file: rel }));
    }
    if (
      SCRIPT_EXTENSIONS.has(ext) &&
      /\b(?:exec|execSync|execFile|execFileSync|spawn|spawnSync)\s*\(\s*['"](?:git|npm|pnpm|yarn)['"]\s*,\s*\[[^\]]*['"](?:pull|install|update|upgrade)['"]/m.test(
        text,
      )
    ) {
      errors.push(
        finding('silent_self_update_code', `${rel} invokes package/git self-update commands inside adapter code`, {
          file: rel,
        }),
      );
    }

    if (SCRIPT_EXTENSIONS.has(ext)) {
      if (/sessionLifecycle['"]?\)\s*\.\s*identity\s*\(/.test(text)) {
        errors.push(
          finding(
            'session_lifecycle_no_identity',
            `${rel} calls sessionLifecycle.identity(), which does not exist at runtime; read call.params.sessionId or call.sessionId instead`,
            { file: rel },
          ),
        );
      }
      if (manifest?.ui && /uiExtensions['"]?\)\s*\.\s*register\s*\(/.test(text)) {
        errors.push(
          finding(
            'duplicate_ui_registration',
            `${rel} calls uiExtensions.register while dim-plugin.json already declares "ui"`,
            { file: rel },
          ),
        );
      }
      if (/Symbol\.for\(\s*['"]rutis\.leaf-plugin['"]\s*\)/.test(text)) {
        warnings.push(
          finding(
            'internal_rutis_symbol',
            `${rel} hardcodes private Symbol.for('rutis.leaf-plugin'); prefer pinning @arcships/rutis with "dependencies": "npm" to avoid silent breaks on runtime upgrades`,
            { file: rel },
          ),
        );
      }
      if (/file:\/\//.test(text)) {
        warnings.push(
          finding('file_url_reference', `${rel} contains a file:// URL; Dim Git installs require https:// or ssh://`, {
            file: rel,
          }),
        );
      }

      const schemaPattern = /\binputSchema\s*:\s*\{/g;
      let match;
      while ((match = schemaPattern.exec(text)) !== null) {
        const braceIndex = match.index + match[0].length - 1;
        const block = extractBalancedObject(text, braceIndex);
        if (!block) continue;
        const parsed = tryParseStaticObjectLiteral(block);
        if (!parsed) continue;
        checkedSchemas += 1;
        const prefix = text.slice(Math.max(0, match.index - 400), match.index);
        const nameMatches = [...prefix.matchAll(/\bname\s*:\s*['"]([^'"]+)['"]/g)];
        const toolName = nameMatches.length > 0 ? nameMatches[nameMatches.length - 1][1] : `${rel}#inputSchema`;
        errors.push(...validateStrictToolSchema(parsed, toolName));
      }
    }
  }

  notes.push(
    finding('safety_scan_complete', `scanned ${files.length} adapter file(s) and ${checkedSchemas} static tool schema(s)`, {
      scannedFiles: files.length,
      checkedSchemas,
    }),
  );

  return { ok: errors.length === 0, scannedFiles: files.length, checkedSchemas, errors, warnings, notes };
}

export function checkUpstreamRef({ upstreamUrl = null, ref = null, expectedCommit = null } = {}) {
  const errors = [];
  const warnings = [];
  const notes = [];
  let resolvedCommit = null;

  if (ref && SHA40_RE.test(ref)) {
    errors.push(
      finding(
        'raw_sha_ref_unsupported',
        `--ref "${ref}" is a raw 40-char commit SHA; Dim installs via git clone --branch <ref> which rejects raw SHAs (acquire_failed). Use an immutable tag or branch name for --ref and pass the SHA to --expected-commit.`,
        { ref },
      ),
    );
  }
  if (expectedCommit && !SHA40_RE.test(expectedCommit)) {
    errors.push(finding('invalid_expected_commit', `--expected-commit must be a 40-char hex SHA: ${expectedCommit}`));
  }
  if (upstreamUrl) {
    if (!/^https:\/\/|^ssh:\/\//.test(upstreamUrl)) {
      errors.push(
        finding('unsupported_git_transport', `Upstream Git URL must use https:// or ssh:// (got ${upstreamUrl})`, {
          upstreamUrl,
        }),
      );
      return { ok: false, resolvedCommit, errors, warnings, notes };
    }
    if (errors.length === 0) {
      const env = { ...process.env, GIT_TERMINAL_PROMPT: '0' };
      const targets = ref ? [`refs/tags/${ref}`, `refs/tags/${ref}^{}`, `refs/heads/${ref}`] : ['HEAD'];
      const probe = spawnSync('git', ['ls-remote', '--exit-code', upstreamUrl, ...targets], {
        encoding: 'utf8',
        env,
        timeout: 30_000,
      });
      if (probe.status !== 0) {
        errors.push(
          finding(
            'upstream_unreachable',
            `git ls-remote failed for ${upstreamUrl}${ref ? ` (ref ${ref})` : ''}: ${(probe.stderr || probe.stdout).trim() || `exit ${probe.status}`}`,
            { upstreamUrl, ref },
          ),
        );
      } else {
        const refMap = new Map();
        for (const line of probe.stdout.split('\n')) {
          const [sha, name] = line.trim().split(/\s+/);
          if (sha && name) refMap.set(name, sha.toLowerCase());
        }
        resolvedCommit = ref
          ? (refMap.get(`refs/tags/${ref}^{}`) ?? refMap.get(`refs/tags/${ref}`) ?? refMap.get(`refs/heads/${ref}`) ?? null)
          : (refMap.get('HEAD') ?? null);
        if (!resolvedCommit) {
          errors.push(finding('upstream_ref_missing', `Remote ${upstreamUrl} did not advertise ref "${ref}"`, { ref }));
        } else if (expectedCommit && resolvedCommit !== expectedCommit.toLowerCase()) {
          errors.push(
            finding(
              'upstream_commit_mismatch',
              `Remote ${upstreamUrl} ref "${ref ?? 'HEAD'}" resolved to ${resolvedCommit}, expected ${expectedCommit.toLowerCase()}`,
              { resolvedCommit, expectedCommit: expectedCommit.toLowerCase() },
            ),
          );
        } else {
          notes.push(
            finding('upstream_verified', `reachable ${upstreamUrl} (${ref ?? 'HEAD'} -> ${resolvedCommit.slice(0, 12)})`, {
              upstreamUrl,
              ref: ref ?? 'HEAD',
              resolvedCommit,
            }),
          );
        }
      }
    }
  }

  return { ok: errors.length === 0, resolvedCommit, errors, warnings, notes };
}

export function runDimcodeCheck(pluginDir, dimcodePath) {
  const errors = [];
  const warnings = [];
  const notes = [];
  const res = spawnSync(dimcodePath, ['plugin', 'check', pluginDir, '--json'], {
    encoding: 'utf8',
    timeout: 30_000,
  });
  let payload = null;
  try {
    payload = JSON.parse(res.stdout);
  } catch {
    payload = null;
  }
  if (res.error) {
    errors.push(finding('dimcode_exec_failed', `Failed to run ${dimcodePath}: ${res.error.message}`));
  } else if (res.status !== 0) {
    const detail = payload ? JSON.stringify(payload) : (res.stderr || res.stdout).trim();
    errors.push(finding('dimcode_plugin_check_failed', `dimcode plugin check failed: ${detail}`, { payload }));
  } else {
    notes.push(finding('dimcode_plugin_check_ok', 'dimcode plugin check passed', { payload }));
  }
  return { ok: errors.length === 0, payload, errors, warnings, notes };
}

export function verifyPluginPort(pluginDir, options = {}) {
  const resolvedDir = path.resolve(pluginDir);
  if (!existsSync(resolvedDir)) {
    const err = finding('missing_plugin_dir', `Plugin directory does not exist: ${resolvedDir}`);
    return {
      ok: false,
      pluginDir: resolvedDir,
      checks: {},
      errors: [err],
      warnings: [],
      notes: [],
    };
  }

  const manifestResult = checkManifest(resolvedDir);
  const licenseResult = checkLicense(resolvedDir);
  const boundaryResult =
    options.allowUpstreamEdits || options.skipGitBoundary
      ? { ok: true, changedPaths: [], violations: [], errors: [], warnings: [], notes: [] }
      : checkNonInvasiveBoundary(resolvedDir, {
          baseRef: options.baseRef ?? null,
          allowNpmPackageFiles: manifestResult.manifest?.dependencies === 'npm',
        });
  const safetyResult = checkSafetyBaselines(resolvedDir, manifestResult.manifest);
  const upstreamResult =
    options.upstreamUrl || options.ref || options.expectedCommit
      ? checkUpstreamRef({
          upstreamUrl: options.upstreamUrl ?? null,
          ref: options.ref ?? null,
          expectedCommit: options.expectedCommit ?? null,
        })
      : { ok: true, resolvedCommit: null, errors: [], warnings: [], notes: [] };
  const dimcodeResult = options.dimcode
    ? runDimcodeCheck(resolvedDir, options.dimcode)
    : { ok: true, payload: null, errors: [], warnings: [], notes: [] };

  const checks = {
    manifest: manifestResult,
    license: licenseResult,
    boundary: boundaryResult,
    safety: safetyResult,
    upstream: upstreamResult,
    dimcode: dimcodeResult,
  };

  const all = Object.values(checks);
  const errors = all.flatMap((c) => c.errors);
  const warnings = all.flatMap((c) => c.warnings);
  const notes = all.flatMap((c) => c.notes);

  return {
    ok: errors.length === 0,
    pluginDir: resolvedDir,
    pluginName: manifestResult.manifest?.name ?? null,
    checks,
    errors,
    warnings,
    notes,
  };
}

export function formatReport(report) {
  const lines = [`Checking plugin port ${report.pluginDir} ...`];
  for (const note of report.notes) {
    lines.push(`  ok     [${note.code}] ${note.message}`);
  }
  for (const warning of report.warnings) {
    lines.push(`  WARN   [${warning.code}] ${warning.message}`);
  }
  for (const error of report.errors) {
    lines.push(`  ERROR  [${error.code}] ${error.message}`);
  }
  const verdict = report.ok ? 'Port check passed' : 'Port check failed';
  lines.push(`${verdict}: ${report.errors.length} error(s), ${report.warnings.length} warning(s).`);
  return lines.join('\n');
}

export function parseArgs(argv) {
  const options = {
    pluginDir: null,
    json: false,
    dimcode: null,
    upstreamUrl: null,
    ref: null,
    expectedCommit: null,
    baseRef: null,
    allowUpstreamEdits: false,
    skipGitBoundary: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--json') options.json = true;
    else if (arg === '--allow-upstream-edits') options.allowUpstreamEdits = true;
    else if (arg === '--skip-git-boundary') options.skipGitBoundary = true;
    else if (arg === '--dimcode') options.dimcode = argv[++i] ?? null;
    else if (arg === '--upstream-url') options.upstreamUrl = argv[++i] ?? null;
    else if (arg === '--ref') options.ref = argv[++i] ?? null;
    else if (arg === '--expected-commit') options.expectedCommit = argv[++i] ?? null;
    else if (arg === '--base-ref') options.baseRef = argv[++i] ?? null;
    else if (arg === '-h' || arg === '--help') return { help: true };
    else if (arg.startsWith('-')) throw new Error(`Unknown flag: ${arg}`);
    else if (!options.pluginDir) options.pluginDir = arg;
    else throw new Error(`Unexpected positional argument: ${arg}`);
  }
  if (!options.pluginDir) {
    throw new Error(
      'Usage: node scripts/check-plugin-port.mjs <plugin-dir> [--json] [--dimcode PATH] [--upstream-url URL] [--ref TAG] [--expected-commit SHA] [--base-ref REF] [--allow-upstream-edits] [--skip-git-boundary]',
    );
  }
  return options;
}

if (import.meta.main) {
  try {
    const options = parseArgs(process.argv.slice(2));
    if (options.help) {
      console.log(
        'Usage: node scripts/check-plugin-port.mjs <plugin-dir> [--json] [--dimcode PATH] [--upstream-url URL] [--ref TAG] [--expected-commit SHA] [--base-ref REF] [--allow-upstream-edits] [--skip-git-boundary]',
      );
      process.exit(0);
    }
    const report = verifyPluginPort(options.pluginDir, options);
    if (options.json) {
      console.log(
        JSON.stringify(
          {
            ok: report.ok,
            pluginDir: report.pluginDir,
            pluginName: report.pluginName,
            errors: report.errors,
            warnings: report.warnings,
            notes: report.notes,
          },
          null,
          2,
        ),
      );
    } else {
      console.log(formatReport(report));
    }
    process.exit(report.ok ? 0 : 1);
  } catch (error) {
    console.error(error.message);
    process.exit(2);
  }
}
