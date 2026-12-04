# 工作流脚本实现契约

状态：设计草案。模块边界见 [workflow-script-module-design.md](workflow-script-module-design.md)，脚本化决策见 [workflow-script-only-decision.md](workflow-script-only-decision.md)。

这份文档补齐实现前必须确定的接口、格式、写入顺序、恢复规则、控制边界、下游契约和删除计划。

## 0. Revision 2 decisions

This section supersedes conflicting text later in this document. The next rewrite should merge
these decisions into the sections below.

1. **Pause terminates the script runtime.** Resume creates a new runtime and replays from the
   snapshot. Remove the runtime `Pause`/`Resume` messages and the “script blocks until
   resumed” wording.
2. **First version has no node-level retry or skip.** `control` has `pause`, `resume`, and
   `stop` only. Remove `consumed` and the retry/skip rows from the first-version contract.
3. **Stage options are configurable.** `workflow.stage` accepts optional `agent`, `model`,
   `tools`, and `skills`. They enter the activity record and the input hash. A launched stage
   is immutable; changing options requires a new run.
4. **A paused run cannot change its script.** The snapshot is immutable. Editing a script
   starts a new run.
5. **Real-time events are required.** Workflow state changes, activity changes, progress, and
   report state are exposed through the initiating Session's event channel. A status snapshot
   remains authoritative for reconnect. Events are not model context.
6. **Report delivery is owner-driven.** The terminal transaction writes `report.state=pending`
   in the same write as the terminal run state. Delivery is retried by the run owner and on
   startup, never by a status read. Only `completed` and `failed` runs report.
7. **One process owns a product directory.** The first version has no cross-process run lock.
   A second process that opens the same product directory is unsupported.
8. **Retention is permanent.** Runs and snapshots are not deleted. Paused runs do not count
   against run admission.
9. **Project enablement is per workspace.** `enabled.json` stores project names under an
   absolute workspace path; a global name list is not allowed.
10. **The first runtime is in-process asynchronous rquickjs.** A dedicated thread or child
    process is added only after a benchmark proves tokio-worker starvation or isolation need.
11. **The TypeScript package owner is removed.** It cannot host rquickjs, and keeping it would
    preserve a second steps implementation.
12. **Run records gain `cwd`, `started_by`, and `policy_cap`; activities gain `input_event_id`,
    the stage options, and `launch_reserved`, which moves the activity record to
    `dim.workflow.activity/v2`. `source` means definition source only.**
13. **Status replies need a stable cursor, `truncated`, a last event sequence, and activity
    preview caps.** The exact JSON shape is part of the next revision.
14. **`submit` uses the ordinary tool permission path.** It is a high-risk action of the
    `workflow` tool. Presets that ask will ask; `FullAccess` allows it without an extra prompt.
    There is no second approval mechanism.
15. **A tool-started run belongs to the branch that started it.** Before a stage is admitted and
    before the terminal record is written, the run checks that branch through
    `sessionPermissions.permission`. A gone branch admits no new stage, lets in-flight stages
    settle, and settles the run as `stopped` without a report; a completion, failure or pause
    that raced it is not written. A management-started run has no starting branch and instead
    records the host Session default, read through `sessionPermissions.permissionDefaults`, as
    its policy cap before any stage starts.

## 1. 固定范围

- 只支持脚本，不支持 steps、v1、v2、DSL 和静态计划。
- 第一版使用 rquickjs，运行在现有进程内异步执行；专用线程或子进程后续按基准决定。
- 第一版使用文件保存运行档案，不使用数据库，不使用单个 `runs.json`。
- 第一版使用状态快照加会话事件；状态快照是权威，事件用于实时显示。
- 第一版不支持报告对象、产物文件、嵌套工作流和运行中修改脚本。
- 已保存脚本使用 `.js` 文件，元数据写在脚本内。
- `submit` 按普通工具权限处理；完全访问模式直接允许。项目脚本默认不启用。
- 第一版不做节点级重试和跳过。
- 第一版一个产品目录只允许一个运行所有者，不使用跨进程运行锁。
- 运行档案永久保留，不按时间或数量删除；运行到达终态后删除它的阶段会话。

## 2. 脚本格式

### 2.1 文件结构

```js
export const meta = {
  "schema": "dim.workflow/script/v1",
  "name": "review-changes",
  "description": "Review changed files",
  "phases": [
    { "title": "Review" },
    { "title": "Verify" }
  ]
};

// 脚本正文
const files = args.files;
const reviews = await Promise.all(files.map((file) =>
  workflow.stage({ prompt: `Review ${file}`, label: file, phase: "Review" })
));
return { reviews };
```

### 2.2 元数据规则

- `meta` 必须是文件的第一条语句。
- `meta` 的值必须是严格 JSON 对象。
- 字符串使用双引号，不使用注释、变量、函数调用、展开和模板字符串。
- 允许省略结尾分号。
- 文件编码为 UTF-8；不写入字节顺序标记。
- 主进程提取 `export const meta =` 后的平衡括号内容，使用 JSON 解析，不执行脚本。

