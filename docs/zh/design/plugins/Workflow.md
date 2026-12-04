# Workflow

状态：脚本化设计。本文替代 steps、`dim.workflow/v1` 和 `dim.workflow/v2` 设计。实现细节见
[Workflow 脚本实现契约](../../../design/research/workflow-script-implementation-contract.md)。

## 1. 范围

- 以智能体为主要作者。
- 一个工作流是一段 JavaScript 脚本。
- 已保存脚本是带严格 JSON 元数据的 `.js` 文件。
- 不支持 steps、DSL、v1/v2 兼容读取和迁移。
- 第一版支持阶段调用、进度标记、暂停、继续、停止和最终报告。不支持节点级重试、跳过、
  产物、留白、嵌套工作流和运行中修改脚本。

## 2. 所有者

`dim-workflow` 拥有脚本目录、脚本快照、运行、阶段和报告。

进程所有者提供 `workflowRuns`、管理方法、运行档案和阶段会话服务，并通过进程技能目录提供
编写指南。会话部件提供 `workflow` 工具。脚本、快照和运行记录是所有者自己在产品目录下的文件，
不使用跨语言文件绑定。

阶段是由运行创建的非交互会话。阶段不能启动另一个工作流。

## 3. 模块

| 模块 | 责任 |
| --- | --- |
| 脚本管理 | 提交、保存、选择、启用脚本，并在运行前复制为运行专用快照 |
| 运行 | 执行脚本、创建阶段、等待阶段结果、形成最终结果 |
| 运行档案 | 持久记录运行和阶段状态，提供查询、事件、暂停、继续、停止 |

运行档案是唯一状态来源。查询不写状态。控制请求由运行的单一写入者处理。

## 4. 脚本定义

```js
export const meta = {
  "schema": "dim.workflow/script/v1",
  "name": "review-changes",
  "description": "Review changed files",
  "phases": [{ "title": "Review" }]
};

const result = await workflow.stage({
  prompt: "Review src/a.ts",
  label: "review:a",
  phase: "Review"
});
return { result };
```

`meta` 必须是第一条语句，且必须是严格 JSON。主进程只提取并解析，不执行脚本。

阶段可以设置 `agent`、`model`、`tools` 和 `skills`。这些字段进入阶段记录和输入摘要。
阶段启动后不能修改；修改必须新开运行。

脚本只能使用 `args`、`workflow.stage`、`workflow.log` 和 `workflow.phase`。脚本没有文件、
网络、进程、环境变量、定时器、时钟和随机源。

已保存脚本：

```text
<工作区>/.dimcode/workflows/<名称>.js
<产品目录>/workflow/scripts/<名称>.js
```

项目脚本默认不启用。启用状态按工作区保存在
`<产品目录>/workflow/enabled.json`。

## 5. 运行和阶段

运行状态：

```text
running | paused | stopping | stopped | failed | completed
```

阶段状态：

```text
queued | running | completed | failed | cancelled | lost
```

运行拥有不可变的 `script.js` 和 `args.json` 快照。阶段由 `(call_index, attempt)` 标识；
`call_index` 在脚本调用 `workflow.stage` 时、派发前分配。

**策略。** 阶段会话按运行记录的策略运行。工具发起的运行，每个阶段都把发起分支作为启动方，
会话服务因此按该分支当时的策略封顶；第一次启动把生效策略写入 `run.json`，之后每个阶段都
带上同一启动方和已记录的策略，所以发起分支之后的变化只能收紧阶段，不能放宽。同一尝试的
第一次启动独占准入，直到策略和子会话身份写入记录：并行兄弟阶段等它返回，它的输入也只在
策略上限和 `running` 记录写入后才投递。运行还没有策略上限时创建的会话会在阶段记录上留下
`launch_reserved`，恢复时按原来的无策略请求重发，会话服务答回同一个会话；不带该标记的
`queued` 阶段是第一次准入，带上已记录的策略。管理方法发起的运行不带启动方：它在创建运行时
经 `sessionPermissions.permissionDefaults` 读取宿主 Session 默认值，在任何阶段启动前写入
运行的策略上限，之后每个阶段都带上已记录的策略。

