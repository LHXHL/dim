# Plugin Ecosystem and Maintenance Rules

Stable rules governing Dim's extension layering, kernel protection boundary, creator-perspective evaluation of external ecosystems, UI intent classification, extension surface stability, and open-source plugin onboarding, forking, and catalog maintenance.

This document is orthogonal to existing rules and decisions and does not repeat their contracts:

- Runtime scopes, Timeline/Dispatcher invariants, pure data faces, and first-party/third-party leaf parity live in [architecture.md](architecture.md).
- Plugin model, runtime vs configuration ownership, and cross-scope routing live in [plugin-model-and-routing.md](../decisions/plugin-model-and-routing.md).
- Plugin distribution, runtime management, MCP/Skills/Hooks, and client UI extension trust boundaries live in [providers-extensions-and-capabilities.md](../requirements/providers-extensions-and-capabilities.md) and [clients-and-interaction.md](../requirements/clients-and-interaction.md).
- Change levels and issue triage live in [PRODUCT.md](../../PRODUCT.md) and [issue-maintenance.md](issue-maintenance.md).

Record stable rules only—never live catalog inventories, external ecosystem survey snapshots, or code and protocol internals.

## 1. Capability Layering and Minimal Hosting

Choose the lightest extension layer that cleanly matches the problem rather than wrapping static knowledge, standard tools, or configuration forms inside heavy code plugins:

| Layer | Best fit | Boundary |
| --- | --- | --- |
| **Native core capabilities** | General product foundation (branches, archiving, permissions and sandbox, model routing, remote sharing, scheduling, workflow engine) | Do not duplicate through external plugins or bend core semantics to match a single external plugin's conventions |
| **Content-only extensions (Skill / Prompt / Workflow)** | Domain methodologies, prompt templates, behavioral guidelines, and lightweight workflow orchestration scripts | Requires no resident code runtime; deliver as declarative content first |
| **External tools and isolated views (MCP / MCP Apps)** | External services, data sources, tool suites, and sandboxed interactive view cards | Follow standard MCP protocols and Session-scoped lifecycles without intruding on host state machines |
| **Native code plugins (Process / Session / Branch)** | Logic participating in Dim lifecycles, registering tools/methods/submit checks, reacting to events, or maintaining rebuildable domain state | Preserve scope, pure data-face, and rebuildable-state invariants; prefer declarative settings over custom frontend forms |
| **Client UI extensions (Themes / Functional surfaces)** | Visual restyling or new client display and interaction surfaces | Presentation-layer capability only; keep business state and logic in backend plugin data faces, decoupled from the kernel |

Additional constraints:

- **First-party / third-party parity:** first-party feature plugins and third-party ecosystem plugins share the exact same public data faces and event contracts, with no backdoors reserved for internal features or specific external ecosystems (see [architecture.md](architecture.md) §7).
- **No foreign-host compatibility kernel:** do not replicate another agent host's private lifecycle, service container, global object model, or non-data-face hooks inside Dim's kernel.

## 2. Kernel Protection Boundary

- **Ecosystem compatibility does not drive kernel changes.** Evaluating, onboarding, or adapting external ecosystem plugins must not modify Dim's kernel logic (core runtime, Timeline/Dispatcher, Session/Branch state machines, or the lifecycle of core built-in capabilities) by default.
- **Sole bar for kernel evolution.** Adding or changing a kernel primitive is justified only when the requirement stands independently from the lifecycle and domain-agnostic abstraction perspective of Dim's own mechanisms—meaning it remains a genuinely missing platform primitive even with all external compatibility motivation removed—and passes review under [PRODUCT.md](../../PRODUCT.md) and [architecture.md](architecture.md).
- **No single-API workarounds.** When an external plugin relies on foreign-host internals (such as mutating raw model streams in flight, rewriting history outside the Timeline, or patching private host DOM), re-evaluate a native alternative under §3 first. If the behavior crosses Dim's security or architectural boundaries, classify it honestly as unsupported rather than introducing kernel special cases, compatibility shims, or a second model-context path.

## 3. Creator-Perspective Evaluation for External Ecosystems

Do not evaluate external plugins through mechanical 1:1 API mapping against a foreign host. Apply a two-step judgment anchored in the **plugin creator's original product goal** and **concrete value to Dim users**:

