import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';

const repo = path.resolve(import.meta.dirname, '..');
export const MIN_BETA_CORE = '0.6.0';
const prereleasePattern = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)-(alpha|beta)\.(0|[1-9]\d*)$/;
const stablePattern = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;
const versionPattern = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-(alpha|beta)\.(0|[1-9]\d*))?$/;
const embeddedVersionPattern = /(?:^|[^0-9A-Za-z.-])v?((?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)(?:-(?:alpha|beta)\.(?:0|[1-9]\d*))?)(?=$|[^0-9A-Za-z.-])/g;

export function readProductVersion(root = repo) {
  return readFileSync(path.join(root, 'Cargo.toml'), 'utf8')
    .match(/\[workspace\.package\]\s+version = "([^"]+)"/)[1];
}

export const currentVersion = readProductVersion(repo);

export function releaseChannel(version) {
  if (stablePattern.test(version)) return 'stable';
  const match = prereleasePattern.exec(version);
  assert(match, `Expected X.Y.Z, X.Y.Z-alpha.N or X.Y.Z-beta.N, got ${version}`);
  return match[4];
}

const isChannelVersion = (version, channel) => versionPattern.test(version) && releaseChannel(version) === channel;
const coreOf = (version) => version.split('-')[0];
const parseCore = (core) => core.split('.').map(Number);

function compareCore(left, right) {
  const [a, b] = [parseCore(left), parseCore(right)];
  for (const index of [0, 1, 2]) {
    if (a[index] !== b[index]) return a[index] - b[index];
  }
  return 0;
}

export function comparePrerelease(left, right) {
  const a = prereleasePattern.exec(left);
  const b = prereleasePattern.exec(right);
  assert(a && b, `Expected prerelease versions, got ${left}, ${right}`);
  for (const index of [1, 2, 3]) {
    const delta = Number(a[index]) - Number(b[index]);
    if (delta !== 0) return delta;
  }
  if (a[4] !== b[4]) return a[4] < b[4] ? -1 : 1;
  return Number(a[5]) - Number(b[5]);
}

const incrementPrerelease = (version) => version.replace(/\d+$/, (number) => String(Number(number) + 1));

const extractVersions = (text) => {
  const found = [];
  for (const match of text.matchAll(embeddedVersionPattern)) {
    if (prereleasePattern.test(match[1])) found.push(match[1]);
    else if (stablePattern.test(match[1]) && match[0].slice(0, match[0].length - match[1].length).endsWith('v')) found.push(match[1]);
  }
  return found;
};

const transientNetworkFailure = (output) => /EOF|TLS handshake timeout|connection reset|timed? out|ECONNRESET|ECONNABORTED|ETIMEDOUT|EAI_AGAIN|E429|E5\d\d|HTTP 429|HTTP 5\d\d/i.test(output);

const runWithRetry = (command, commandArgs, options, isTransient = transientNetworkFailure) => {
  let result;
  for (let attempt = 1; attempt <= 3; attempt += 1) {
    result = spawnSync(command, commandArgs, options);
    if (!result.error && result.status === 0) return result;
    const detail = `${result.error?.message ?? ''}\n${result.stdout ?? ''}\n${result.stderr ?? ''}`;
    if (attempt === 3 || !isTransient(detail)) return result;
  }
  return result;
};

const versions = (name) => {
  const listed = runWithRetry('npm', ['view', name, 'versions', '--json', '--registry', 'https://registry.npmjs.org'], { encoding: 'utf8' });
  assert.ifError(listed.error);
  const parsed = JSON.parse(listed.stdout || '[]');
  if (listed.status === 0) return [parsed].flat();
  assert.equal(parsed.error?.code, 'E404', `Cannot read ${name} versions from npm`);
  return [];
};

export function collectReservedVersions(root = repo, { includeOpenPrs = true, githubRepo = process.env.GITHUB_REPOSITORY || 'arcships/dim' } = {}) {
  const reserved = new Set();
  const localTags = execFileSync('git', ['tag', '--list', 'v*.*.*'], { cwd: root, encoding: 'utf8' });
  for (const line of localTags.split('\n')) {
    const version = line.trim().replace(/^v/, '');
    if (versionPattern.test(version)) reserved.add(version);
  }
  const hasOrigin = spawnSync('git', ['remote', 'get-url', 'origin'], { cwd: root, stdio: 'ignore' }).status === 0;
  if (hasOrigin) {
    const remote = runWithRetry('git', ['ls-remote', '--tags', '--refs', 'origin', 'refs/tags/v*.*.*'], {
      cwd: root,
      encoding: 'utf8',
    });
    assert.ifError(remote.error);
    assert.equal(remote.status, 0, `Cannot read remote tags from origin: ${remote.stderr}`);
    for (const line of remote.stdout.split('\n')) {
      const ref = line.trim().split(/\s+/)[1] ?? '';
      const version = ref.replace(/^refs\/tags\/v/, '');
      if (versionPattern.test(version)) reserved.add(version);
    }
  }
  const queryGitHub = (endpoint, jqFilter, label) => {
    const response = runWithRetry('gh', ['api', '--paginate', endpoint, '--jq', jqFilter], {
      cwd: root,
      encoding: 'utf8',
    });
    assert.ifError(response.error);
    assert.equal(response.status, 0, `Cannot read ${label} from GitHub (${githubRepo}): ${response.stderr}`);
    for (const version of extractVersions(response.stdout)) reserved.add(version);
  };
  queryGitHub(`repos/${githubRepo}/releases?per_page=100`, '.[] | .tag_name, .name', 'GitHub Releases');
  if (includeOpenPrs) {
    queryGitHub(`repos/${githubRepo}/pulls?state=open&per_page=100`, '.[] | .title, .head.ref', 'open pull requests');
  }
  return [...reserved];
}