字段：

| 字段 | 必填 | 规则 |
| --- | --- | --- |
| `schema` | 是 | 固定为 `dim.workflow/script/v1` |
| `name` | 是 | `[a-z0-9][a-z0-9-]{0,63}` |
| `description` | 是 | 1 到 256 个字符 |
| `phases` | 否 | 最多 32 项；每项 `title` 1 到 64 个字符，`detail` 可选 1 到 256 个字符 |
| `when_to_use` | 否 | 1 到 256 个字符；只用于列表展示 |

`phases[].title` 必须唯一。`workflow.phase` 使用的标题按字符串精确匹配。

### 2.3 正文规则

- 正文是 JavaScript，不是 TypeScript。
- 顶层 `await` 可用。
- 正文必须 `return` 一个可序列化为 JSON 的值。
- 返回 `undefined` 按 `null` 处理。
- 返回函数、循环引用、非有限数字或无法序列化的值时，运行失败，错误码为 `script_result_invalid`。
- 正文不能使用 `Date`、`new Date()`、`Math.random`、`performance.now`、`setTimeout`、`setInterval`、`import`、`require`、`fetch`、`process`、文件接口、网络接口和凭据。
- 正文只能使用 `args`、`workflow.stage`、`workflow.log`、`workflow.phase`。

### 2.4 大小限制

| 项目 | 限制 |
| --- | --- |
| 脚本正文 | 256 KiB，UTF-8 |
| 参数 | 256 KiB，序列化后的 JSON |
| 最终结果 | 64 KiB，序列化后的 JSON |
| 单个阶段结果 | 32 KiB，UTF-8 |
| 日志条目 | 最多 1000 条，每条最多 512 字节 |
| 日志总量 | 256 KiB |
| 每次运行的阶段调用 | 256 次 |
| 每次运行的并发阶段 | 8 个 |
| 单次运行时长 | 24 小时 |
| 单个阶段时长 | 2 小时 |

超限返回 `limit_exceeded`，不截断后继续。

## 3. 脚本入口

### 3.1 阶段

```js
const result = await workflow.stage({
  prompt: "Review src/a.ts",
  label: "review:a",
  phase: "Review"
});
```

参数：

| 字段 | 必填 | 规则 |
| --- | --- | --- |
| `prompt` | 是 | 1 到 32 KiB |
| `label` | 否 | 1 到 128 个字符；只用于显示 |
| `phase` | 否 | 1 到 64 个字符；缺省使用当前阶段标题 |
| `agent` | 否 | 智能体标识；缺省使用运行默认值 |
| `model` | 否 | 模型标识；缺省使用运行默认值 |
| `tools` | 否 | 工具名称数组；缺省使用运行默认值 |
| `skills` | 否 | 技能名称数组；缺省使用运行默认值 |

`agent`、`model`、`tools`、`skills` 进入阶段记录和输入摘要。阶段启动后这些字段不能修改；修改后必须新开运行。

返回阶段结果文本。阶段失败时抛出错误，错误对象包含：

```text
code
message
```

错误码：

```text
stage_failed
stage_cancelled
stage_lost
starter_closed
limit_exceeded
```

脚本可以捕获错误并继续。未捕获的错误使运行失败。

调用编号在脚本调用 `workflow.stage` 的同步时刻分配，不按阶段完成顺序分配。调用编号从 0 开始。

并发由运行引擎限制。超过并发数的阶段进入等待状态，阶段调用保持未完成。

### 3.2 日志和阶段标记

```js
workflow.log("reviewing 12 files");
workflow.phase("Verify");
```

- `workflow.log` 写入一条进度说明，不参与恢复。
- `workflow.phase` 设置当前阶段标题，不参与恢复。
- 日志和阶段标记只保留在内存，通过 Session 事件通知界面，不写入运行档案。
- 运行崩溃时，之前的日志不会留在档案里，界面重新读状态即可。

### 3.3 参数

`args` 是运行开始时保存的参数对象。

参数通过 JSON 字符串传入脚本运行时，在脚本运行时内部解析。不把宿主对象直接交给脚本。

## 4. 工具接口

工具名为 `workflow`。工具只允许在交互式会话中调用。

### 4.1 动作

| 动作 | 参数 | 结果 |
| --- | --- | --- |
| `list` | 无 | 脚本列表 |
| `start` | `name`，`source?`，`params?` | 运行编号和初始状态 |
| `submit` | `script`，`args?` | 运行编号和初始状态 |
| `status` | `run_id`，`cursor?`，`limit?` | 运行摘要和阶段分页 |
| `control` | `run_id`，`action` | 控制后的运行摘要 |

`control.action`：

```text
pause
resume
stop
```

第一版不提供节点级重试和跳过。

`resume` 是 `control` 的动作，不单独提供动作。

`status.limit` 取值 1 到 50，默认 50；单页最多 50 个阶段。

