import { parsePatchFiles } from "@pierre/diffs"
import { FileDiff } from "@pierre/diffs/react"
import { useMemo } from "react"
import { appearance, useStoreValue } from "./stores"

export default function ToolDiff({ patch }: { patch: string }) {
  const themeType = useStoreValue(() => appearance.resolvedTheme)
  const files = useMemo(() => {
    try { return parsePatchFiles(patch).flatMap((entry) => entry.files) }
    catch { return [] }
  }, [patch])

  if (files.length === 0) return <pre>{patch}</pre>
  return <div className="rw-diff">
    {files.map((file, index) => <FileDiff key={`${file.name}:${index}`} fileDiff={file}
      disableWorkerPool options={{ themeType, preferredHighlighter: "shiki-js", diffStyle: "unified", overflow: "scroll" }} />)}
  </div>
}
