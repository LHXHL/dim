import mermaid from "mermaid"
import { useEffect, useId, useState, type ReactNode } from "react"

mermaid.initialize({
  startOnLoad: false,
  securityLevel: "strict",
  suppressErrorRendering: true,
  theme: "neutral",
  htmlLabels: false,
  flowchart: { useMaxWidth: false, rankSpacing: 32, padding: 12 },
})

export default function MermaidDiagram({ code, fallback }: { code: string; fallback: ReactNode }) {
  const id = `diagram-${useId().replace(/[^\w-]/g, "")}`
  const [rendered, setRendered] = useState<{ code: string; src: string }>()
  useEffect(() => {
    let current = true
    void mermaid.render(id, code).then(({ svg }) => {
      if (current) setRendered({ code, src: `data:image/svg+xml,${encodeURIComponent(svg)}` })
    }, () => {})
    return () => { current = false }
  }, [code, id])

  if (rendered?.code !== code) return fallback
  return <div className="rw-mermaid">
    <img src={rendered.src} alt="Mermaid diagram" />
  </div>
}
