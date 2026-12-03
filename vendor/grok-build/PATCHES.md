# Local patches

Each change to vendored source is its own commit, with the reason in the
message, so it can be compared against upstream at `SOURCE_REV`. Modified files
carry a `// Modified by dim-agent:` line at the top.

- `xai-ratatui-textarea/src/textarea.rs`, `src/textarea_tests.rs`: include the empty end-caret row in
  wrapped layout when the final row fills its terminal-cell width, so viewport
  scrolling does not hide the caret (#2471).
- `xai-grok-markdown/build.rs`: precompile the existing two-face syntax set without
  the extra `Swift.sublime-syntax` asset. The asset is omitted because its
  redistribution license has not been verified. Swift uses the existing syntax
  set's lookup/fallback behavior.
- `xai-grok-markdown/src/syntax.rs`: drop the Swift special case (`patched_swift`)
  and the tests of the patched grammar's string and interpolation scopes, which
  left with the asset; two-face's Swift is found like any other syntax.
- `xai-grok-markdown/src/fence_lines.rs` (+ `lib.rs`, `parse.rs`, `style.rs`,
  `url_scan.rs`): add `FenceLines`, an incremental highlighter that carries
  syntect's resumable per-line state so a streaming consumer highlights one
  finished fence line per frame without re-parsing the whole block; the batch
  conversion helper, `merge_styles` and the per-line plain-link scanner are
  published for it. The transcript's streaming path uses this for unfinished
  code fences; upstream keeps one-shot whole-block highlighting only; `FenceLines::rewind`
  checkpoints the width-independent parse and highlight states before the
  youngest line fed, so a consumer rebuilding its layout (a resize) never
  re-reads the source of lines whose rows already committed.