export function nextReleaseVersion(channel, {
  requested,
  reserved = [],
  lookup = versions,
  baseVersion = readProductVersion(repo),
} = {}) {
  assert(channel === 'alpha' || channel === 'beta' || channel === 'stable', `Expected channel alpha, beta or stable, got ${channel}`);
  const published = lookup('dimcode');
  const { optionalDependencies } = JSON.parse(readFileSync(path.join(repo, 'npm/package.json')));
  const packages = ['dimcode-alpha', ...Object.keys(optionalDependencies)];
  const released = [...new Set([...reserved, ...published, ...packages.flatMap(lookup)])];
  if (channel === 'alpha') {
    const alphas = released.filter((value) => isChannelVersion(value, 'alpha')).sort(comparePrerelease);
    let version = requested;
    if (!version) {
      const baseCore = isChannelVersion(baseVersion, 'alpha')
        ? coreOf(baseVersion)
        : (alphas.length > 0 ? coreOf(alphas.at(-1)) : '0.1.0');
      const eligible = alphas.filter((value) => compareCore(coreOf(value), baseCore) >= 0);
      version = eligible.length === 0 ? `${baseCore}-alpha.0` : incrementPrerelease(eligible.at(-1));
    }
    assert(isChannelVersion(version, 'alpha'), `Expected X.Y.Z-alpha.N, got ${version}`);
    assert(!released.includes(version), `${version} is already on npm or reserved`);
    if (alphas.length > 0) {
      assert(comparePrerelease(version, alphas.at(-1)) > 0, `Alpha ${version} must advance past ${alphas.at(-1)}`);
    }
    const betas = published.filter((value) => isChannelVersion(value, 'beta')).sort(comparePrerelease);
    assert(betas.length === 0 || compareCore(coreOf(version), coreOf(betas.at(-1))) <= 0,
      `Alpha ${version} must stay below the newest dimcode beta ${betas.at(-1)}`);
    return version;
  }
  if (channel === 'stable') {
    const stables = published.filter((value) => isChannelVersion(value, 'stable')).sort(compareCore);
    let version = requested;
    if (!version) {
      const betas = published.filter((value) => isChannelVersion(value, 'beta')).sort(comparePrerelease);
      assert(betas.length > 0, 'No published dimcode beta line to promote; stamp the stable version explicitly.');
      version = coreOf(betas.at(-1));
    }
    assert(stablePattern.test(version), `Expected X.Y.Z, got ${version}`);
    assert(compareCore(version, MIN_BETA_CORE) >= 0, `Stable ${version} must be at least ${MIN_BETA_CORE}`);
    assert(!released.includes(version), `${version} is already on npm or reserved`);
    if (stables.length > 0) {
      assert(compareCore(version, stables.at(-1)) > 0, `Stable ${version} must advance past ${stables.at(-1)}`);
    }
    return version;
  }
  const betas = released.filter((value) => isChannelVersion(value, 'beta')).sort(comparePrerelease);
  const stables = released.filter((value) => isChannelVersion(value, 'stable')).sort(compareCore);
  let baseCore = MIN_BETA_CORE;
  const committedCore = coreOf(baseVersion);
  if ((isChannelVersion(baseVersion, 'alpha') || isChannelVersion(baseVersion, 'beta'))
    && compareCore(committedCore, baseCore) > 0) {
    baseCore = committedCore;
  }
  if (stables.length > 0 && compareCore(baseCore, coreOf(stables.at(-1))) <= 0) {
    const [major, minor] = parseCore(coreOf(stables.at(-1)));
    baseCore = `${major}.${minor + 1}.0`;
  }
  let version = requested;
  if (!version) {
    const eligible = betas.filter((value) => compareCore(coreOf(value), baseCore) >= 0);
    version = eligible.length === 0 ? `${baseCore}-beta.0` : incrementPrerelease(eligible.at(-1));
  }
  assert(isChannelVersion(version, 'beta'), `Expected X.Y.Z-beta.N, got ${version}`);
  assert(compareCore(coreOf(version), MIN_BETA_CORE) >= 0,
    `Beta ${version} must be at least ${MIN_BETA_CORE}-beta.0`);
  assert(!released.includes(version), `${version} is already on npm or reserved`);
  if (betas.length > 0) {
    assert(comparePrerelease(version, betas.at(-1)) > 0, `Beta ${version} must advance past ${betas.at(-1)}`);
  }
  if (stables.length > 0) {
    assert(compareCore(coreOf(version), coreOf(stables.at(-1))) > 0,
      `Beta ${version} must advance past the newest dimcode stable ${stables.at(-1)}`);
  }
  return version;
}

