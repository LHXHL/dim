export type CitationOrigin = { id: string; sourceOffset?: number }

export type CitationTarget = CitationOrigin & { excerpt: string }

export type DraftCitation = { block: string; origin?: CitationOrigin; comment?: string; at?: number }

export function citationText({ block, comment }: DraftCitation) {
  return comment ? `${block}\n\nComment: ${comment}` : block
}

export function citationExcerpt(block: string) {
  return block.replace(/^> ?/gm, "")
}
