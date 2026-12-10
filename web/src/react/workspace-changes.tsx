import { Button, Drawer } from "@heroui/react"
import { ChevronRight, File, Folder, RefreshCw, X } from "lucide-react"
import { useEffect, useMemo, useState } from "react"
import { readWorkspaceChanges, type ChangedFile, type WorkspaceChanges } from "../rpc/read"
import { connection, errorMessage, readLocale, useStoreValue } from "./stores"

type ChangeTree = { directories: Map<string, ChangeTree>; files: ChangedFile[] }

function changeTree(files: ChangedFile[]): ChangeTree {
  const root: ChangeTree = { directories: new Map(), files: [] }
  for (const { path, status } of [...files].sort((a, b) => a.path.localeCompare(b.path))) {
    const parts = path.split("/")
    const name = parts.pop()!
    let directory = root
    for (const part of parts) {
      let child = directory.directories.get(part)
      if (!child) {
        child = { directories: new Map(), files: [] }
        directory.directories.set(part, child)
      }
      directory = child
    }
    directory.files.push({ path: name, status })
  }
  return root
}

function ChangedPaths({ tree, labels }: { tree: ChangeTree; labels: Record<ChangedFile["status"], string> }) {
  return <ul className="rw-changed-paths">
    {[...tree.directories].map(([name, child]) => <li key={`dir:${name}`}>
      <details open><summary><ChevronRight size={13} aria-hidden="true" /><Folder size={15} aria-hidden="true" /><span title={name}>{name}</span></summary>
        <ChangedPaths tree={child} labels={labels} />
      </details>
    </li>)}
    {tree.files.map(({ path, status }) => <li key={`file:${path}`} className="rw-changed-file">
      <File size={15} aria-hidden="true" /><span title={path}>{path}</span>
      <abbr data-status={status} title={labels[status]} aria-label={labels[status]}>{status === "added" ? "A" : "M"}</abbr>
    </li>)}
  </ul>
}

export function WorkspaceChangesShortcut({ sessionId, connected }: { sessionId: string; connected: boolean }) {
  const zh = useStoreValue(readLocale) === "zh-CN"
  const text = (en: string, chinese: string) => zh ? chinese : en
  const [open, setOpen] = useState(false)
  const [revision, refresh] = useState(0)
  const [result, setResult] = useState<{ data: WorkspaceChanges } | { error: string }>()
  useEffect(() => {
    if (!open || !connected) return
    let current = true
    setResult(undefined)
    void connection.client.call("session.files.changes", { sessionId }, readWorkspaceChanges).then(
      (data) => { if (current) setResult({ data }) },
      (cause: unknown) => { if (current) setResult({ error: errorMessage(cause) }) },
    )
    return () => { current = false }
  }, [sessionId, connected, open, revision])
  const data = result && "data" in result ? result.data : undefined
  const tree = useMemo(() => data?.kind === "repository" && data.files.length > 0 ? changeTree(data.files) : undefined, [data])

  return <Drawer isOpen={open} onOpenChange={setOpen}>
    <Button size="sm" variant="tertiary" className="rw-workspace-changes-trigger" isDisabled={!connected}>
      <File size={15} aria-hidden="true" /><span>{text("Files", "文件")}</span><ChevronRight size={14} aria-hidden="true" />
    </Button>
    <Drawer.Backdrop>
      <Drawer.Content placement="right">
        <Drawer.Dialog className="rw-workspace-changes-panel">
          <Drawer.Header>
            <Drawer.Heading>{text("Changed files", "变更文件")}</Drawer.Heading>
            <Button size="sm" variant="tertiary" isIconOnly aria-label={text("Refresh", "刷新")}
              isDisabled={!connected || !result} onPress={() => refresh((value) => value + 1)}><RefreshCw size={15} aria-hidden="true" /></Button>
            <Button slot="close" size="sm" variant="tertiary" isIconOnly aria-label={text("Close", "关闭")}><X size={15} aria-hidden="true" /></Button>
          </Drawer.Header>
          <Drawer.Body>
            {!connected ? <p role="status">{text("Connection lost.", "连接已断开。")}</p>
              : !result ? <p role="status">{text("Reading Git status…", "正在读取 Git 状态…")}</p>
              : "error" in result ? <p className="rw-error" role="alert">{result.error}</p>
              : data?.kind === "not_repository" ? <p role="status">{text("This workspace is not in a Git repository.", "此工作区不在 Git 仓库中。")}</p>
              : !tree ? <p role="status">{text("No modified or added files.", "没有已修改或新增的文件。")}</p>
              : <ChangedPaths tree={tree} labels={{ added: text("Added", "新增"), modified: text("Modified", "已修改") }} />}
          </Drawer.Body>
        </Drawer.Dialog>
      </Drawer.Content>
    </Drawer.Backdrop>
  </Drawer>
}