### 4.2 工具返回

`content` 是模型能读到的文本。`structuredContent` 保存完整结构。

成功启动：

```text
workflow "<name>" started: <run_id>
```

成功查询：

```text
workflow "<name>": <state>
run: <run_id>
activities: <shown>/<total>
result: <preview>
```

错误：

```text
workflow: <code>
<message>
```

`invalid_definition` 的错误信息必须包含最多 10 条问题，并提示使用 `list` 查看完整问题。

### 4.3 权限

- `list`：可读。
- `start`：启动已保存脚本；使用现有工作流风险等级。
- `submit`：高风险工具动作，按当前 Permission 预设处理。完全访问模式直接允许，不额外询问。
- `status`：只能读取调用方发起的运行，或报告对象是调用方的运行。
- `control`：只能控制调用方发起的运行，或报告对象是调用方的运行。
- 其他运行返回 `run_not_found`，不暴露记录。

### 4.4 错误码

```text
invalid_definition
invalid_script
invalid_meta
invalid_args
definition_not_found
definition_disabled
run_not_found
run_not_active
control_invalid
activity_not_found
limit_exceeded
storage_error
script_failed
script_timeout
script_result_invalid
stage_failed
stage_cancelled
stage_lost
starter_closed
report_failed
service_reloading
service_unavailable
```

## 5. 管理接口

管理方法：

| 方法 | 参数 | 结果 |
| --- | --- | --- |
| `workflow.list` | `cwd` | 脚本列表 |
| `workflow.save` | `source`，`name`，`script`，`overwrite?` | 保存结果 |
| `workflow.enable` | `cwd`，`name`，`enabled`，`expected_revision?` | 启用状态 |
| `workflow.start` | `name`，`source?`，`args?`，`cwd`，`report_to?` | 运行编号 |
| `workflow.submit` | `script`，`args?`，`cwd`，`report_to?` | 运行编号 |
| `workflow.status` | `run_id?`，`session_id?`，`cursor?`，`limit?` | 运行摘要或最近运行 |
| `workflow.control` | `run_id`，`action` | 控制后的运行摘要 |

`workflow.status` 不传 `run_id` 时返回最近运行摘要，默认最多 50 条。

管理方法只由本地命令行和本地终端使用。远端客户端不获得这些方法。

### 5.1 保存脚本

`workflow.save`：

- `source` 只能是 `user` 或 `project`。
- `name` 必须与脚本元数据中的 `name` 相同。
- 写入前解析元数据、检查大小和语法。
- `user` 写入 `<产品目录>/workflow/scripts/<name>.js`。
- `project` 写入 `<工作区>/.dimcode/workflows/<name>.js`。
- 已存在时默认返回 `definition_exists`；`overwrite=true` 才替换。
- 替换使用一次完整文件写入；失败时旧文件不变。
- 不提供版本号或冲突合并。

### 5.2 启用项目脚本

`workflow.enable`：

- 只处理 `project` 脚本；用户脚本按文件存在自动启用。
- `cwd` 必须是绝对工作区路径。
- 启用前读取并解析目标脚本；无效脚本返回 `invalid_definition`，不写启用文件。
- 启用文件是 `<产品目录>/workflow/enabled.json`，格式带 `revision`：

```json
{
  "format": "dim.workflow.enabled/v1",
  "revision": 3,
  "project": {
    "/workspace/a": ["review-changes"]
  }
}
```

- `expected_revision` 存在且不匹配时返回 `conflict`。
- 文件缺失视为空配置。
- 文件损坏返回 `invalid_data`，不自动覆盖。
- 第一版只有一个进程写启用文件。

## 6. 运行和阶段数据

### 6.1 运行状态

```text
running
paused
stopping
stopped
failed
completed
```

规则：

- `running` 可以暂停、停止、完成或失败。
- `paused` 可以继续或停止。
- `stopping` 只能进入 `stopped`。
- `stopped`、`failed`、`completed` 是结束状态。
- `paused` 不是结束状态，不参与结束运行的清理。

### 6.2 阶段状态

```text
queued
running
completed
failed
cancelled
lost
```

- `queued`：已经写入记录；带 `launch_reserved` 时子会话已经创建，但运行还没有记录策略和会话身份，投递前会按原请求重新核对。
- `running`：阶段会话已经创建。
- `completed`：阶段结果已经写入。
- `failed`：阶段返回错误。
- `cancelled`：停止或取消导致阶段结束。
- `lost`：可能已经执行，但结果不确定。


### 6.3 运行记录

