/**
 * The text a click on rendered Markdown copies: inline code as written, math as
 * its LaTeX source. Undefined when the click is on nothing copyable, so the
 * caller leaves the click alone.
 */
export function copyTextForClick(target: Element): string | undefined {
  const code = target.closest("code.inline-code")
  if (code !== null) return code.textContent ?? undefined
  const math = target.closest("[data-markstream-math]")
  const tex = math?.querySelector('annotation[encoding="application/x-tex"]')
  return tex?.textContent ?? undefined
}
