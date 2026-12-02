import { Code, Workflow } from "lucide-react"
import { renderAsync } from "pele/lazy"
import { type ReactNode, useEffect, useState } from "react"
import { ImagePreview } from "./image-preview"
import { appLocale, translate } from "./i18n"
import { appearance, useStoreValue } from "./stores"

export default function MermaidDiagram({ code, source, copy }: { code: string; source: ReactNode; copy: ReactNode }) {
  const theme = useStoreValue(() => appearance.resolvedTheme)
  useStoreValue(() => appLocale.value)
  const [showCode, setShowCode] = useState(false)
  const [result, setResult] = useState<{ code: string; theme: string; src: string | null }>()

  useEffect(() => {
    let obsolete = false
    void renderAsync(code.trim(), { links: false, images: false, autoDirection: false }).then(({ svg }) => {
      if (obsolete) return
      const root = new DOMParser().parseFromString(svg, "image/svg+xml").documentElement as unknown as SVGSVGElement
      if (root.localName !== "svg") throw new Error("Invalid diagram")
      const tokens = getComputedStyle(document.documentElement)
      for (const [name, token] of Object.entries({
        fg: "ink", bg: "paper", muted: "muted", line: "muted", surface: "wash", "surface-alt": "app", border: "muted",
      })) root.style.setProperty(`--pele-${name}`, tokens.getPropertyValue(`--rw-${token}`).trim())
      const image = encodeURIComponent(new XMLSerializer().serializeToString(root))
      setResult({ code, theme, src: `data:image/svg+xml,${image}` })
    }).catch(() => {
      if (!obsolete) setResult({ code, theme, src: null })
    })
    return () => { obsolete = true }
  }, [code, theme])

  const diagram = result?.code === code && result.theme === theme ? result : undefined
  const label = translate(showCode ? "chat.mermaidShowDiagram" : "chat.mermaidShowSource")
  return <div className="rw-code-fence rw-mermaid">
    <div className="rw-code-header">
      <span>mermaid</span>
      {diagram?.src && <button type="button" aria-label={label} title={label} aria-pressed={showCode} onClick={() => setShowCode(!showCode)}>
        {showCode ? <Workflow size={16} /> : <Code size={16} />}
      </button>}
      {copy}
    </div>
    {!showCode && diagram?.src
      ? <ImagePreview src={diagram.src} label={translate("chat.mermaidDiagram")} openLabel={translate("chat.mermaidOpen")} />
      : <>{diagram?.src === null && <p className="rw-mermaid-error">{translate("chat.mermaidFallback")}</p>}{source}</>}
  </div>
}
