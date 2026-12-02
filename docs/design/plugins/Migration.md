# Migration plugin

Migration 将旧版 CLI／Desktop 数据转换成原生格式。**在线合同（[#2454](https://github.com/arcships/dim/issues/2454)，待评审）**：原生 daemon 启动时加载 process 插件，Migration 负责来源、转换、提醒、任务和重试，各目标所有者负责发布数据及回执。CLI 与经过认证的本机 Web 经 `managementMethods` 操作同一个任务。关闭客户端后任务继续，daemon 关闭或插件卸载时才结算并卸载。首次提醒不自动开始导入。

**现行离线绑定**按命令临时加载 Migration，由它独占写目标，结束后卸载。下文明示“现行”的条款用于解释已发布命令和已有数据；在线实现须切换写入所有者。两者共用以下 v2 来源、字段映射、历史与续聊语义。

规则见[设计规则](../../architecture/rust-agent/principles.md)、[插件契约](../plugin-contract.md)、[rutis 用法](../rutis-usage.md)、[ADR 002](../../adr/002-plugin-scope.md)。交付与验证见[实施计划](../../plan/analysis/legacy-migration.md)，当前格式绑定见 [Migration README](../../../crates/dim-migration/README.md)。

## 输入、输出与生命周期

宿主提供产品 home、原生存储的相对目录和客户端支持的主题标识；请求提供已解析的旧 home、停止写入的确认，以及可选的重试任务。插件不猜测发行渠道或 Desktop 的 storage-root。CLI 的 Global／CN 路由与命令交互由[命令合同](../cli-commands.md#migration-interaction)定义。

现行命令对调用者的结果如下。在线命令的等待、输出及退出码见[命令合同](../cli-commands.md#migration-interaction)。

- `inspect` 返回数据库清单、对象数和可诊断的来源问题。
- `run`、`retry` 返回任务及逐对象结果，运行时提供进度订阅。
- `list`、`show`、`cancel` 读取任务或请求停止，不依赖常驻插件或业务守护进程。
- 结果区分导入、已导入、已删除、冲突、暂缓、不支持和失败；列出被保留的未映射字段。进度和报告不包含凭据或会话正文。

旧版 CLI 和 Desktop 须由用户退出，并在整个任务期间保持关闭，数据库快照之外还要读取 JSON、附件与产物。Migration 不向旧进程发信号。现行 `run/retry` 还会请求新版 daemon 退出、自己取得目标库排他锁。在线合同下，新版始终可以聊天：原生 `sqliteStorage` 从启动到关闭持有 `.sqlite.lock`，管理所有目标库连接、事务和关闭。Migration 不调用 `Native::open`、不另开目标 SQLite 连接，也不在服务不可用时回落到离线写入。

## 来源边界

来源限定旧仓库 `389f80731effbcd7694541eda934fd5dc2f39c9f` 的 CLI／Desktop 数据。源码路径不是数据 home。主要依据是旧仓库的 `packages/agent/src/types/storage.ts`、SQLite 存储、OAuth store、Provider 及内置插件持久化实现。

插件复制源数据库及已提交 WAL 到私有快照，只通过 SQLite 打开快照，不创建源 SHM 或改写来源。现行 `copy_snapshot` 把整个文件读入内存。在线路径须用固定缓冲分块读取、写入并校验长度与 EOF，检查来源文件身份、大小和修改时间在整组复制前后一致，有变动则丢弃整组快照并要求重新确认。私有目录完成后才打开快照，取消或崩溃遗留由下次取得快照租约的所有者清理。JSON、附件、产物从授权来源根读取，拒绝符号链接和越界路径。快照在操作结算时删除。开发验证只使用一次性旧库与隔离目标。

## 数据映射

| 来源 | Migration 的转换与目标行为 |
| --- | --- |
| `providers`、`provider_selections` | 经 Provider 的冻结映射转换静态连接、凭据、模型来源、覆盖、偏好、启用状态和作用域选择，不自带转换器。保留已配置目标；无原生对应物的字段逐项报告为省略，其他不可转换项报告并保留来源 |
| OAuth `auth.json` | 导入兼容的 Dim、Codex、Grok 登录记录，验证结构、版本及已有账号状态摘要。保留目标账号和其他所有者字段；凭据继续遵守正常客户端的有效期与恢复逻辑 |
| `mcp.json`、MCP OAuth | 逐条转换受支持的服务设置：可解析的条目按旧文件原值导入，不能解析的条目保留在旧 home，并以 `mcpServers.<id>` 记为不支持，不写入原生存储；OAuth 与目标服务 URL、资源、客户端注册和作用域绑定，保留已有凭据；不从历史工具结果推导登录或授权 |
| CLI 与 Desktop 设置 | 有等价语义的共享项先选旧 Desktop 值，再与目标比较。只补未配置项；`false`、空值与显式清除均保留。CLI 的 `showAcpSessions` 按布尔值补入 |
| Skills、Web、exec shell | 保留兼容设置及启用／禁用状态。共享 Skills 来源复用路径；不明确的 ID、未支持的 Web adapter 与设置保留来源，不选择替代实现 |
| 长期命令权限 | 仅转换等价的 allow／deny 规则；原规则优先级无法表达时保留相关组，不近似放宽权限。单次审批保持历史资料 |
| `sessions`、`session_states`、`messages`、`compaction_states` | 创建完整的原生会话、历史、模型引用和有效上下文；身份、可见性与回执原子发布。当前 Provider／模型不可用不阻止历史导入 |
| 附件与 Session blobs | 校验内容、复制为会话拥有的不可变文件、重映射引用；历史档案保留附件、blob 元数据和新路径，删除和 fork 遵循正常会话文件规则 |
| 队列、后台任务、Workflow 运行、调度执行、权限与用量记录 | 保留历史结果和可用产物，链接为可读的会话档案；不恢复运行、队列投递、PID、审批或新版用量测量 |
| 调度配置 | 转换有精确日历等价的 RRULE、模式、模型与已导入的绑定会话，保留启用／禁用状态；不恢复旧执行记录。不能等价表达的规则保留来源 |
| 已归档会话 | 当前客户端没有归档能力时整条暂缓，不显示为普通会话 |
| 加密远端压缩会话 | 当前格式不能保留其续聊状态时整条暂缓，保留旧库；不改用全部原文或占位摘要，也不修改其他模块增加专用受阻状态 |
| 未实现功能、未知插件私有状态与文件回退 | 保留旧数据并报告，功能具备后差量导入；不为迁移补建业务功能 |

图片附件在消息与有效上下文的原生记录预算内保留内联表示；超过预算时保留完整的会话文件和消息内路径引用，并在结果中列出省略的内联图片，不因可独立保存的附件拒绝整条会话。原文自身超过记录上限时仍在发布前失败，不截断正文。

Provider 与 Provider 选择由 Provider 的转换生成：Migration 从快照读出旧行，连同既有目标记录和捆绑目录交给该转换，接收原生记录与省略字段或拒绝原因，并保留自己的快照、回执、账本和报告。不复制路由、可选择性或字段映射逻辑。

设置、账号、调度和 Provider 的来源不兼容不能覆盖合法目标，也不能影响独立对象。来源损坏、目标不可写等公共故障使任务失败。错误结果保留源数据和已完成对象。

## Session 的历史与续聊状态

导入的 Session 以当前 App Server 协议 v4 记录 owner 版本。v1–v3 连接不能附着或列出这些导入 Session；这是当前 CLI/Web 的投影，不是旧客户端的兼容目标。


旧消息没有当前 Timeline，Migration 记录一次明确的导入操作，并将保存的消息内容转换为现有原生历史记录。来源标记、原消息 ID 和来源时间可追溯。导入不产生历史模型请求、工具派发、审批决定或用量测量，也不执行旧工具。

会话目录分类遵循 [Session 分类](../appserver/session-classification.md)。旧设置的 `agentProfile: "reviewer"`、布尔值为真的 `__approvalReviewer`、`__subagentOrigin`、`__workflowAgentOrigin`、非空 `parentSessionId`，以及指向会话的 `subagent` 关系，标为 `internal`。父 ID 优先取设置，其次取唯一的 `subagent` 来源。没有内部来源时，显式的 `__sessionSource: "acp"` 标为 `acp`。缺少显式来源的旧记录须同时具有 ACP 的两个数组 `additionalDirectories` 和 `mcpServers`，且无指向该会话的关系，才沿用旧版 ACP 判定。其余来源保持 `unknown`。

会话来源在首次写入目标库时确定。使用旧版导入器写入 Alpha 目标库的会话需重置目标库，再从原 v2 来源重新导入以获得分类。

会话阶段结束时，用本次已导入或匹配已有回执的目标 ID 补齐父关系。父会话缺失、已删除、暂缓或导入失败时保留内部分类，后续重试可补齐关系。已有父关系保留，自引用和闭环不写入。关系补写只改变目录元数据，历史会话的协作角色和权限由普通导入规则确定。

完整历史与模型有效上下文分别保存。界面通过正常历史投影逐条查看旧消息；模型使用旧版有效摘要及未压缩后缀，保留 `user`、`assistant`、`tool_result` 角色与工具配对。回退边界、私有输入、重试展示和压缩边界在来源解析时确定，不能让展示需要扩大续聊上下文。

有效上下文通过既有持久化上下文替换记录保存，并包含说明来源的最终内容。此转换是导入时的确定性操作，不请求模型重新压缩。历史内容、保留上下文和来源标记一起提交，重开后普通上下文逻辑直接读取。

```text
Imported legacy Session
  User       original message          [source time]
  Assistant  original reply            [source time]
  Tool       historical result         [source time]
  Import     source + metadata archive [import time]
             effective summary + suffix retained

  User       new request               [native time]
  Assistant  normal continuation       [native time]
```

原生上下文不能表达的材料不会作为文本摘要写入。加密远端压缩和不完整角色／工具配对整条暂缓，直到存在兼容转换；暂缓项没有导入完成回执。

## 原生格式与提交

现行离线适配器维护原生持久化格式的转换，复用正常存储初始化和格式校验，持有与守护进程相同的排他租约，关闭数据库后释放租约。格式不兼容时保留目标并失败，不降低版本、删库或改造消费者。

会话文件先在不可见的会话发布之前写入；历史、目录、归属、文件所有权和导入回执在同一原生事务提交。失败时不发布半个会话，清理本次未被会话拥有的文件。其他原生文档与对应回执在同一事务保存；需要文件替换的设置保留写入意图，不能确认的中断结果作为冲突保留，避免恢复用户已清除的值。

现行回执包括 `migration/session/<digest>`、`migration/settings/<source>`、`migration/schedule/<digest>` 等既有文档键，Provider 的字段覆盖记录及账号文件的 `migration:{id}` 标记。在线提交仍识别这些键与覆盖范围，由目标所有者在自己的写入边界保存和核对。删除普通会话、Provider 或调度不删除回执。已导入身份的已删除目标不会因重试而复活；已覆盖字段改变时保留目标；尚未支持的字段和暂缓对象没有完成标记，后续可以补导。

`Deleted` 表示导入身份已处理且目标被用户删除，属于正常完成的核对结果，与 `AlreadyImported` 一样不使任务变成部分完成。它不表示本次新增对象；任务结果仍逐项列出该状态。

## 已有任务与恢复

任务在产品 home 的 Migration 私有目录保存状态与逐对象结果。运行租约区分正在运行与进程中断；无租约的未结算任务报告为中断。重试生成关联旧任务的新任务，重新读取来源并核对原生回执，不只依赖上一次终端报告。

任务目录创建后尚未写入状态与结果的中断可以忽略；已有结果但缺失任务状态是完整性错误，不能伪装成空任务。一次只接受一个目标库的写入者；两个发行渠道的任务相互独立。取消与插件卸载等待已接受工作结算，不回滚已完成对象。

来源快照使用独占租约。下一次扫描或导入先取得该租约并删除中断遗留的快照，再创建自己的副本；活动扫描的快照不会被其他调用清理。

## 终端展示

显式 `migration run/retry` 复用 Migration 的终端进度和摘要。在线命令读取同一任务快照并等待结束；首页的后台任务只占底部一行。

交互终端使用独立屏幕原地刷新，退出时恢复屏幕和光标，再显示简短摘要与查看完整报告的命令。固定区域显示来源、目标、当前步骤、该步骤的计数和最近 8 条已落盘结果，最新结果在下方。日志只含对象身份、状态与固定诊断，不显示会话正文和凭据。详情保留在账本中，绘制不重新读取完整报告。

```text
Dim / Migration                              RUNNING
Source  ~/.dim/v2
Target  ~/.dim

Step 5/7  Import sessions
Sessions 147/2746  [##----------------------]  5.4%

Recent results (8)
  Imported          s_...
  Already imported  s_...
  Deferred          s_...  Archived session
  ...

Elapsed 02:14     Ctrl+C: stop after accepted writes settle
```

步骤顺序为扫描、Provider、设置、账号、Session、调度和清单核对。百分比仅表示当前步骤；总数未知时显示活动指示，不估算整体百分比或 ETA。结果持久化后才进入最多 8 条的进度快照；绘制频率不超过每秒 10 次，快照合并不丢失最新的日志窗口。切步骤时清除上一阶段的计数。

终端不足 80 列或 24 行时显示最近 5 条；小于 40 列或 20 行的窗口使用紧凑进度。长文本按显示宽度截断，移除终端控制字符。Ctrl+C 后显示正在停止，等待已接受写入结算，再退出并恢复终端；错误与卸载也恢复终端。

`--json` 不显示进度，保留完整 JSON。管道或非交互环境保留 JSON 输出，仅在未指定 `--json` 时向 stderr 输出步骤切换，避免逐对象刷屏。交互导入结束只显示摘要；`show` 继续提供完整持久化结果。

## 在线任务合同（提案）

### 装配与来源

原生产品宿主用已有 `AgentBuilder::optional_plugin` 在构造 daemon 时装入 Migration。行的 `apply` 注册 `managementMethods` 的 `migration` 命名空间及清理，`processActivity.activated()` 后才接单。无原生库的 profile 不提供此功能。Migration 使用 `fileStorage` 的 `fsHost` 数据面读取受限来源与私有账本，通过 `store`、`sessionFiles` 与下述配置所有者提交。可选业务所有者缺席时该类对象暂缓，其他对象继续；聊天和 Session 装配不依赖 Migration。产品装配持有 crate 依赖，App Server 不反向依赖 `dim-migration`。

宿主按构建渠道和**所连接的目标 home** 解析配对，CLI 和本机 Web 首页都使用该配对。`pairId` 是稳定、不含路径的标识，由目标和来源的规范根及数据库名确定；库内容更新沿用此配对。只探测已知文件是否存在，不打开 SQLite、不扫描正文，首页可先显示。总数由确认后的快照后台统计。已有账本即使来源移走也可查看。解析显式路径时先做现有根、布局、重叠与符号链接检查，默认目标包含 `v2` 子目录是受支持的布局。所有路径由宿主提供显示值。

| 入口与目标 | 首页发现和可操作范围 |
| --- | --- |
| 非 Alpha / CN 目标 `~/.dimcode` | `~/.dimcode/v2/dimcode.sqlite` |
| 非 Alpha / Global 目标 `~/.dim` | `~/.dim/v2/dimglobal.sqlite` |
| Alpha `dima` / `~/.dimcode-alpha` | `~/.dimcode/v2/dimcode.sqlite`；与非 Alpha 的 CN 配对分别保存提醒和任务 |
| 显式隔离 home `T`（含开发环境指定的产品 home） | 只检查 `T/v2`，其中须恰有一个 `dimcode.sqlite` 或 `dimglobal.sqlite`。不扫描其他 home |

即使 CN 和 Global 旧库都存在，连接某一目标的首页和迁移页也只可选择表中与该目标匹配的来源。nightly 的迁移命令继续要求显式 `--home T`。显式 `--home T` 的命令默认读取 `T/v2`，即使目录名与发行版相同也不推断另一来源。本机 socket 的命令可用 `--source` 指定经校验的自定义来源；Web 只使用宿主已经识别的配对。

`later` 在目标 `migration/` 私有目录按 `pairId` 原子保存。`defer/start` 同用受理临界区。先显示活动任务，其次显示已受理任务的状态和操作，再应用 `later` 选择，最后才提示首次导入。两端都可从迁移页主动开始已延后的配对。

旧 `migration/tasks/<id>` 格式 1 按账本的 `sourceHome` 和其所在目标归组。优先显示重试链末端。旧记录没有受理顺序时按状态文件修改时间、再按 ID 展示，其余记录仍可查。完成的任务显示报告，部分完成、失败、中断或取消的任务可查看并重试。

### 客户端协议

以下为拟新增的异步 `migration.*` 管理方法，字段为协议数据，目标由连接固定。`requestId` 是客户端为一次开始意图生成并在传输重试时复用的 UUID。`source` 是普通交互传入的 `{pairId}`，只有本机 socket 命令可传 `{path}`。Migration 从 [Rpc 提供的可信入口](../appserver/management-methods.md#dispatch-and-lifecycle) 确定范围。本机 socket 可以访问本目标的全部任务；本机 Web 只可访问宿主识别的配对。Migration 先按此范围列举任务、校验配对、任务 ID 和游标，再读取报告或执行操作。Web 查询自定义来源的任务与查询不存在的任务均返回 `not_found`。入口准入见[本机 Web 协议](../web-workspace.md#25-protocol-on-the-entry)。

| 方法 | 请求 → 返回及语义 |
| --- | --- |
| `migration.notice` | `{}` → `{pairs:[{pairId,sourceLabel,targetLabel,sourcePresent,disposition,latestTaskId?}]}`；`disposition` 为 `offer/later/task`，分别表示首次提醒、已选稍后或已有任务。无来源且无记录返回空列表。首页和重连接口只取摘要 |
| `migration.defer` | `{pairId}` → 更新后的同一配对摘要；重复调用幂等，有任务时保留任务优先级 |
| `migration.start` | `{source,sourceStopped:true,requestId}` → `{taskId}`；受理持久化后立即返回 |
| `migration.retry` | `{taskId,sourceStopped:true,requestId,source?}` → `{taskId}`；从终态新建并记录 `retryOf`。默认用旧来源；本机命令保留显式来源覆盖，重作配对、快照和对象核对 |
| `migration.status` | `{taskId,includeRecent?:bool}` → `{task,stopRequested,closing?,recent?}`；`task` 含 `id,retryOf?,status,stage,processed,total,error?`，其中 `total` 可为空，诊断来自固定原因。`status` 的值为 `running/completed/partial/failed/cancelled/interrupted`。插件卸载期间已受理的查询可返回 `closing: "plugin_unload"`。聊天页省略 `includeRecent`，只显示阶段和计数；打开详情或显式命令才取至多 8 个已落盘结果。定时读取只在任务活动且视图可见时进行，只有一个在途读取 |
| `migration.list` | `{}` → 当前入口可见的任务数组。本机 socket 的每项使用下述 CLI `TaskState`，Web 的每项使用 `status.task` 摘要。显式命令仍可汇总多个目标。启动首页先调用 `notice` |
| `migration.cancel` | `{taskId}` → 当前 `status`；写入该任务的取消意图，已经结算的返回其终态；调用或连接结束不等同于停止 |
| `migration.report` | `{taskId,cursor?,limit?}` → `{objects,nextCursor?,task?}`；本机 socket 的第一页同时返回该只读视图的 CLI `TaskState`。终态按 `(kind,id)` 稳定排序，游标绑定任务，默认 50、上限 100。活动期显式详情与 `show` 可固定一次只读视图。沿用逐项 `kind,id,outcome,targetId?,reason?,omitted`，原因和标识经宿主筛选，排除正文、凭据、任意诊断原文。翻页不重新读取全部结果 |

本机 socket 和离线查询共用 Migration 的格式 1/2 账本读取与 CLI `TaskState` 投影。离线查询按任务租约投影状态；清理、回执核对和重试由在线所有者负责。[无 daemon 时的命令行为](../cli-commands.md#migration-interaction)

`format` 为脚本格式 `1`，`sourceHome` 和 `current` 取任务保存的来源目录和当前对象。其余字段沿用 `id,retryOf?,status,stage,processed,total,error`；`current/total/error` 缺值输出 `null`，只有无父任务的 `retryOf` 省略。Web 报告只含对象页和游标。

在线 `show/cancel` 和等待 `run/retry` 的命令均以报告第一页的任务头和同一视图的全部对象组成 `TaskReport`，保留单 home 或分发行版 JSON。第一页同时固定任务头和已落盘结果，运行中仍可翻页；游标过期返回 `cursor_expired`，CLI 丢弃旧页从头读取。活动报告视图有生存期，连接关闭或消费完即释放；旧格式单项很多时以有界临时文件归并生成只读页，聊天页不建立索引。

首次探测和提醒不插入管道、脚本、JSON 或显式命令输出。旧 daemon 缺少在线方法时提示使用支持此合同的 daemon，保留目标和旧客户端。

错误按 `{code,message}` 传递。缺确认 `source_not_stopped`，来源缺失/不安全 `invalid_source`，当前入口不可见的配对或任务 `not_found`，其他配对写入中 `target_busy`，所有者停止接单时 `service_reloading`（已进入 daemon 关闭流程的 RPC 见下文），参数或游标无效 `invalid_params`，运行中报告视图已释放 `cursor_expired`。`target_busy` 仅在调用方有权看见占用者时带其任务 ID。重连先取 `notice/status`，传输超时不撤销受理；业务冲突和暂缓是逐项结果。账本损坏或目标存储不可用是任务级失败，给出可核对的固定原因。

### 任务受理、停止与中断

1. 每个目标用一处受理临界区串行比较配对和请求 ID。同一请求重放返回原任务（即使已结束）；同配对活动中新的点击也返回该 ID，记住其请求 ID；另一配对占用目标则返回忙。`retry` 指向仍在执行的同配对任务也只返回当前 ID。已终止后用户明确重试产生新 ID。请求 ID 绑定操作、配对和重试父项，复用于不同意图时报 `invalid_params`。
2. 新任务须先取得 `processActivity.hold()`；返回空则不建任务。持目标受理锁与任务租约，原子持久化 ID、请求 ID、配对、`retryOf`、受理顺序、`running` 后才允许后台执行并回复。重复点击的请求别名也须在应答前持久化。拟定在线私有任务格式 2，读者显式支持格式 1，向旧命令投影原 `TaskState/TaskReport`。受理失败释放 hold 和租约。无状态且无结果的空目录按旧规则清理，损坏的非空账本报告错误。`list/notice` 由同一账本恢复，无需保存客户端连接 ID。
3. 工作循环使用**每任务独有**的取消信号。返回聊天、丢失 socket、关闭最后一个窗口只结束观察；hold 持续到最后一次写入、清理和终态落盘。显式停止意图在回复前持久化，界面显示“正在停止”，停止接收下一对象；已交给所有者的事务完成或回滚，已发布对象保留，废弃暂存并写 `cancelled` 后释放 hold。任务结束与取消竞态以持久化终态为准。重试使用新的取消信号。
4. **CLI 升级**沿用[空闲关闭合同](../../../crates/dim-app-server/README.md#process-activity)。升级只请求 `daemon.shutdown {ifIdle: true}`。Migration 的活动 hold 使 daemon 返回 `daemon_busy`，同一任务继续执行。若在短暂重试期间持续繁忙，升级以现有提示退出，用户可等任务结束后重试。
5. **显式正常关闭 daemon**（不带 `ifIdle`）按下文提出的 App Server 协调点结算。Migration 在受理临界区停止接收新任务，活动任务停止取下一对象。已交给所有者的操作完成或回滚，Migration 清理并持久化 `interrupted`，然后 `processActivity.release(holdId)`。此前已持久化的用户停止意图结算为 `cancelled`，已结算的任务保留原终态。写盘失败时协调器报告关闭失败，重启从最后持久状态与回执恢复。卸载或重载 Migration 行时，行自身遵循同一停止受理与结算顺序。关闭开始后，传输层可在 `migration.status` 分派前返回 `-32603`（`Server is shutting down`），也可能先断线。两种情况下终端和 Web 均显示“等待重新连接”。重连后按原任务 ID 查询，等待型命令按持久化终态给出退出码。强制终止或掉电后，重启凭已消失的运行租约认定 `running` 为 `interrupted`，核对回执，要求用户再次确认旧版已关闭才开始新任务。

### 逐对象提交、发布与恢复

| 目标所有者 | Migration 交付的内容与发布点 |
| --- | --- |
| `store` / `sessionFiles`（SessionStore），后端 `sqliteStorage` | 转换后的原生批次、有效上下文、归属与附件。按未发布的唯一目标 ID 分块写不可达内容；最后一个耐久事务同时使目录、全部历史、续聊上下文、文件归属和回执生效。提交后使用普通目录通知；第一次列出即可完整打开或 fork。未完成的 Session 不可按猜测的 ID 访问。文件准入和暂存的完整数据面见[所有者操作](../contracts/resource-owner-operations.md#unpublished-session-import-proposed) |
| Settings / Provider / Scheduler | 转换后的候选字段或 job 与既有来源身份、摘要交给业务所有者。它按本身验证、权限和原始存储值选择可补项，使用版本条件把新值、覆盖字段和回执同批写入，再以正常途径更新缓存与通知；无成功写入不发通知。绑定 Session 缺失时调度暂缓，不补发历史执行。见[配置对象操作](../contracts/resource-owner-operations.md#conditional-configuration-import-proposed) |
| 账号、MCP 授权与文件型偏好 | 由各自的写入所有者使用同一文件锁、修订与原子替换；进程内快照跟随普通账号或配置更新。新登录、刷新、退出及显式清除均优先。跨存储恢复只使用可证实的提交证据；见[文件与账号操作](../contracts/resource-owner-operations.md#file-backed-writes-proposed) |

回执以既有来源业务身份和摘要识别一次提交，与任务 ID 独立。配对只隔离提醒和任务；不能给旧回执简单加新前缀，否则手工导入对象会重复。同一旧 ID 来自另一来源、摘要不同且无法证明相同时报告冲突。已覆盖字段保留其覆盖记录（包括已显式删除）；未覆盖或暂缓部分保留再次补入资格。所有者提交成功即为事实，迟到的进度不得授权重写。目标已删除返回 `deleted`，同一对象仍在返回 `alreadyImported`；来源变化或目标被替换且归属无法证实，报告冲突，不挪用新对象身份。普通删除、重装、退出与文件重写都要保留相应的已处理证据；旧资料不足时保守报告冲突。

### 两端交互与验收

首页列出可导入的会话、附件、账号和设置及两端路径，说明原数据保留。首次无来源直入工作区；显式恢复及深链接先打开指定会话并给轻提示。行内/全屏 CLI 按键一致，Web 主栏保留“新会话”和键盘顺序，窄屏按原顺序纵向排列。开始前两端都显示“请先退出使用这份数据的旧版 CLI 和 Desktop，并在迁移结束前保持关闭。”只有明确确认才发送 `sourceStopped:true`。

```text
+ Legacy data found --------------------------------------+
| From ~/.dimcode/v2/dimcode.sqlite    To ~/.dimcode      |
| Sessions, files, accounts and settings. Originals kept. |
| [Start in background...]  [Later / Esc]                 |
+---------------------------------------------------------+
       | Start -> [Old clients closed; start] / [Later]
       v
  Chat (original Session, scroll position and draft)
  > current draft_
  Migration: sessions 42/317      /migration for details
  Details -> [Stop task...] [Back / Esc]
  Shutdown error or disconnect -> Waiting to reconnect -> Status for the same task
```

确认后立即恢复原工作区焦点。CLI 只刷新底部阶段与已知计数，详情 `Esc` 返回聊天，停止有独立操作。Web 侧栏显示同一进度，收起后从“设置 → 数据迁移”进入主栏；目录增量刷新保留当前会话、滚动位置和草稿。显式 CLI `/migration` 可重开已延后的配对、看任务或报告。

用一次性 v2 来源和隔离目标验证。以下是后续实现的通过条件，数值是待评审预算：

- 在隔离 fixture 同时放置 CN 和 Global 旧库，分别从 CLI 和本机 Web 首次打开非 Alpha CN、非 Alpha Global、Alpha 目标，核对提醒中的来源和目标与上表一致。在一端选稍后，另一端可从迁移页重开，同一来源的另一目标仍可首次提醒。显式隔离 home 只显示自身来源；只有其他 home 有旧库时直接进入工作区。另测全新安装、已有格式 1 手工账本和再次进入，脚本字节结构和退出码与现行命令对照。
- 在同一目标 home 中分别准备默认来源和自定义来源的任务。本机 socket 的 `list {}` 返回两者，Web 的 `list {}` 只返回前者；Web 按自定义任务 ID 查询状态、取报告、取消或重试均返回 `not_found`，任务保持原状。更改客户端声明的 `clientKind` 不扩大范围。
- 对同一份静止的格式 1/2 账本比较 daemon 在线及停止时的 `list/show --json`，逐字段核对单 home 和分发行版结果。验证两种私有格式均输出 `format: 1`，覆盖自定义 `sourceHome`、非空 `current`、空值及 `retryOf` 的省略；另在活动任务翻页时推进进度，报告须保留第一页的任务头和对象视图。失去租约的 `running` 显示为 `interrupted`。对该任务执行 `cancel` 返回已有报告，仍有活动租约但无法连到所有者时报告错误。确认任务记录及取消意图无变化。用已确认关闭的旧来源执行 `inspect`，验证返回清单。daemon 停止时，四个命令均不启动 daemon 或打开目标库。
- 从 Web 开始时在 CLI 持续流式回复、编辑草稿和新建聊天，反向也测；每次首次可见的旧 Session 可立即读完整历史、打开附件并续聊。双击、丢失受理回复、关闭两端再打开，均得到同一任务或结果；不同来源不能抢占目标。
- 只有活动迁移 hold 阻止空闲关闭时，从 CLI 发起升级并让任务跨过升级的短暂重试窗口。验证收到 `daemon_busy`、升级以繁忙退出、daemon 继续服务，同一任务仍可查询并继续提交。
- 在一个对象已交给所有者且尚未结算时发出显式 `daemon.shutdown`。验证停止接收新任务和下一对象，所有者完成或回滚该操作，清理与 `interrupted` 落盘先于释放 hold 及所有者停用，随后关闭成功。分别覆盖详情轮询先收到关停错误和连接先断开的情形，CLI/Web 显示等待重连；重启按同一 ID 查到终态，已提交的对象和回执仍可查。
- 覆盖用户取消后重试、硬杀后重试。注入失败点覆盖快照复制、附件暂存、最后发布前、发布成功而进度未落盘、文件替换前后。中断前不可见的 Session 始终不可见，已发布只出现一份，普通删除后重试仍显示已删除，活动暂存不被 sweep 回收。
- 扫描与提交之间更改 Provider 默认模型、清除设置、删除 job、切换账号或退出。核对实际业务读回、覆盖字段及通知顺序；损坏或模糊意图必须保留目标并给出逐项原因。源数据库、WAL、JSON、附件内容和目录项在前后相同，不产生源 SHM。
- 对比同一机器、相同前台写入负载的空闲基线和迁移：逐步放大数据库、已提交 WAL 与附件总量至两组相差 4 倍，另加一个远大于单个写块的会话。数据库/WAL/文件用固定大小缓冲复制，流式转换、落盘和分页，沿用来源 JSON 8 MiB、单个复制 blob/档案 16 MiB、单条转换记录 8 MiB 的上限；记录块大小、峰值 RSS、前台输入至持久化确认的 p95/max、最长回复停顿。建议每 100 ms 注入一次可计时的前台写，至少 200 次并覆盖最终发布；p95 较基线增加不超过 200 ms、任一写入额外延迟小于 1 s、无 busy 超时。放大总量时迁移新增峰值 RSS 相差不超过 64 MiB（同一最大单条记录）。预算超出则调整块与调度、重测，不靠放宽 SQLite busy timeout 通过。

交付顺序：本次评审合同；定稿后先交在线所有者和现有 CLI 命令，再交 CLI/Web 首页、进度与报告。各阶段在对应的隔离 fixture 上验证，不用产品 home。

## Requirements raised to mechanism owners

[#2454](https://github.com/arcships/dim/issues/2454) 请求下列所有者操作，均为提案。`reserveFile` 需要已发布的 Session，`createOwnedSession` 会提前公开目录，单次长事务阻塞前台写；SessionStore/SQLite 需提供按 ID 准备、分块和一次发布的操作，自己验证可见性、扫除及重启边界。`settings.update`、Provider 编辑、调度保存或普通文件替换后另写回执会留下可重放窗口；各配置所有者需提供校验、条件提交和同批去重，文件跨存储时由文件所有者结算持久化意图。请求/结果、竞态及恢复用例见[所有者操作](../contracts/resource-owner-operations.md#unpublished-session-import-proposed)。这些操作不改变分支序号、Dispatcher、运行中 Timeline 批次或重载语义；不向 rutis 提基础设施要求。

**App Server 调用来源。** 同名的 `migration.list {}` 在本机 socket 和 Web 上具有不同范围，现有 `connectionId` 只标识连接。提议由 App Server 按[管理方法合同](../appserver/management-methods.md#dispatch-and-lifecycle)传递连接已经认证的入口，再由 Migration 应用配对权限。该要求限于调用元数据，不改变 Timeline、调用中断或行重载语义。

**App Server 正常关闭协调点（[#2454](https://github.com/arcships/dim/issues/2454)，待机制所有者确认）。** 活动 hold 可否决空闲关闭。现有 `coordinate` 在树卸载前已使 Provider 停止接单，再结算 Agent 工作和排空 RPC，行卸载时才开始结算会太晚。提议在已受理的关闭请求完成移交、协调器确认走正常关闭之后，由 App Server 协调器通知并等待已装载的进程任务所有者结算，早于 Provider 停止接单、Agent 结算、RPC 排空及树卸载。Migration 拥有任务终态与 hold，业务所有者在此阶段保持可用并结算各自的写入，协调器拥有后续拆卸和关闭回复，结算错误计入关闭结果。接入方式由 App Server 所有者定稿。该阶段限于进程正常关闭，Timeline 沿用现有序号与批次语义，分支中断和行级重载仍由各自的所有者结算。

Provider 的普通离线可选择性合同由 [#560](https://github.com/arcships/dim/issues/560) 跟踪：

- 约束：数据边界需要判断原生 Provider／模型能否执行，但所有者的路由和可选择性判断没有公开合同；见原则 §3、§5。
- 现有手段：Provider 在自己的旧配置导入转换中作出该判断，Migration 调用该转换；其他数据边界仍没有可复用的公开合同。
- 通用能力：由 Provider 定义对原生记录与模型身份的无副作用投影／校验，与普通执行使用同一规则；不接收旧格式、迁移回执或任务。
- 影响：不写 Timeline，不改变序号、批次、中断或重载；校验不请求网络、不修改原生记录。
- 所有者：Provider 在自己的设计页定义并实现合同；Migration 只调用 Provider 自有的转换，不复制判断。

## Rule check

Migration 是普通 process 插件，拥有转换、任务和生命周期。目标所有者用自己的公开数据操作提交，活动分支照常消费事件。

| 规则 | 适用方式 |
| --- | --- |
| §4.1 状态所有权 | 调用目标所有者的条件写入，由它决定、写回执和刷新自己的缓存 |
| §4.2 交接 | 原生事务提交是发布点，取消不撤回已提交对象 |
| §4.3 before | 不注册 before |
| §4.4 核心无业务 | 来源解析在 Migration，正常目标所有者只接收原生值与稳定身份 |
| §4.5 原子批次 | 历史消息的相关记录保留批次边界，完整会话和回执原子提交 |
| §4.6 上下文 | 保存明确来源的已有消息内容和有效上下文，不使用扩展事件直接投影正文 |
| §4.7 公开交互 | 客户端走已授权的管理方法；转换器读取私有来源快照，写入经目标所有者的公开操作 |
| §4.8 基础设施 | 向目标所有者提出写入操作，向 App Server 提出正常关闭协调要求，复用现有 Timeline 与 rutis 装配 |
| §4.9 必要事实 | 导入标记和保留内容是持久化历史，任务进度留在 process 私有目录 |
| §1 Capability | 无 Session／branch 事件处理部件，不新增 Capability |
| §7.2 所有者操作 | 配对、原生候选、回执和准备 ID 均为数据；各所有者管理自己的 I/O、资源代次与释放。重复调用先核对回执，同一公开面同时切换命令和交互入口 |
| ADR 002 D1 | 跨会话任务随宿主装配，持续到进程关闭或插件卸载；每个已受理任务有自己的租约与结算 |
| ADR 002 D2 | 不增加接线插件、导入注册表或平行事件总线 |
| ADR 002 D3 | 聊天不依赖 Migration；宿主选择可选 process row，转换器和目标所有者按声明的服务名绑定 |
| ADR 002 D4 | 来源与重试是请求数据；触发策略由客户端决定 |
| ADR 002 D5 | CLI／本机 Web 复用语言无关的管理方法；对象所有者的参数、结果、错误和结算按数据契约定义，Rust 绑定留在 crate README |

## 消融检查

首页、命令和本机 Web 共用一个任务账本及目标写入路径，避免用客户端本地提醒或另一套进度总线协调。来源快照保护旧库，准备身份在未发布阶段保护文件和历史，回执记录跨任务的对象提交；删除任何一项都会分别导致改动来源、读到残缺会话或重试复活对象。无需第二个数据库锁、迁移专用 Timeline 事件或独立调度器。

终端复用已有进度展示，8 条结果快照用于有界显示，屏幕资源守卫用于取消和错误时恢复终端。每帧缓冲后一次刷新，不引入另一套日志总线、持久化格式或 TUI 装配层。