```json
{
  "format": "dim.workflow.run/v1",
  "run_id": "run_...",
  "name": "review-changes",
  "source": "submit",
  "started_by": "tool",
  "state": "running",
  "cwd": "/workspace",
  "caller": {
    "session_id": "...",
    "branch_id": "...",
    "call_id": "..."
  },
  "report_to": {
    "session_id": "...",
    "branch_id": "..."
  },
  "policy_cap": null,
  "snapshot": {
    "script": "script.js",
    "args": "args.json",
    "source_hash": "..."
  },
  "limits": {
    "max_activities": 256,
    "max_concurrent_stages": 8,
    "max_run_ms": 86400000,
    "max_stage_ms": 7200000,
    "max_result_bytes": 65536,
    "max_stage_output_bytes": 32768
  },
  "report": {
    "state": "none",
    "submission_id": null
  },
  "stage_sessions_cleaned": false,
  "created_at": "2026-12-02T...",
  "updated_at": "2026-12-02T...",
  "ended_at": null,
  "result_file": null,
  "error": null
}
```

`source` 只表示定义来源：`submit`、`project`、`user`。`started_by` 表示发起方式：`tool` 或 `management`。

`policy_cap` 是这个运行的有效策略上限。工具发起的运行，每个阶段启动时都带上发起分支，会话服务按该分支当时的策略封顶；运行把第一个阶段启动得到的实际策略写入 `policy_cap`，之后每个阶段在请求策略里都带上它，因此发起分支之后的策略变化只能收紧阶段，不能放宽。同一尝试的第一个阶段启动独占准入，直到 `policy_cap` 写入运行记录；并行兄弟阶段等它返回后，再按已记录的上限启动。管理方法发起的运行不带发起分支，它在创建运行时经 `sessionPermissions.permissionDefaults` 读取宿主 Session 默认值并写入 `policy_cap`，之后每个阶段都带上已记录的上限。阶段会话在启动后不可改，改权限必须新开运行。重启后的运行没有已记录的 `policy_cap` 时，第一个新建的阶段会话重新记录一次。

工具发起的运行属于发起它的分支。每个阶段准入前和写入终态运行记录前，运行经 `sessionPermissions.permission` 检查该分支是否存在且可读。分支已消失时，运行不再准入新阶段：正在运行的阶段先结束，运行以 `stopped` 结束且不报告，与它竞争完成的 `completed`、`failed` 或 `paused` 不写入。分支关闭时已经运行中的阶段仍会结束，运行在它结束后停止。检查因 Sessions 服务重载而无法读取时，短暂重试后视为未知，由下一次准入检查或终态检查再试；这不会立即中断正在运行的阶段。管理方法发起的运行没有发起分支，不受任何 Session 关闭影响。

`report.state`：

```text
none
pending
delivered
undeliverable
```

最终结果写入后，在一次 `run.json` 终端写入中同时写入结束状态、`report.state=pending` 和报告提交编号，然后投递报告。只有 `completed` 和 `failed` 运行报告；`stopped` 不报告。

### 6.4 阶段记录

```json
{
  "format": "dim.workflow.activity/v2",
  "run_id": "run_...",
  "call_index": 0,
  "attempt": 0,
  "kind": "stage",
  "label": "review:a",
  "phase": "Review",
  "agent": null,
  "model": null,
  "tools": null,
  "skills": null,
  "input_hash": "...",
  "state": "running",
  "session_id": "...",
  "submission_id": "...",
  "launch_reserved": false,
  "input_event_id": null,
  "output": null,
  "error": null,
  "created_at": "2026-12-02T...",
  "updated_at": "2026-12-02T..."
}
```

`input_hash` 只包含提示词和阶段选项，不包含标签和阶段标题。`input_event_id` 用于阶段输入撤回和恢复核对。`launch_reserved` 表示这个阶段已经有子会话、且启动请求当时没有带策略：恢复时按原样重发该请求，会话服务用同一个启动键答回已经创建的会话，而不是改用运行记录里的策略。

### 6.5 结果文件

```json
{
  "format": "dim.workflow.result/v1",
  "run_id": "run_...",
  "value": {},
  "bytes": 2
}
```

### 6.6 进度事件

日志和阶段标题只通过 Session 事件（`progress.log`、`progress.phase`）通知界面，不写运行档案，
不参与恢复。

## 7. 文件目录

```text
<产品目录>/workflow/
  enabled.json
  scripts/
    <名称>.js
  runs/
    index.json
    <运行编号>/
      run.json
      script.js
      args.json
      result.json
      activities/
        000000-00.json
        000001-00.json
```

### 7.1 运行索引

`runs/index.json` 是最近运行的有限缓存，不是运行列表：运行目录才是权威，按运行编号读取直接打开运行目录。不带运行编号的状态查询读取这个文件，不扫描全部运行目录。

```json
{
  "format": "dim.workflow.index/v1",
  "runs": [
    {
      "run_id": "run_...",
      "name": "review-changes",
      "state": "completed",
      "created_at": "...",
      "ended_at": "..."
    }
  ]
}
```

- 创建运行、暂停、继续、停止、结束时更新索引。
- 阶段变化不更新索引。
- 第一版只有一个进程写索引。
- 索引按 `created_at` 从新到旧排序，只保留最近 10000 条；插入或更新后截到上限，写入时也强制上限。
- 索引缺失或损坏时，启动时扫描一次运行目录重建。重建扫描全部运行目录，但只写回最近的上限条数；
  恢复本身遍历扫描到的全部运行，不受索引条目上限影响。
