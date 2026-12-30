# Open-Source Compliance, Distribution & Upstream Handoff

Porting a third-party plugin balances immediate usability for Dim users with strict respect for the original creator's license, intellectual property, and support boundaries.

## 1. License & Attribution Gate (Check Before Porting)

Verify all four items before writing an adapter or opening a fork:

1. **Upstream reachability:** run `git ls-remote --exit-code <url> HEAD`. Skip stale package-registry entries whose source repository returns 404 or is private.
2. **Explicit open-source license:** the standalone repository must carry an explicit OSI open-source license permitting modification and redistribution (for example MIT, Apache-2.0, BSD-2-Clause, BSD-3-Clause, ISC, MPL-2.0, GPL/LGPL/AGPL where reciprocal obligations are honored). Repositories with no license, `UNLICENSED`, or non-commercial/source-available terms are never forked or listed without written creator permission.
3. **Verbatim provenance:** preserve upstream `LICENSE` files, copyright notices, original author attribution, and upstream repository URLs intact. Never strip attribution or imply an unofficial fork is an official upstream release.
4. **Built-in vs external bar:** standalone external plugins may use any open-source license that permits redistribution when its obligations are met; code merged into Dim's own repository must remain compatible with MIT.

## 2. Safety, Disclosure & Surface Stability Baselines

Every adapted plugin intended for public sharing or catalog listing must satisfy:

1. **No obfuscated code:** shipped adapter and runtime files must remain human-auditable (no obfuscated bundles or encoded `eval` loaders).
2. **No silent self-updates:** never download or overwrite plugin files outside Dim's user-confirmed `dimcode plugin update` flow.
3. **No undisclosed telemetry:** any remote analytics or reporting must be opt-in or prominently disclosed before installation.
4. **Explicit capability disclosure:** document external network services, required accounts or paid tiers, out-of-workspace file access, and supported client surfaces (**TUI**, **Web**, **Desktop**) clearly.
5. **Stable public surfaces only:** public or catalog-listed ports must depend solely on documented `Stable` Dim extension surfaces—never `Experimental` surfaces or private runtime symbols.

## 3. Distribution, Tag Pinning & Zero-Loss Takeover

Dim's Git installer enforces strict transport and ref rules:

- **Transport:** only `https://` and `ssh://` URLs are accepted; `file://` URLs are refused at install time.
- **Ref pinning:** `dimcode plugin install <url> --ref <ref>` clones via `git clone --branch <ref>`. Passing a raw 40-char commit SHA fails with `RPC -32000, acquire_failed`—always publish and install against an immutable **Git tag** (such as `v1.2.0-dim.1` on a fork or `v1.3.0` on upstream) while recording the resolved commit SHA for verification.
- **Stable plugin name for Fork -> Upstream migration:** keep `dim-plugin.json` `"name"` identical to the original plugin from day one so user `settings` and `pluginFiles` survive switching from a maintained fork to the creator's upstream repository without reconfiguration:

```sh
export DIMCODE_HOME=/tmp/dim-takeover-demo
# 1. Install the creator's upstream release under a new candidate ID (same manifest "name")
dimcode plugin install https://github.com/CREATOR/REPO.git --ref v1.3.0 --id my-plugin-upstream
dimcode plugin list                               # active candidate switches to my-plugin-upstream
# 2. Remove the old fork candidate; user settings stay intact
dimcode plugin remove my-plugin
dimcode --home "$DIMCODE_HOME" daemon stop && rm -rf "$DIMCODE_HOME"
```

## 4. Verified Upstream PR Checklist & Template

Never send unverified or bulk automated PRs. Before opening an upstream PR:

- [ ] `git diff` touches zero upstream source files (`git status --short` shows only `dim-plugin.json` and `dim/`, plus `package.json` / `package-lock.json` only when `"dependencies": "npm"` is declared).
- [ ] `dimcode plugin check . --json` reports `0 errors, 0 warnings`.
- [ ] End-to-end smoke test passed in an isolated `DIMCODE_HOME` (never `~/.dimcode`), including `plugin reload` and `plugin disable` cleanup.
- [ ] Upstream test suite (if present) still passes untouched.
- [ ] Fork README or PR description states clearly that Dim-specific adaptation issues are handled by the fork maintainers unless the creator opts in.

### Respectful Upstream PR Template

```markdown
## Summary

Add non-invasive support for [Dim](https://github.com/arcships/dim) (`dimcode`) alongside your existing host integration.

- **Non-invasive scope:** adds only `dim-plugin.json` and `dim/` at the plugin root (plus `package.json` / `package-lock.json` only if `"dependencies": "npm"` is required), leaving existing source files untouched.
- **Reuses your core implementation directly:** wraps `<upstream module/skills/mcp>` without altering existing behavior, dependencies, or lockfiles.
- **Supported Dim clients:** TUI / Web / Desktop (adjust honestly).

## Verification

Tested against an isolated `DIMCODE_HOME`:
- `dimcode plugin check . --json` -> `0 errors, 0 warnings`
- Installed with `dimcode plugin install "$PWD"` (add `--format native` if multi-host) and verified `<key user flow, reload, disable>`

## Maintenance Boundary

If you prefer not to maintain Dim support directly, no problem at all—we are happy to keep this adaptation in our community fork with full attribution and direct Dim-specific issues there. If you merge it, we will point the Dim catalog directly to your upstream repository and archive the fork.
```
