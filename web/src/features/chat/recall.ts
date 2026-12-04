import type { CitationRange, OperatorBlock, RestoredBlock } from "../../rpc/protocol"

export type RecalledImage = RestoredBlock & { batch: number }

/** Restores queued content at its original position, preserving image order between text runs. */
export function restoreQueuedContent(
  draft: string,
  images: readonly RecalledImage[],
  blocks: readonly OperatorBlock[],
  at: number,
  batch: number,
): { draft: string; images: RecalledImage[]; next: number; citations?: CitationRange[] } {
  if (blocks.length === 0) return { draft, images: [...images], next: at }
  const position = Math.min(at, draft.length)
  const before = draft.slice(0, position)
  let inserted = position > 0 && !before.endsWith("\n") ? "\n" : ""
  let previousText = false
  const placements: RecalledImage[] = []
  const citations: CitationRange[] = []
  for (const block of blocks) {
    if (block.type === "image") {
      placements.push({ at: position + inserted.length, image: block, batch })
      previousText = false
    } else if (block.type === "attachment") {
      placements.push({ at: position + inserted.length, attachment: block, batch })
      previousText = false
    } else {
      if (previousText) inserted += "\n"
      const offset = position + inserted.length
      for (const cite of block.citations ?? []) {
        citations.push({ ...cite, start: offset + cite.start, quoteEnd: offset + cite.quoteEnd, end: offset + cite.end })
      }
      inserted += block.text
      previousText = true
    }
  }
  if (position < draft.length) inserted += "\n"
  const kept = images.map((image) => image.at > position || (image.at === position && image.batch !== batch)
    ? { ...image, at: image.at + inserted.length }
    : image)
  return { draft: before + inserted + draft.slice(position), images: [...kept, ...placements], next: position + inserted.length,
    ...(citations.length ? { citations } : {}) }
}

/** Returns stored image placements after an edit to the plain-text draft. */
export function moveImageOffsets(previous: string, next: string, images: readonly RecalledImage[]): number[] {
  let start = 0
  while (start < next.length && start < previous.length && next[start] === previous[start]) start++
  let end = 0
  while (end < next.length - start && end < previous.length - start && next[next.length - 1 - end] === previous[previous.length - 1 - end]) end++
  const delta = next.length - previous.length
  const tail = previous.length - end
  return images.map(({ at }) => at <= start ? at : at >= tail ? at + delta : start)
}