- 运行目录没有 `run.json` 时忽略，并在启动报告里列为孤立目录；不自动删除。
- 列表只显示索引摘要；进入详情时读 `run.json`，所以索引过期不会改变运行状态。带
  `session_id` 的近期运行读取按可见性打开运行记录，管理发起的运行通过 `report_to`
  关联；不带 `session_id` 的读取仍只读索引摘要。不在索引里的旧运行按编号仍可读取。
- 索引写入失败不改变运行结果；下一次启动重建。索引文件的大小由条目上限决定，不随永久运行数量增长而超出写入上限。
- 运行准入只统计 `running` 和 `stopping`；`paused` 不算。默认最多 4 个活动运行。
- 运行档案永久保留；索引只保留最近 10000 条摘要。
- 运行到达终态后删除它的阶段会话；运行记录和阶段记录永久保留，阶段记录里的 `session_id` 是历史编号，不保证仍能解析。

项目脚本：

```text
<工作区>/.dimcode/workflows/<名称>.js
```

启用配置：

```json
{
  "format": "dim.workflow.enabled/v1",
  "project": {
    "/workspace/a": ["review-changes"]
  }
}
```

## 8. 文件写入协议

### 8.1 创建运行

1. 生成运行编号。
2. 创建运行目录。
3. 写入 `script.js`。
4. 写入 `args.json`。
5. 写入 `run.json`，状态为 `running`。
6. 以上任何一步失败，删除运行目录，不返回运行编号。

### 8.2 阶段调用

1. 分配 `call_index`。
2. 生成 `submission_id = <run_id>:<call_index>:<attempt>`。
3. 写入 `activities/<call_index>-<attempt>.json`，状态为 `queued`，同时写入 `submission_id`。
4. 创建阶段会话（启动请求带上运行已记录的策略；本次尝试的第一个阶段启动没有策略可带，先不带）。
5. 第一阶段启动在写入 `policy_cap` 之前先写同一个文件的 `launch_reserved=true`，表示会话已创建且原请求没有策略。
6. 把启动得到的有效策略写入 `run.json` 的 `policy_cap`，再更新同一个文件为 `running` 并写入 `session_id`；策略或身份写失败时不投递输入，释放子会话并按 `storage_error` 结算运行。
7. 把阶段输入写入子会话并等待发布。
8. 阶段结束。
9. 更新同一个文件，写入终态、输出或错误。
10. 把结果交回脚本。

如果第 4 步失败，阶段记录保持 `queued`，运行失败；恢复时按提交编号重新核对或重新派发。

如果第 6 步的策略或身份写入失败，阶段记录保留子会话编号，运行按 `storage_error` 结束。

如果第 9 步失败，阶段记录保持 `running`，恢复时按 `session_id` 和 `submission_id` 核对。

### 8.3 运行结束

1. 写入 `result.json`。
2. 在一次 `run.json` 终端写入中写入 `state`、`ended_at`、`result_file`、`report.state = pending` 和报告提交编号。
3. 通过 `sessions.delete` 删除阶段记录中出现过的每个阶段会话。会话已经不存在算成功；删除被拒绝时保持 `stage_sessions_cleaned=false`，由启动恢复在后台重试。报告投递不依赖这一步。
4. 投递报告。
5. 投递成功后写入 `report.state = delivered`。

### 8.4 暂停和继续

暂停：

1. 更新 `run.json` 状态为 `paused`。
2. 停止创建新的阶段。
3. 终止脚本运行时。
4. 已经在运行的阶段继续到结束，结果写回阶段记录。
5. 继续时创建新的脚本运行时，从头重放脚本。

继续：

1. 更新 `run.json` 状态为 `running`。
2. 从头重放脚本。
3. 已完成的阶段按 `input_hash` 命中。
4. `queued`、`running`、`lost` 按阶段记录核对。
5. 没有记录的调用重新创建阶段。

停止：

1. 更新 `run.json` 状态为 `stopping`。
2. 取消正在运行的阶段。
3. 所有阶段结束后更新为 `stopped`。

### 8.5 输入摘要和重放

`input_hash` 使用 SHA-256，输入是规范化 JSON：

```json
{
  "prompt": "...",
  "agent": null,
  "model": null,
  "tools": null,
  "skills": null
}
```

- `tools` 和 `skills` 排序后计算。
- `label` 和 `phase` 不参与摘要；修改显示文字不会使缓存失效。
- 第一版 `attempt` 固定为 0。

继续时按 `call_index` 顺序重放：

