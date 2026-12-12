import { appendFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

export const LINUX_CHECK_NAME = 'verify (linux)';
const DEFAULT_API = 'https://api.github.com';
const MAX_PAGES = 10;
const RETRY_STATUS = new Set([429, 500, 502, 503, 504]);

function apiUrl() {
  return (process.env.GITHUB_API_URL || DEFAULT_API).replace(/\/$/, '');
}

function compareCompleted(a, b) {
  const timeA = Date.parse(a.completed_at ?? '') || 0;
  const timeB = Date.parse(b.completed_at ?? '') || 0;
  if (timeA !== timeB) return timeB - timeA;
  return Number(b.id ?? 0) - Number(a.id ?? 0);
}

export function evaluateLinuxCheckRuns(checkRuns, sha, checkName = LINUX_CHECK_NAME) {
  const matching = (Array.isArray(checkRuns) ? checkRuns : []).filter(
    (run) => run && run.name === checkName,
  );
  const completed = matching
    .filter((run) => run.status === 'completed')
    .sort(compareCompleted);
  const latest = completed[0];
  if (latest && latest.conclusion === 'success') {
    return { ok: true, run: latest, matching };
  }
  const summary =
    matching.length === 0
      ? 'none'
      : matching
          .map((run) => `${run.status}:${run.conclusion ?? 'pending'} (${run.html_url ?? run.id ?? 'unknown'})`)
          .join(', ');
  return {
    ok: false,
    matching,
    reason:
      `No completed "${checkName}" check-run succeeded for commit ${sha} (observed: ${summary}). ` +
      `Run \`gh workflow run ci.yml --ref main\` and wait for "${checkName}" to succeed on ${sha}, then dispatch release.yml again.`,
  };
}

async function fetchJson(url, token, fetchImpl = fetch) {
  const headers = {
    Accept: 'application/vnd.github+json',
    'X-GitHub-Api-Version': '2022-11-28',
    'User-Agent': 'dim-release-preflight',
  };
  if (token) headers.Authorization = `Bearer ${token}`;
  let lastError;
  for (let attempt = 1; attempt <= 3; attempt++) {
    const response = await fetchImpl(url, { headers });
    if (response.ok) return response.json();
    const detail = (await response.text()).slice(0, 400);
    lastError = new Error(`GitHub check-runs request failed (${response.status}): ${detail}`);
    if (!RETRY_STATUS.has(response.status) || attempt === 3) throw lastError;
    await new Promise((resolve) => setTimeout(resolve, attempt * 500));
  }
  throw lastError;
}

export async function listLinuxCheckRuns({
  repository,
  sha,
  token,
  checkName = LINUX_CHECK_NAME,
  apiBase = apiUrl(),
  fetchImpl = fetch,
}) {
  if (!repository) throw new Error('GITHUB_REPOSITORY is not set');
  if (!sha || !/^[a-f0-9]{40}$/i.test(sha)) {
    throw new Error(`Invalid commit SHA: ${sha || '(empty)'}`);
  }
  const runs = [];
  const encodedName = encodeURIComponent(checkName);
  for (let page = 1; page <= MAX_PAGES; page++) {
    const url = `${apiBase}/repos/${repository}/commits/${sha}/check-runs?check_name=${encodedName}&per_page=100&page=${page}`;
    const payload = await fetchJson(url, token, fetchImpl);
    const batch = Array.isArray(payload?.check_runs) ? payload.check_runs : [];
    runs.push(...batch);
    if (batch.length < 100 || runs.length >= Number(payload?.total_count ?? runs.length)) {
      break;
    }
  }
  return runs;
}

export async function verifyReleaseLinux({
  repository = process.env.GITHUB_REPOSITORY,
  sha = process.argv[2] || process.env.GITHUB_SHA,
  token = process.env.GH_TOKEN || process.env.GITHUB_TOKEN || '',
  checkName = LINUX_CHECK_NAME,
  apiBase = apiUrl(),
  fetchImpl = fetch,
} = {}) {
  const runs = await listLinuxCheckRuns({ repository, sha, token, checkName, apiBase, fetchImpl });
  const verdict = evaluateLinuxCheckRuns(runs, sha, checkName);
  if (!verdict.ok) throw new Error(verdict.reason);
  return verdict.run;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    const run = await verifyReleaseLinux();
    const message = `Verified "${LINUX_CHECK_NAME}" succeeded for ${process.argv[2] || process.env.GITHUB_SHA}: ${run.html_url ?? run.id}`;
    console.log(message);
    if (process.env.GITHUB_STEP_SUMMARY) {
      appendFileSync(process.env.GITHUB_STEP_SUMMARY, `${message}\n`);
    }
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exit(1);
  }
}