1. **Step 1 — Is the goal useful on Dim?**
   - **Already solved natively by Dim:** do not introduce as a plugin; if native ergonomics fall short, improve the native capability directly.
   - **Only patches a foreign host's quirks or UI friction:** do not port the patch; audit whether Dim clients suffer from an analogous gap and, if so, fix the client directly.
   - **Solves a real user need not yet covered natively:** worth bringing to Dim; proceed to Step 2.
2. **Step 2 — Can the goal be realized natively in a better way on Dim?**
   - **Decouple goal from foreign implementation:** extract what the creator intended to achieve, then select the most natural Dim layer from §1 (Skill, Workflow, MCP, declarative settings, event-driven code plugin, or client extension).
   - **Prefer native redesign over mechanical porting:** whenever Dim's native model achieves the creator's goal cleanly with equal or better user experience, redesign natively for simplicity, safety, and cross-client consistency rather than copying the foreign host's structure.
   - **Surface genuine extension gaps honestly:** when a high-value goal is blocked by a missing non-kernel extension surface (especially client UI placements or theme contracts), record it as a dedicated platform/client extension requirement rather than shipping fragile workarounds.

## 4. Four-Way Classification of UI and Interaction Needs

Never lump all frontend-bearing plugins into one "UI compatibility" bucket. Classify UI needs by their actual product intent:

| Category | Actual intent | Rule |
| --- | --- | --- |
| **1. Pseudo-UI (settings and status forms)** | Forms for toggling options, entering parameters/credentials, or viewing simple state written only because the foreign host lacked generic settings UI | **Drop the custom frontend:** collapse into schema-backed declarative plugin settings managed through Dim's settings sources (`dimcode settings` and the in-session `plugin config` tool); treat automatic graphical settings rendering in TUI, Web, and desktop clients as a separate client requirement rather than duplicating custom forms per plugin |
| **2. Host ergonomic patches** | Local fixes for a foreign host's sidebar, list behavior, layout, keybindings, or rendering lag | **Never port as a plugin:** check whether Dim clients share the friction and fix the client itself if needed |
| **3. Themes and visual skins** | Cohesive visual restyling covering palettes, typography, wallpapers, or complete skins | **Dedicated theme/skin extension layer:** serve through declarative client theme/skin contracts, separate from business-plugin script injection |
| **4. New functional display and interaction surfaces** | New business views and interactive controls absent from the base UI (session side panels, dedicated navigation views, composer docks, custom tool-result views, global overlays) | **Non-kernel client UI extensions:** target existing session side panels or MCP Apps views when they fit; plan additional placements as client UI extension surfaces strictly decoupled from the kernel |

Additional constraint:

- **Honest cross-client boundaries:** terminal TUI, Web workspace, and native desktop clients differ inherently in presentation capabilities. Keep core logic in backend plugin data faces so UI remains a thin presentation layer, and declare supported client surfaces explicitly rather than pretending browser-only extensions work transparently everywhere.

## 5. Extension Surface Stability and Ecosystem Stewardship

- **Experimental vs Stable extension surfaces:** outward developer documentation and extension contracts classify each public surface as `Experimental` or `Stable`, owned by Dim core maintainers. `Experimental` surfaces may iterate freely and must not be depended on by public catalog listings. Once a surface is marked `Stable`, breaking changes require explicit migration notes, and public catalog CI runs compatibility checks against active listings so ecosystem breakage is surfaced rather than discovered silently by users.
- **Anti-Sherlocking stewardship:** core engineering focuses on shared platform plumbing while leaving specialized vertical workflows to the ecosystem. When Dim adopts a capability natively that substantially overlaps an active community plugin, give affected creators an early heads-up, credit the original plugin and author publicly in release and migration notes, and avoid abrupt surprise displacement.

## 6. Open-Source Onboarding, Forking, and Catalog Maintenance

Growing Dim's plugin ecosystem balances **immediate usability for Dim users** with **respect for creators' intellectual property, authorship, and user safety**.

### 6.1 License, Ownership, and Disclosure Baseline

