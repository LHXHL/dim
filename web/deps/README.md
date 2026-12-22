# Web Markdown renderer

**Keep the pinned `@pierre/words` 0.2.2-t3.4 for now** ([#2893](https://github.com/arcships/dim/issues/2893)).
This preserves Dim's streaming and message controls while leaving TeX as source.
Neither enabling Words math nor swapping in the default Markstream components
meets the native KaTeX, replay and session isolation requirements together.

## Why Words is here

The [React migration](https://github.com/arcships/dim/pull/2726) targeted PinaCode's chat experience.
It went from [Streamdown](https://github.com/arcships/dim/commit/4875f9bc0)
to [Words 0.3.0 and Pele](https://github.com/arcships/dim/commit/605cd53ae)
to [this pin](https://github.com/arcships/dim/commit/6ca7349fb).
Those records give no comparison with `markstream-react` or public PinaCode URL.

The Words tarball is the unmodified PinaCode Web dependency at `f9a405e77a`.
Its `t3-fork.json` records [the fork source](https://github.com/pingdotgg/pierre/tree/7c04b7f185a34ab3fd80aec53e7e6b9fb780619d) and upstream base. The archive contains its Apache 2.0 license and third-party notices, which the Web build includes in `THIRD-PARTY-NOTICES.txt`.

## Evaluation at [599bbfd7a](https://github.com/arcships/dim/commit/599bbfd7a)

**Words needs a typed TeX output.** Render each sample separately with
`renderToHtml` and `math: true`. The pin produces SVG for `$x$`.
Upstream `@pierre/words/no-math` 0.3.0 produces the same `<p><code>x</code></p>`
for `$x$`, `$$x$$` and `` `x` ``. A multiline `$$` block also collides with an
unlabelled code fence. Passing `sourcePositions` and `codeMeta` did not recover
positions or a TypeScript fence's `title`. Prefer a small adapter if Words can
supply distinct inline and display TeX with source ranges while retaining fence
metadata. Avoid a second Markdown scanner or extracting math from SVG.

**Markstream can deliver KaTeX.** In Chrome 159 under the Web CSP, React 19.3.1,
`markstream-react` 2.0.41 and `katex` 0.19.1 with local CSS and fonts produced
three visible formulas and three MathML trees for inline, display and table math.
Replaying the message one character at a time or in random chunks of 1–7
characters matched a fresh render, including currency, escaped dollars and code.
Registering the packaged KaTeX Worker produced three visible formulas but zero
MathML trees. Custom math nodes on the main thread also worked with
`trust: false` and `output: "htmlAndMathml"`.

Two checks rule out a direct swap in [Dim's message renderer](../src/react/chat-markdown.tsx).
Use `MarkdownRender` with `content`, `htmlPolicy="safe"` and `fade`,
`batchRendering` and `deferNodesUntilVisible` disabled.

- Render `开放 $x` with `final={false}`, then change only `final` to `true`.
  The formula remained typeset. A fresh final mount showed literal `开放 $x`.
  Remounting the message can discard control state such as code wrapping.
- With session `here`, render `![other](/api/sessions/other/files/other)`.
  Dim showed alt text. Markstream requested the same-origin image. CSP alone
  cannot enforce session scope. A custom image node suppressed the request,
  and an inline-code override handled a task click, but these require Dim policy.

The Vite 6.4.4 probe required exact-version [license records](../licenses/README.md)
for the renderer, `markstream-core` 2.0.41 and `stream-markdown-parser` 1.2.39.
On first math use, KaTeX JavaScript and two local WOFF2 fonts added 118 KiB
(gzip) to the main-thread probe. The Worker entry and script cost 84 KiB
(gzip) before fonts.

## When to reconsider

Reconsider Markstream once replay agrees without losing control state and an
adapter preserves HTML sanitization, session images, path copy, skills, focusable
tables and titled fences with wrap and copy. Reuse Shiki and Pele, keeping open
Mermaid fences inert during streaming. Verify screen-reader output and copying
inline code and original TeX, with task clicks taking precedence. The parser
normalized `$$\n  x\n$$` to `$$x$$` in `raw`. Compare startup, lazy assets and
long-reply update p95 on equivalent builds before switching.