**生命周期。** 工具发起的运行属于发起它的分支。每个阶段准入前和写入终态运行记录前，运行都
经 `sessionPermissions.permission` 检查该分支。Session 或分支已不存在时，不再准入新阶段：
正在运行的阶段先结束，运行以 `stopped` 结束且不报告，与它竞争完成的 `completed`、`failed`
或 `paused` 不会被写入。恢复的阶段如果已有记录的子 Session，会先释放它而不是重新准入，使没有
阶段 Session 留在指向它的记录之外。分支关闭时已经运行中的阶段仍会结束，运行在它结束后停止。因为
Sessions 服务正在重载而无法读取的检查会短暂重试，之后视为未知，由下一次检查或终态检查再试。
这种有界检查取代 A17 的启动方生命周期；所有者决定记录在 [#2510](https://github.com/arcships/dim/issues/2510)
和 [PR #2513](https://github.com/arcships/dim/pull/2513)。
管理方法发起的运行没有启动方，不受任何 Session 关闭影响。

暂停终止脚本运行时并停止派发新阶段。已经在运行的阶段继续到结束。继续时新建运行时，从头
重放脚本；已完成且输入相同的阶段直接返回记录结果。停止取消正在运行的阶段并结束运行。

第一版没有节点级重试和跳过。已经完成并返回脚本的结果不能回退。

**保留。** 运行记录及其阶段记录永久保留。阶段会话不保留：运行进入终态（`stopped`、`failed`
或 `completed`）后，运行所有者通过 `sessions.delete` 删除阶段记录中出现过的每个会话，不依赖报告
投递。已经不存在的会话也算成功，所以重复删除无害；被拒绝的删除只记日志并保留编号。阶段记录把
`session_id` 作为历史保留，该编号不保证仍能解析。

运行的任务在终态写入之后清理。终态运行记录的阶段会话全部确认删除后，`run.json` 写入清理标记。
启动恢复跳过已标记的运行，返回未标记的终态运行，所有者等管理方法和待发报告可用后，在自己的后台
任务中清理：被拒绝或无法确认的删除不写标记，下一次启动重试；报告投递不等待清理。非终态运行保留
其阶段。上文的启动方生命周期有界检查取代 A17 的启动方生命周期，这里的终态清理新增清理步骤；
两项所有者决定记录在
[#2510](https://github.com/arcships/dim/issues/2510) 和 [PR #2513](https://github.com/arcships/dim/pull/2513)。

`runs/index.json` 是最近运行的有限缓存，不是运行列表。运行目录才是权威：带运行编号的状态读取
直接打开运行目录，因此即使某次运行已移出缓存仍可读取，启动恢复也会扫描全部运行目录。

## 6. 流程

### 提交或启动

1. 读取脚本或解析已保存脚本。
2. 解析元数据和参数。
3. 把 `script.js` 和 `args.json` 写入运行目录。
4. 写入 `run.json`，状态为 `running`。
5. 返回运行编号。结果以报告输入返回。

### 阶段

1. 分配 `call_index`。
2. 写入阶段记录，状态为 `queued`，带稳定提交编号。
3. 创建或接入阶段会话。
4. 记录启动保留标记（运行还没有策略上限时创建的会话）和生效策略到 `run.json`。
5. 写入 `running`，带会话编号。
6. 把输入写入阶段会话。
7. 写入阶段终态。
8. 把结果或错误返回脚本。

策略或身份写入失败时，不写入输入，释放子会话并以 `storage_error` 结算运行。发布无法确认的
投递把阶段记为 `lost` 并保留会话编号，恢复时按提交编号核对，而不是回放一个失败。

### 报告

终端写入同时保存结果、运行终态和 `report.state=pending`。运行所有者在后台定时重试，启动时
也扫描一次。状态查询不触发投递。只有 `completed` 和 `failed` 运行报告。报告投递不依赖阶段
会话：报告指向运行，阶段从运行档案读取。

## 7. 接口

`workflow` 工具有 `list`、`start`、`submit`、`status` 和 `control`。

`control` 有 `pause`、`resume` 和 `stop`。

管理方法：

```text
workflow.list
workflow.save
workflow.enable
workflow.start
workflow.submit
workflow.status
workflow.control
```

管理请求是 JSON-RPC 调用，`params` 是下表的字段；回复是下表的数据对象。
`workflow.control` 是脚本化 API 的发现信号：新客户端检查这个方法，不再依赖已删除的
`workflow.stop`。

| 方法 | 请求 | 回复 |
| --- | --- | --- |
| `workflow.list` | `{cwd}` | `{scripts, invalid, ignored}` |
| `workflow.save` | `{source, name, script, overwrite?, cwd?}` | 保存后的脚本摘要 |
| `workflow.enable` | `{cwd, name, enabled, expected_revision?}` | 启用状态 |
| `workflow.start` | `{name, source?, args?, cwd, report_to?}` | `{run_id, state}` |
| `workflow.submit` | `{script, args?, cwd, report_to?}` | `{run_id, state}` |
| `workflow.status` | `{run_id?, session_id?, cursor?, limit?}` | `{run, activities}` 或 `{runs, total, truncated}` |
| `workflow.control` | `{run_id, action}` | 运行摘要 |

`workflow.list` 返回脚本条目，不返回 steps 定义。`workflow.status` 带 `run_id` 时返回一个
运行摘要和分页阶段；不带 `run_id` 时返回近期运行。`workflow.start` 和 `workflow.submit` 使用
`args`，不是 `params`。`workflow.save` 使用 `name` 和 `script`，不是 `document`。停止是
`workflow.control {action: "stop"}`。

`submit` 是普通高风险工具动作。需要询问的权限预设会询问；完全访问模式直接允许。

`list` 列出已保存脚本，并在不打开文件的前提下报告本版本保留的旧数据：旧
`workflow/runs.json`、旧 `workflow.json` 设置文档和旧 `.yaml` 项目脚本。检测只检查固定路径
和列举一层目录，不递归。每项只记录一次日志，并出现在 `list` 结果里。

状态返回运行摘要、分页阶段，以及在读取摘要状态之前捕获的事件序号，因此快照不会用更新的
序号标记更旧的状态。不带运行编号的状态读取列出近期运行：请求指定
会话时返回该会话可见的运行，使断线重连后仍能找到报告给该会话的管理启动运行；不指定会话时
只读最近运行缓存。运行档案是权威状态。会话事件
（`run.changed`、`activity.changed`、`progress.log`、`progress.phase`、`report.changed`）
只供界面显示，不进入模型上下文。启动恢复会重建已恢复暂停运行和待发报告的事件目标，
使它们的下一次变化仍会通知。界面重连时先读状态快照，再接收高于快照序号的事件。

## 8. 安全

- 脚本不是安全边界，也没有直接宿主能力。
- 阶段会话使用自己的权限策略。
- 项目脚本需要显式启用。
- 阶段不能启动工作流或另一个智能体。
- 运行档案位于产品目录下的私有文件。

## 9. 提示词

常驻工具说明保持简短：路由、显式 opt-in、动作、启动与提交的区别、结果报告和状态/控制。

按需加载 `workflow-authoring` 指南，内容包含脚本元数据、阶段选项、并发、暂停/继续、恢复
和反模式。

## 10. 规则检查

| 规则 | 回答 |
| --- | --- |
| 能力与作用域 | 进程所有者拥有运行；会话部件拥有工具；阶段是会话作用域操作 |
| 事实与事件 | 运行、阶段、报告变化先持久化，再发会话事件；事件只供界面，不进入模型上下文 |
| 输入与上下文 | 脚本参数经运行快照进入；阶段输入经会话输入边界进入 |
| 状态所有权 | `dim-workflow` 拥有运行档案状态；子会话拥有自己的状态 |
| 包依赖 | `dim-workflow` 使用现有插件文件和会话服务；`xtask check` 检查边界 |
| 测试 | 脚本解析、运行时、文件恢复、控制、状态、事件和工具流程都需要测试 |
| 设计顺序 | 编码前先读本文和实现契约 |
| 结算 | 已接受阶段工作结算后才进入运行终态；报告重试不重跑脚本 |
| 发布 | 运行和阶段写入提交后才发事件；读取不修复、不重写记录 |
| 信任 | 插件不被沙箱隔离；脚本执行没有宿主能力，阶段会话携带自己的策略 |

## 11. 提给机制所有者的需求

- **会话**：在所属 Session 连接上以 `workflow.event` 通知暴露工作流运行、阶段、进度和报告
  变化，带每运行序号和重连用状态快照。
- **权限**：把 `submit` 当作普通高风险工具动作，不新增单独审批路径。
- **插件文件**：保留运行快照、阶段、结果和索引所需的原子整文件替换和目录创建。
- **会话**：阶段会话保持非交互，提供取消和结算事实，并保持 `delete` 幂等，使终态运行可以删除它创建的会话。
- **服务面**：更新 `workflowRuns` 和生成的 TypeScript 声明。

## 12. 验收

- 脚本可以提交、运行一个或多个阶段并报告结果。
- 暂停的运行通过重放快照继续，已完成阶段复用结果。
- 停止的运行结算，不重跑脚本。
- 运行档案协议的每个崩溃点都有恢复测试。
- 状态和事件显示一致的运行、阶段状态。
- 没有任何代码路径读取 steps、v1/v2 定义或旧 `runs.json`。