1. `completed` 且输入摘要相同：直接返回记录结果。
2. `completed` 且输入摘要不同：从这里开始停止复用，本调用及其后全部重新执行。
3. `failed` 或 `cancelled` 且输入摘要相同：返回记录的错误。
4. `queued`、`launching`、`running`、`lost`：按提交编号和会话编号核对，不新建第二个会话。
   `queued` 记录带 `launch_reserved` 时按原来的无策略请求重发，让会话服务答回已创建的会话；
   不带 `launch_reserved` 的 `queued` 记录是第一次准入，启动请求带上运行已记录的策略。
5. 没有记录：新建阶段。

第一版没有节点级重试。同一个调用编号不会产生第二个尝试。

### 8.6 运行所有权

第一版一个产品目录只允许一个运行所有者。

- 运行、继续、停止由当前进程内的运行表管理。
- 不使用 `lock.json`，不支持两个进程同时执行同一个产品目录。
- 读取状态不需要所有权。
- 如果后续需要多进程共享产品目录，再增加跨进程租约。

### 8.7 单写者

每个运行有一个运行处理器。所有修改进入同一个消息队列：

```text
阶段完成
暂停
继续
停止
报告状态变化
```

每个运行的 `run.json` 修改都在该运行的互斥锁内完成。运行任务、控制、报告结算和恢复都使用同一把锁；阶段文件仍由运行任务写，`runs/index.json` 由索引锁串行写。查询只读文件，不直接写。

## 9. 崩溃恢复矩阵

| 崩溃位置 | 恢复处理 |
| --- | --- |
| 运行目录未创建完整 | 忽略并保留残留目录，启动时列为孤立目录，不删除 |
| 脚本副本已写，参数副本未写 | 保留残留目录，启动时列为孤立目录，不删除 |
| 参数副本已写，运行记录未写 | 保留残留目录，启动时列为孤立目录，不删除 |
| 运行记录已写，阶段记录未写 | 运行恢复为 `paused`，从头重放 |
| 阶段记录为 `queued`，没有会话编号 | 按 `submission_id` 查询阶段会话；不存在则重新派发，存在则改为 `running`。有 `launch_reserved` 时按原无策略请求重发，否则带上已记录的策略 |
| 阶段记录为 `queued`，已记录策略但会话身份未写 | 按 `launch_reserved` 重发原请求；会话服务用启动键答回同一个会话和它当时的有效策略 |
| 阶段记录为 `running`，有会话编号 | 查询阶段会话；已完成则写终态，未完成则继续等待，不存在则标记 `lost` |
| 阶段记录为终态，结果未交回脚本 | 恢复时按终态返回结果 |
| 暂停时脚本运行时已终止，阶段仍在运行 | 等待阶段结束后写终态；继续时新建运行时重放 |
| 结果文件已写，运行记录未结束 | 读取结果文件，补写结束状态和报告状态 |
| 运行记录已结束，报告未投递 | 按报告提交编号重试 |
| 运行记录已结束，阶段会话未删除 | 启动恢复在注册和报告恢复后后台删除终态运行的阶段会话；会话已不存在算成功，删除失败把 `stage_sessions_cleaned` 保持为 false 并下次重试 |
| 报告已投递，报告状态未写 | 按提交编号去重，写入已投递 |

恢复由当前产品进程接管，读取运行记录、阶段记录和结果文件。第一版不允许第二个进程共享同一个产品目录。

## 10. 运行时协议

脚本运行时使用现有进程内 rquickjs 异步执行。运行引擎和运行时之间通过异步消息通信；后续可以替换为专用线程或子进程。

主进程发给运行时的消息：

```text
Start { script, args_json }
StageResult { call_index, attempt, result }
StageError { call_index, attempt, code, message }
Stop
```

运行时发给主进程的消息：

```text
StageRequest { call_index, prompt, label, phase, agent, model, tools, skills }
Log { message }
Phase { title }
Completed { result_json }
Failed { code, message }
Interrupted
```

规则：

- `workflow.stage` 返回一个等待消息的 Promise。
- 主进程收到 `StageRequest` 后创建阶段记录和阶段会话。
- 阶段结果通过 `StageResult` 或 `StageError` 返回运行时。
- 暂停时主进程终止脚本运行时；已经发出的阶段继续到结束。
- 继续时新建脚本运行时，从头重放脚本。
- 停止时主进程取消阶段，运行时中断脚本。
- 脚本进入没有阶段调用的死循环时，运行时通过中断处理停止脚本。

## 11. 控制规则

| 动作 | 允许状态 | 条件 |
| --- | --- | --- |
| `pause` | `running` | 无 |
| `resume` | `paused` | 无 |
| `stop` | `running`、`paused` | 无 |

第一版没有节点级重试和跳过。后续增加时需要先实现持久的已消费水位，再定义可操作范围。

## 12. 下游契约

### 12.1 任务列表

任务列表显示：

```text
名称  工作流  状态  已用时间
```

进入详情后显示：

```text
运行编号
状态
阶段列表：调用编号、尝试编号、标签、阶段、状态、会话编号
阶段结果预览
日志尾部
最终结果预览
报告状态
```

操作：

```text
暂停
继续
停止
```

