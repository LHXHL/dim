## Summary

<!-- What changes and why. Link the primary issue (`Fixes #N` / `Refs #N`). -->

<!-- For non-trivial changes:
- **Blocks & invariants**: changed responsibility blocks and key invariants owned; any deleted tests and their replacements.
- **Contract / structure deltas**: public contract, persistence, or trust-boundary changes (if any).
-->

## Checklist

Mark each item or note `n/a` with a brief reason. Rules: [AGENTS.md](../AGENTS.md), [architecture rules](../docs/rules/architecture.md), [decision lifecycle](../docs/decisions/README.md) ([Decision 028](../docs/decisions/documentation-and-governance.md)).

- [ ] **Scope & ownership:** state, lifecycle, and background work belong to the right owner (`process` / `Session` / `branch`); no wiring modules or cross-owner state reads.
- [ ] **Timeline & Dispatcher:** critical facts commit atomically and are rebuildable; handlers stay non-blocking; model context enters only through adopted inputs and tool results.
- [ ] **Public interfaces & data faces:** external data is validated once at the boundary; new/changed public services use pure data faces with binding/wire parity.
- [ ] **Ablation & comments:** unnecessary abstractions, wrappers, intermediate state, and restating/doc-linked comments have been removed.
- [ ] **Verification:** affected user flows and checks ran with evidence recorded below.

## Verification

<!-- Commands run and observed results. -->
