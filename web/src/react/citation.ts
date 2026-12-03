import type { CitationRange } from "../rpc/protocol"

export type CitationOrigin = { id: string; sourceOffset?: number }

export type CitationTarget = CitationOrigin & { excerpt: string }

export type DraftCitation = { block: string; origin?: CitationOrigin; comment?: string; at?: number }

export const citationCommentPrefix = "\n\nComment: "

export function citationText({ block, comment }: DraftCitation) {
  return comment ? `${block}${citationCommentPrefix}${comment}` : block
}

export function citationExcerpt(block: string) {
  return block.replace(/^> ?/gm, "")
}

export function restoreCitations(text: string, ranges: readonly CitationRange[]): DraftCitation[] {
  return ranges.map(({ sourceId, sourceOffset, start, quoteEnd, end }) => ({
    at: start, origin: { id: sourceId, sourceOffset }, block: text.slice(start, quoteEnd),
    ...(quoteEnd < end ? { comment: text.slice(quoteEnd + citationCommentPrefix.length, end) } : {}),
  }))
}