只显示调用方发起的运行，或报告对象是调用方的运行。

### 12.2 状态返回

`status` 返回运行摘要、阶段分页和事件序号：

```json
{
  "run": {
    "run_id": "run_...",
    "name": "review-changes",
    "state": "running",
    "cwd": "/workspace",
    "created_at": "...",
    "updated_at": "...",
    "ended_at": null,
    "event_sequence": 42,
    "report": { "state": "pending" },
    "result": { "preview": "...", "truncated": false, "bytes": 120 },
    "error": null
  },
  "activities": {
    "items": [
      {
        "call_index": 0,
        "attempt": 0,
        "label": "review:a",
        "phase": "Review",
        "state": "running",
        "session_id": "...",
        "output_preview": "...",
        "output_truncated": false,
        "error": null,
        "started_at": "...",
        "ended_at": null
      }
    ],
    "next_cursor": "0:0",
    "total": 12,
    "truncated": true
  }
}
```

规则：

- 单页最多 50 个阶段。
- 阶段结果预览最多 2 KiB，最终结果预览最多 4 KiB。
- 游标使用 `call_index:attempt`。
- `event_sequence` 是当前进程内的事件序号；重启后从 0 开始，界面重新读快照。
- 文字内容只放摘要，完整结构放 `structuredContent`。

### 12.3 命令行

命令：

```text
dimcode workflow list
dimcode workflow start NAME [PATH]
dimcode workflow history NAME
dimcode workflow add PATH
dimcode workflow set NAME PATH
dimcode workflow edit NAME
dimcode workflow enable NAME
dimcode workflow disable NAME
dimcode workflow control RUN_ID ACTION
```

- `add`、`set`、`edit` 写入 `.js` 脚本。
- `enable`、`disable` 只处理当前工作区的项目脚本。
- `control` 只接受 `pause`、`resume`、`stop`。
- `submit` 只通过智能体工具和本地管理接口提供，不提供命令行内联脚本输入。
- 服务面变化后重新生成 `npm/branch-services.d.ts`；`workflowRuns` 的声明同步更新。

### 12.4 终端面板

`/workflow` 面板显示脚本列表和运行列表。

脚本列表支持启动、查看状态和启用项目脚本。

运行详情支持暂停、继续和停止。

### 12.5 实时事件

运行状态、阶段状态、日志、阶段标题和报告状态变化后，先写运行档案，再通过发起会话的事件通知（`session.notice`，`source` 为 `workflow`）发送。

事件类型：

```text
run.changed
activity.changed
progress.log
progress.phase
report.changed
```

字段：

```text
run_id
sequence
type
at
state
call_index?
attempt?
preview?
```

通知结构：它复用 Session 连接上的 `session.notice`，不需要新订阅方法。连接到这个 Session 的客户端自动收到，`kind` 固定为 `event`，`data` 是事件本身：

```json
{
  "sessionId": "...",
  "source": "workflow",
  "kind": "event",
  "data": {
    "version": 1,
    "run_id": "run_...",
    "sequence": 42,
    "type": "activity.changed",
    "at": "...",
    "state": "running",
    "call_index": 0,
    "attempt": 0,
    "preview": "review:a"
  }
}
```

`state` 是事件所指对象的状态：`run.changed` 和 `progress.*` 是运行状态，`activity.changed` 是阶段状态，`report.changed` 是报告状态。事件发给发起这个运行的 Session；管理接口发起的运行没有发起会话时，发给报告目标会话，两者都没有时不发送。

规则：

- 事件不进入模型上下文，只供界面使用。
- 运行档案是权威状态，事件只是通知。
- 界面重新连接时先缓冲事件，再读 `status` 快照；忽略序号不高于快照的事件。
- `status` 返回最后一个事件序号。
- 事件发送失败不影响运行。

### 12.6 报告

运行结束后，把最终结果作为 Steer 输入报告给发起分支。

报告状态保存在运行记录中。投递失败时保留 `pending`，由运行所有者在后台定时重试，启动时也扫描一次；状态查询不触发投递。

重试间隔：立即、5 秒、15 秒、60 秒、5 分钟、15 分钟、30 分钟，之后每 30 分钟。投递提交编号保持不变。只有 `completed` 和 `failed` 运行报告；`stopped` 不报告。

## 13. 提示词

### 13.1 常驻说明

工具描述保持短文本，包含：

- 这是脚本工作流，不是普通子任务。
- 只有用户明确要求时才使用。
- `start` 用于已保存脚本，`submit` 用于新脚本。
- 新脚本需要审批。
- 结果以报告输入返回。
- `status` 和 `control` 用于运行管理。
- 编写新脚本前加载 `workflow-authoring` 指南。

### 13.2 作者指南

指南包含：

- 脚本格式和元数据。
- `workflow.stage`、`workflow.log`、`workflow.phase`。
- 阶段组织和并发。
- 暂停、继续、停止的边界。
- 恢复规则。
- 常见错误和反模式。

