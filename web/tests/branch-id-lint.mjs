import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { dirname, join } from "node:path"
import test from "node:test"
import { fileURLToPath } from "node:url"

const oxlint = fileURLToPath(new URL("../node_modules/oxlint/bin/oxlint", import.meta.url))
const config = fileURLToPath(new URL("../oxlint.config.json", import.meta.url))

test("Web branch ID lint rejects only the bare literals", (t) => {
  const root = mkdtempSync(join(tmpdir(), "dim-branch-id-"))
  t.after(() => rmSync(root, { recursive: true, force: true }))

  const fixtures = {
    "src/string.ts": 'export const branch = "main"',
    "src/backtick.ts": "export const branch = `main`",
    "src/interpolated.ts": "export const branch = (id: string) => `main-${id}`",
    "src/rpc/protocol.ts": 'export const ROOT_BRANCH_ID = "main"; export const DEFAULT_BRANCH_ID = "main"',
    "src/i18n/en.ts": 'export default { "lines.main": "main" }',
  }
  for (const [file, source] of Object.entries(fixtures)) {
    const path = join(root, file)
    mkdirSync(dirname(path), { recursive: true })
    writeFileSync(path, source)
  }

  const { error, status, stdout, stderr } = spawnSync(
    process.execPath, [oxlint, "--config", config, "--format", "json", "src"],
    { cwd: root, encoding: "utf8" },
  )
  if (error) throw error
  assert.equal(status, 1, stderr || stdout)
  const report = JSON.parse(stdout)
  assert.equal(report.number_of_files, Object.keys(fixtures).length)
  assert.deepEqual(
    report.diagnostics.map(({ filename, code, severity }) => [filename.replaceAll("\\", "/"), code, severity]).sort(),
    [
      ["src/backtick.ts", "dim(no-literal-main)", "error"],
      ["src/string.ts", "dim(no-literal-main)", "error"],
    ],
  )
})