export function nextAlphaVersion(requested, reserved = []) {
  return nextReleaseVersion('alpha', { requested, reserved });
}

/**
 * The product fields of `root` and the version each carries, named as a refusal
 * reports them. These are the fields a release PR synchronizes: one version is
 * shared by the executable, the eight npm packages and both runtime files.
 */
function productVersionFields(root) {
  const cargo = readFileSync(path.join(root, 'Cargo.toml'), 'utf8')
    .match(/\[workspace\.package\]\s+version = "([^"]+)"/)[1];
  const wrapper = JSON.parse(readFileSync(path.join(root, 'npm/package.json')));
  const runtime = JSON.parse(readFileSync(path.join(root, 'runtime/package.json')));
  const runtimeLock = JSON.parse(readFileSync(path.join(root, 'runtime/package-lock.json')));
  return [
    ['Cargo.toml [workspace.package] version', cargo],
    ['npm/package.json version', wrapper.version],
    ...Object.entries(wrapper.optionalDependencies)
      .map(([name, value]) => [`npm/package.json optionalDependencies ${name}`, value]),
    ['runtime/package.json version', runtime.version],
    ['runtime/package-lock.json version', runtimeLock.version],
    ['runtime/package-lock.json packages[""] version', runtimeLock.packages[''].version],
  ];
}

/**
 * The product fields of `root` that do not carry `version`, each as
 * `<field> says <committed>`; empty when the checkout carries it everywhere.
 */
export function versionMismatches(root, version) {
  return productVersionFields(root)
    .filter(([, committed]) => committed !== version)
    .map(([field, committed]) => `${field} says ${committed}`);
}

export function assertReleaseVersion(root, version) {
  const mismatches = versionMismatches(root, version);
  if (mismatches.length === 0) return version;
  throw new Error(`This main commit does not record ${version}: ${mismatches.join('; ')}. `
    + `Merge the release PR that commits ${version} into main, then dispatch again. `
    + `For recovery, dispatch an existing tag instead: -f tag=v${version}. `
    + `A version that is already tagged or published is rebuilt from its tag, never allocated again.`);
}

export function setAlphaVersion(version) {
  assert(isChannelVersion(version, 'alpha'), 'Expected an alpha version');
  stampBuildVersion(version);
}

export function setReleaseVersion(version) {
  releaseChannel(version);
  stampBuildVersion(version);
}

export function stampBuildVersion(version) {
  const previous = readProductVersion(repo);
  if (version === previous) return;
  const edit = (file, change) => writeFileSync(path.join(repo, file), change(readFileSync(path.join(repo, file), 'utf8')));
  const json = (file, change) => edit(file, (text) => {
    const data = JSON.parse(text);
    change(data);
    return `${JSON.stringify(data, null, 2)}\n`;
  });
  edit('Cargo.toml', (text) => text.replace(/(\[workspace\.package\]\s+version = ")[^"]+/, `$1${version}`));
  edit('npm/package.json', (text) => text.replaceAll(`"${previous}"`, `"${version}"`));
  json('runtime/package.json', (data) => { data.version = version; });
  json('runtime/package-lock.json', (data) => { data.version = version; data.packages[''].version = version; });
  execFileSync('cargo', ['metadata', '--format-version', '1'], { cwd: repo, stdio: ['ignore', 'ignore', 'inherit'] });
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const usage = 'Usage: node scripts/alpha-version.mjs [--verify VERSION | --print-channel | [--channel alpha|beta|stable] [--no-open-prs] | VERSION]';
  if (args[0] === '--verify') {
    assert(args.length === 2 && args[1], 'Usage: node scripts/alpha-version.mjs --verify VERSION');
    try {
      console.log(assertReleaseVersion(repo, args[1]));
    } catch (error) {
      console.error(error.message);
      process.exit(1);
    }
  } else if (args[0] === '--print-channel') {
    assert(args.length === 1, usage);
    console.log(releaseChannel(readProductVersion(repo)));
  } else if (args.length === 1 && !args[0].startsWith('-')) {
    setReleaseVersion(args[0]);
  } else {
    let channel = 'alpha';
    let includeOpenPrs = true;
    for (let index = 0; index < args.length; index += 1) {
      if (args[index] === '--channel') {
        channel = args[++index];
        assert(channel === 'alpha' || channel === 'beta' || channel === 'stable', usage);
      } else if (args[index] === '--no-open-prs') {
        includeOpenPrs = false;
      } else {
        assert.fail(usage);
      }
    }
    const reserved = collectReservedVersions(repo, { includeOpenPrs });
    console.log(nextReleaseVersion(channel, { reserved }));
  }
}