指南按需加载，不作为每次请求的常驻内容。

### 13.3 权限提示

普通预设需要询问时，审批窗口显示：

- 脚本名称和说明。
- 脚本大小。
- 阶段数量上限。
- 运行时长上限。
- 脚本正文预览。

完全访问模式不显示额外提示。

## 14. 删除 steps 的顺序

按顺序执行：

1. 删除 `definition.rs` 中的 steps、v1、v2 解析、定义校验和测试。
2. 删除 `store.rs` 中的 steps 字段、旧版本解码、`runs.json` 写入和兼容测试。
3. 删除 `engine.rs` 中的声明式阶段执行、步骤索引、步骤调度和旧结算路径。
4. 删除 `catalog.rs`、`document.rs` 中的 steps 示例、`workflow` Settings 定义读取和校验。
5. 删除 `session.rs` 和 `owner.rs` 中的 steps 参数、`retry/skip` 动作和旧 `RunRequest` 形状。
6. 删除旧的 `workflow` Settings 来源和 `WorkflowFiles` 的 `.yaml` 限定；项目脚本改为 `.js`。
7. 删除 TypeScript package owner，并从 `main.rs` 的产品选择中移除。
8. 重写 `workflow` 命令行：`add/set/edit` 写 `.js`，`enable/disable` 写 `enabled.json`，`control` 使用新动作。
9. 删除旧面板停止调用 `workflow.stop`，改用 `workflow.control`。
10. 删除旧测试、fixture、示例和文档；不要修改已冻结的兼容 fixture，工作流相关 fixture 单独替换。
11. 更新 `service-faces.md`、`workflowRuns` 形状、`npm/branch-services.d.ts` 和生成的 TypeScript 声明。
12. 新运行档案使用 `dim.workflow.run/v1`、`dim.workflow.activity/v2`、`dim.workflow.result/v1`。
13. 旧的 `runs.json`、v1/v2 定义、旧 `.yaml`、旧 `workflow` 设置和旧 steps 运行记录不读取、不迁移、不提供兼容解码器。
14. 启动时发现旧 `runs.json`、旧设置或旧 `.yaml` 时保留原文件并记录“已忽略”的提示，不把它解释成新运行。检测只做固定路径检查和一层目录列举，不递归扫描用户目录；提示写入启动日志，并出现在 `workflow.list` 的结果里。
15. 用全仓搜索确认没有代码路径读取旧格式、旧 package 或旧命令行动作。

删除 steps 和新增脚本运行不要混在一个提交里。先完成脚本运行的最小闭环，再删除旧路径。

## 15. 测试和基准

### 15.1 必须覆盖

- 元数据解析：合法、缺失、重复、非严格 JSON、超大、错误编码。
- 脚本运行时：阶段调用、并发、错误、取消、结果序列化、确定性限制。
- 文件写入：创建、阶段两次写入、结果、报告。
- 崩溃矩阵：第 9 节每一行至少一个测试。
- 控制：暂停、继续、停止，以及暂停后继续的重放。
- 工具：动作、错误码、权限、审批、分页。
- 管理接口：保存、启用、启动、提交、状态、控制。
- 下游：任务列表、命令行、面板、报告。
- 删除 steps：确认 v1/v2/steps 不再被读取。

### 15.2 性能基准

固定场景：

```text
每次运行 256 个阶段
并发 8 个阶段
每个阶段结果 8 KiB
每次运行日志 1000 条
```

测量：

- 创建运行耗时。
- 阶段等待、运行、完成三次文件写入的耗时。
- 256 个阶段的总耗时。
- 状态查询读取一个运行目录的耗时。
- 1 秒轮询一次状态时的 CPU 和磁盘占用。
- 在普通 SSD、机械硬盘、网络目录上的差异。

暂停条件：

- 单次阶段写入经常超过 50 毫秒。
- 256 个阶段给运行增加超过 5 秒。
- 状态查询超过 100 毫秒。
- 运行数量增长后目录扫描明显影响查询。

暂停后改用数据库，不继续增加文件数量。

## 16. 未决事项

已经确定、不再作为未决项：

- 阶段可以设置智能体、模型、工具和技能；启动后不能改。
- 暂停中的运行不能改脚本；改脚本新开运行。
- 需要实时事件；通过会话事件加状态快照。
- 第一版单进程运行，不做跨进程锁。
- 运行档案永久保留；阶段会话在运行终端后删除。
- `runs/index.json` 是最近运行的有限缓存。
- 报告由运行所有者按退避策略重试。

仍然需要写清楚：

1. 阶段选项中的智能体、模型、工具和技能如何校验、限制和继承。
2. 事件在客户端侧的缓冲和按序号丢弃，以及重连后先读快照的顺序。
3. 旧数据删除按哪些提交拆分，以及工作流 fixture 的替换范围。
4. 文件写入基准结果，决定是否维持文件方案。
5. `runs/index.json` 的损坏报告和重建耗时上限。
