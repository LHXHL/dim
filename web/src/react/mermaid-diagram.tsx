import mermaid from "mermaid"
import { CodeBlock, Streamdown, type DiagramPlugin, type MermaidErrorComponentProps } from "streamdown"
import { appLocale, translate } from "./i18n"
import { appearance, useStoreValue } from "./stores"

let rendering = Promise.resolve()
const diagram: DiagramPlugin = {
  language: "mermaid",
  name: "mermaid",
  type: "diagram",
  getMermaid(config) {
    return {
      initialize: mermaid.initialize,
      render(id, code) {
        const result = rendering.then(async () => {
          mermaid.initialize({
            theme: "base",
            themeVariables: config?.themeVariables,
            fontFamily: "system-ui, sans-serif",
            flowchart: { useMaxWidth: false, nodeSpacing: 25, rankSpacing: 35, padding: 12 },
            startOnLoad: false,
            securityLevel: "strict",
            suppressErrorRendering: true,
            htmlLabels: false,
          })
          const { svg } = await mermaid.render(id, code)
          const root = new DOMParser().parseFromString(svg, "image/svg+xml").documentElement
          const [, , width = 0, height = 0] = (root.getAttribute("viewBox") ?? "").trim().split(/[\s,]+/).map(Number)
          if (!(width > 0 && height > 0 && Number.isFinite(width) && Number.isFinite(height))) {
            throw new Error("Invalid Mermaid diagram dimensions")
          }
          const source = encodeURIComponent(svg)
          return { svg: `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${width} ${height}" width="${width}" height="${height}" style="max-width:none"><image width="${width}" height="${height}" href="data:image/svg+xml,${source}"/></svg>` }
        })
        rendering = result.then(() => {}, () => {})
        return result
      },
    }
  },
}

function MermaidSource({ chart }: MermaidErrorComponentProps) {
  return <CodeBlock code={chart} language="mermaid" />
}

const plugins = { mermaid: diagram }
const controls = { code: false, table: false, mermaid: { copy: false, download: false } }
const themes = {
  light: {
    background: "#ffffff", primaryColor: "#edf3ef", primaryTextColor: "#25342c", primaryBorderColor: "#85998d",
    lineColor: "#687d72", tertiaryColor: "#f7f9f7", tertiaryTextColor: "#25342c", tertiaryBorderColor: "#b9c8bf", edgeLabelBackground: "#f7f9f7",
  },
  dark: {
    darkMode: true,
    background: "#101010", primaryColor: "#222826", primaryTextColor: "#ededed", primaryBorderColor: "#586b62",
    lineColor: "#9ba8a1", tertiaryColor: "#181d1b", tertiaryTextColor: "#ededed", tertiaryBorderColor: "#343e39", edgeLabelBackground: "#171717",
  },
} as const
const mermaidOptions = {
  light: { config: { themeVariables: themes.light }, errorComponent: MermaidSource },
  dark: { config: { themeVariables: themes.dark }, errorComponent: MermaidSource },
}

export default function MermaidDiagram({ code }: { code: string }) {
  const theme = useStoreValue(() => appearance.resolvedTheme)
  useStoreValue(() => appLocale.value)
  let fence = "```"
  for (const [run] of code.matchAll(/`+/g)) if (run.length >= fence.length) fence = run + "`"
  return <div className="rw-mermaid">
    <Streamdown mode="static" data-theme={theme} plugins={plugins} controls={controls} mermaid={mermaidOptions[theme]} translations={{
      mermaidAriaLabel: translate("chat.mermaidDiagram"),
      viewFullscreen: translate("chat.mermaidOpen"),
      exitFullscreen: translate("chat.mermaidClose"),
      zoomIn: translate("chat.mermaidZoomIn"),
      zoomOut: translate("chat.mermaidZoomOut"),
      resetView: translate("chat.mermaidReset"),
    }}>{`${fence}mermaid\n${code}\n${fence}`}</Streamdown>
  </div>
}