- **Open-source license gate:** fork adaptation and catalog listing apply strictly to standalone repositories carrying an explicit open-source license that permits modification and redistribution, while honoring all upstream license obligations (attribution, notice retention, and reciprocal terms where applicable). Built-in or default code merged into Dim's main repository is further restricted to permissive licenses compatible with Dim's MIT license. Repositories without a clear license or carrying proprietary/no-redistribution terms are never forked or listed without explicit creator authorization.
- **Creator IP and attribution stay intact:** every fork and catalog entry preserves upstream `LICENSE` files, copyright notices, original author attribution, and upstream repository links verbatim—never stripping provenance or impersonating an official upstream release.
- **Catalog safety and disclosure rules:** every plugin listed in a public Dim catalog must comply with four baseline rules:
  1. **No obfuscated code:** shipped plugin code must remain auditable.
  2. **No silent self-updates:** plugins must never download or replace their own code outside Dim's user-confirmed update flow.
  3. **No undisclosed telemetry:** any analytics or remote reporting must be opt-in or clearly disclosed up front.
  4. **Explicit capability disclosure:** external network services, paid features or external accounts, out-of-workspace data access, and supported client surfaces (TUI, Web, desktop) must be declared clearly in plugin documentation and metadata.

### 6.2 Author vs Maintainer, Fork-First Listing, Claim, and Adoption

- **Decouple `author` from `maintainer`:** catalog entries distinguish the original creator (`author`, permanent attribution and IP) from the active steward (`maintainer`, which may be the upstream creator, Dim ecosystem maintainers, or a vetted community adopter).
- **Non-invasive single-repo multi-host commits:** land Dim support as a clean additive commit (Dim plugin manifest plus isolated Dim adapter or native entry, leaving foreign-host source and behavior untouched) so the Dim-maintained fork and the PR sent upstream share the exact same change.
- **Stable plugin identity:** align the plugin name with the original plugin from initial listing so migrating the catalog source between fork and upstream preserves user settings and state without disruption.
- **Creator Claim and Community Adoption:**
  - **Creator Claim:** an original creator may verify upstream ownership at any time to claim the catalog entry, switch its source directly to their upstream repository, and hold verified creator status.
  - **Community Adoption:** when an upstream creator cannot maintain Dim support or an existing fork becomes inactive, vetted community contributors may formally adopt maintenance rather than concentrating all forks indefinitely on the core team, while keeping original author attribution intact.
- **Standard lifecycle:**

```text
  Upstream open-source repo (explicit license permitting modification & redistribution)
       │
       ▼  1. Fork + non-invasive initial commit (preserving LICENSE, copyright, author credit)
  Maintained fork ──▶ List in Dim catalog (author, maintainer, upstream, license, fork status)
       │
       ▼  2. Send the same clean initial commit as a PR to the upstream creator
       ├─▶ Creator accepts / claims: switch catalog source to upstream repo; archive fork pointing upstream
       └─▶ Creator declines or cannot maintain: keep on fork (maintained by Dim or vetted community adopter)
```

### 6.3 Catalog Transparency, Promotion Bar, and Three-Stage Retirement

- **Transparent provenance:** catalog entries clearly display the upstream repository, original `author`, current `maintainer`, license, supported clients, and source status (direct upstream vs maintained fork).
- **Verified, respectful upstream PRs:** every upstream PR must be tested and verified end-to-end with a clear explanation of its non-invasive scope and maintenance boundary; unverified automated mass PRs are prohibited.
- **Support isolation and maintainer responsiveness:** maintained forks track upstream bug and security fixes as needed and handle Dim-specific adaptation issues in the fork repository rather than shifting support burden onto upstream authors. Switch catalog pointers to upstream promptly when a creator claims or adopts Dim support, and handle creator objections to unofficial listing promptly and respectfully.
- **Promotion bar (featured / built-in):** entering official recommended or built-in plugin sets requires passing automated plugin checks, using declarative settings where appropriate, providing complete license and disclosure documentation, and maintaining active stewardship.
- **Three-stage retirement:** retire superseded, abandoned, or unsafe catalog entries in predictable stages rather than dropping them without notice:
  1. **`Deprecated`:** record the date, explicit reason (such as superseded natively, upstream archived, unmaintained, or incompatible surface), and replacement/migration guidance while keeping the entry usable.
  2. **`Disabled`:** block fresh installation with a clear reason and migration path while preserving guidance for existing users.
  3. **`Removed`:** prune the entry from the catalog after a grace period so unmaintained or risky entries do not accumulate.
