# Scheduler

`timelineContext` 是线自己的数据面：进程调用方经
`sessions.call({ sessionId, lineId, service: "timelineContext", method, args })` 到达
（[ADR 027](../../adr/027-cross-scope-access-by-id.md)）。

状态：基础设计已批准。总体设计：[overview §4](../overview.md#4-插件目录)；作用域：[ADR 002](../../adr/002-plugin-scope.md)(进程 + Session)。阶段：P2。语言：Rust，原生，无 Node 依赖([overview 附录 C](../overview.md#附录-c-实现语言))。TypeScript 包已随迁移移除；[附录 G](#附录-g-rust-绑定) 是 Rust 绑定。

已发布的 Rust 绑定向模型提供 `schedule` 和 `loop`（§1.1 和[附录 G](#附录-g-rust-绑定)）。本文的目标合同遵循 [#2388 的决定](https://github.com/arcships/dim/issues/2388#issuecomment-7352771597)，模型侧仅提供 `loop`。主体实现交付 §5、§7、§10、§12 和 A.2；第二个实现交付 §12.5 的持久任务输入检查。两项都合入后关闭 issue。

**任务即一次投递。** 任务命名一个目标，并在每个到期窗口把保存的提示词作为一条普通分支输入写到该目标。目标默认是保存该任务的 Session 与分支，或者该任务启动的新 Session——后者只有管理客户端能选。Scheduler 不读 Timeline，也不保留运行结果：它只记录投递了什么、失败了什么，别的什么都不记。进程部分拥有任务、定时器与投递记录；Session 部分提供 `loop` 工具与 `session.loop` 方法。

**运行结果。** Scheduler 拥有自己的投递历史，`schedule.history` 是持久读取入口。一次运行的结果就是它的记录。Scheduler 不向任何 Session 写报告输入，也不需要通知通路(A.6)。

Scheduler 把计划任务(用户书写的配置)存于 Settings 业务来源 `schedule`，把投递记录存于 [`pluginFiles`](../../../../crates/dim-app-server/README.md#trusted-plugin-storage)。每个到期窗口，进程部分经 `timelineContext.input`([session-access](../contracts/session-access.md))写入一条带自身标记的输入，目标为保存该任务的分支，或该任务启动的 Session。`queue` 是默认接线；任务可以存 `steer` 或 `append`。交互式 leader 可用 `loop` 工具，风险为 `persistent_configuration`，权限身份随操作决定（§7）。运维方使用本文规定的 `schedule.*` 管理方法。合同语言中立([ADR 002 D5](../../adr/002-plugin-scope.md#d5-合同语言中立))；Rust 绑定限制见[附录 G](#附录-g-rust-绑定)。Scheduler 不写自己的 Timeline 事件：它的投递是写给其他所有者分支的普通输入，记录存放在自己的存储里。

Scheduler 还声明进程范围的 [`processActivity`](../../../../crates/dim-app-server/README.md#process-activity) 数据服务。它从投递持久接受之前一直持有准入，直到其终态记录，覆盖不确定查询之间与行重载期间；这些在线持有在行被禁用后仍存在，新进程在恢复前从 `delivering` 记录重建它们，惰性遗留记录保留其兼容行为(A.7)。到期的定时器、停止与保留期通道在执行期间持有准入；仅有未来期限不算活动工作。被暂停的定时器通道不消耗其期限。这不新增 Scheduler 事件或记录字段。

在宿主发布进程之前，Scheduler 不启动任何后台业务：启动投递与循环恢复、主定时器(任务窗口与循环)、启动保留期通道以及恢复的停止定时器，各自在自身任务中等待 `processActivity.activated()`。该操作在宿主于所有必需进程行 Active 后开放时完成为 `true`；启动失败或在观察到该状态之前开始关闭时为 `false`；行重载不会重置它。这样使第一次 `timelineContext.lookup` 不会发生在稳定门面因 `AgentIndex` 尚未发布而回答 `reloading` 的区间；A.6 的回答计数与查询上限不变。每次等待也会因本代次的停止令牌结束，因此等待期间卸载会结束自有任务且不消耗尝试。

## 1. 结构

下图和部件表描述 #2388 的目标装配。§1.1 记录现有绑定。

```mermaid
flowchart LR
  subgraph PROC["进程（控制节点）"]
    Sched["Scheduler：定时器、任务存储、投递记录"]
    MM["managementMethods：命名空间 schedule"]
    Agents["Agents：sessions"]
    Rpc["Rpc 方法表"]
    Store["进程存储：pluginFiles、投递历史"]
    Set["Settings：业务来源 schedule（任务）"]
  end
  subgraph SESS["交互式 leader Session"]
    Tool["SchedulerSession：工具 loop"]
  end
  subgraph TGT["目标分支"]
    TL["分支 Timeline：input/message、input/consumed"]
  end
  subgraph RUN["启动的 Session(仅 launch 目标)"]
    RTL["main Timeline：input/message；到停止时刻停止"]
  end
  Tool -->|"外层作用域"| Sched
  Sched --> Agents
  Sched --> Store
  Sched --> Set
  Sched -->|"注册 schedule"| MM
  Rpc -->|"每次调用读取"| MM
  Agents -->|"timelineContext.input"| TL
  Agents -->|"sessions.launch、input、stop、delete"| RTL
  classDef new fill:#d3f9d8,stroke:#2b8a3e,color:#000
  class Sched,MM,Tool new
```

任务与窗口跨 Session，所以归进程([ADR 002](../../adr/002-plugin-scope.md) D1)；向 Session 提供工具是 Session 部分的职责(D2)。进程部分声明既有的 `sessions`、`settings`、`pluginFiles` 与 `managementMethods` 服务，以及 `processActivity` 的发布与准入数据面。Agents 的稳定目录提供 `sessions`，并在每次调用时查找当前索引：索引重载使调用以 `reloading` 失败，而不重载 Scheduler 或任何 Session([S2 D1](../appserver/sessions-service.md#3-决定)、[#35](https://github.com/arcships/dim/issues/35))。Session 部分声明 `scheduleJobs` 和 `loops` 依赖（§1.1、§12.6）；未声明的 `ctx.use` 不是通用的可选原生查找。C3 让核心工具消费者不依赖可选行。不引入从 ToolRegistry、Loop 或 Session 就绪到 Scheduler 的依赖。任务编辑使用 Settings 的所有者写入与变更事件，绝不做结构重载。

| 部分 | 作用域 | 依赖 | 提供 |
| --- | --- | --- | --- |
| `Scheduler` | 进程(控制节点) | 稳定的 `sessions`、`settings`、`pluginFiles`、`managementMethods`；`processActivity` | 任务访问、定时器、投递记录；`scheduleJobs`、`loops` 服务与管理命名空间 `schedule` |
| `SchedulerSession` | Session，Scheduler 启用时安装 | 既有 C4 工具合同；创建配置；已声明的 `scheduleJobs`、`loops` 依赖(§1.1) | 把 `loop` 注册到 `toolRegistry`，把 `session.loop` 注册到 `sessionMethods`；`interactive === false` 或 Session 是 Collaboration 成员时工具处理函数拒绝 |

**依赖的合同：** [C4 工具](../../../design/session-typescript.md)、[Settings](../appserver/settings-service.md)、[S2 sessions](../appserver/sessions-service.md)、[方法准入](../contracts/session-boundary.md) 与 [pluginFiles](../../../../crates/dim-app-server/README.md#trusted-plugin-storage)。**本文规定的插件自有合同：** 任务与投递数据、`loop` 工具、`scheduleJobs.call`、管理命名空间 `schedule`、`session.loop` 命名空间、来源 `schedule`、标记 `dim-scheduler` 与提交 id `scheduler:<run_id>`。风险 `persistent_configuration` 在 Permission 中仍未分类；不新增类别。

### 1.1 现有绑定与交付要求

[进程装配与管理绑定](../../../design/process-typescript.md)支持显式进程行。宿主启动与重启就绪选择必需的基础设施，而可选进程行保留各自的 Pending/失败状态。功能依赖绑定定义见下文；具体包声明见 §1.3。共享声明闸门仍允许挂起的顶层模块加载使宿主启动超时；进程模块遵循该绑定的作者指南规则。

[已接受的功能依赖绑定](../../../design/process-typescript.md#51-p6p7-access-through-declared-feature-dependencies)把 `scheduleJobs` 与 `toolRegistry` 声明为该可选 Session 工具模块的依赖。提供方激活、退役、重试与恢复遵循该绑定的现行规则；Scheduler 不定义另一套挂接策略，也不复制其错误文案。稳定的进程依赖边界仍然适用。这确定了 #35 的访问选择；包实现该绑定的生命周期合同。

| 表面 | 当前实现与后果 |
| --- | --- |
| Session 工具 | 一个 C4 Session 定义，由进程行经 `partRegistry` 注册，注入 `toolRegistry`，并在其 apply 中注册 `schedule` 与 `loop` 及其声明与异步 `execute`。注册不做 I/O。注册与提供方代际变化遵循现行 C4 绑定(§1.1)。 |
| 进程包 / `scheduleJobs` | 一个可选进程行 `Scheduler`，用 `AgentBuilder::optional_plugin` 注册，安装进程所有者；其 `apply` 用 `partRegistry` 注册 `SchedulerSession` 部分。Session 部分经 `names.key()` 读取 `scheduleJobs`(§1.1)。 |
| 管理命名空间 | 进程行在把 `schedule` 注册到 `managementMethods` 并发布 `scheduleJobs` 之前恢复其投递存储。恢复失败保留该故障，仍在行失败前注册命名空间，因此后续调用报告该行的失败状态。原生按调用准入与 `report`/`drain` 遵循注册行的生命周期与状态。 |
| Settings | 只有进程行注册来源 `schedule`，用户文件 `schedule.json`，无 `projectFile`(§7.1)。在使用时读取经校验/带默认值的文档，并按文档修订做 CAS。原生绑定使用类型化所有者读写；客户端经 `schedule.*` 管理任务，而不是通用 `settings.*`。 |
| 存储 | [公开绑定](../../../design/process-typescript.md#52-public-pluginfiles-binding)在经授权的产品根提供 pluginFiles。嵌入宿主在启用该行前准备 `scheduler/`；缺少父目录在事务回调之前返回 `io`。Scheduler 内层 v1(A.7)与宿主外层 v1 不变。 |
| Sessions | 调用使用 `{ok:true,value}` / `{ok:false,error:{code,message,retryable}}`。`launch` 返回 `{sessionId,policy}`，线的 `timelineContext.input`（经 `sessions.call`）在提交时返回 `InputWrite {event, written}`，`waitPublished(event.sequence)` 确认发布，`timelineContext.lookup` 返回该输入或 `null`。保持这些既有形状。 |
| 原生生命周期 | 每个 S2 调用持有自己的租约。Agents 的自动空闲卸载由 [#331](https://github.com/arcships/dim/pull/331) 为 [#126](https://github.com/arcships/dim/issues/126) 交付。Scheduler 不把分离变成关闭，也不增加自己的卸载循环。 |

### 1.2 影响面

不提出 facade、loader、事件格式或 rutis 变更；所有新业务行为属于 Scheduler 包。运行时装配增加一个入口 `AgentBuilder::optional_plugin`，使进程行可选(宿主不等待它)，`plugin_rows` 返回 `PluginRows`，携带可选行 id；不改变任何核心就绪路径或机制。上述来源、工具与管理命名空间都有具体消费者(Settings、ToolRegistry 与运维方)；`scheduleJobs` 只服务于该功能的两个作用域。没有额外的注册表、就绪服务、通知总线或 App Server 业务模块。

### 1.3 具体包行

下表是原生绑定保留的依赖、方法种类与 Settings 合同。其 TypeScript 拼写(manifest `code` 字段、`definePlugin`、`ctx.use`)由[附录 G](#附录-g-rust-绑定) 取代。进程部分是由产品入口经 `AgentBuilder::optional_plugin` 注册的可选行，Session 部分由该行的 `apply` 经 `partRegistry` 注册。

| 行字段 | 进程行 |
| --- | --- |
| `id` | `Scheduler` |
| `name` | `Scheduler` |
| `config` | `{}` |
| `inject` | `settings`、`pluginFiles`、`managementMethods`、`partRegistry`、`sessions`、`processActivity` |
| `provides` | `scheduleJobs`、`loops`；apply 把 `schedule` 注册到 `managementMethods`，把 `SchedulerSession` 部分注册到 `partRegistry` |
| `settings` | §7.1 的完整 `schedule` 来源，含其 schema |

`SchedulerSession` 部分注入 `scheduleJobs`、`loops`、`toolRegistry`、`sessionMethods`、guide 条目、`SessionConfig` 与 `SessionIdentity`，不提供任何东西，并在其 apply 中注册 `loop`、`session.loop` 与 §5.2 的 guide 条目。

**失败所有者报告。** 统一升级的 [rutis 0.16](../rutis-0.16-upgrade.md) 及其后续版本提供附录 C 与附录 D 要求的 loader 失败报告。不可读或非法的投递存储使进程行失败；此后 `schedule.*` 返回 `service_unavailable`，并保留原始字节。

可选进程行与其注册的 Session 部分在依赖与方法种类上一致；它们是一个功能的两个工作所有者，而不是两套运行时。进程行提供 `scheduleJobs` 并在原上下文上注册其命名空间；没有方法适配器或 Session 转发插件。结构配置不含任务、策略默认值、凭据、定时器设置或运行状态。

Settings 变更使用已声明的来源与既有的变更投递，不重载进程行。所有者在关闭其既有 `pluginFiles` 作用域之前结算已接受的调用与原生 I/O。其清理会等待自己已准入的调用(A.6)，而 [#267](https://github.com/arcships/dim/pull/267) 的 S2 已准入输入生命周期让这类写入跨越索引重载；索引重载期间丢失的桥接回复不是提前清理的边界。

工具使用宿主提供的 `ToolCall.sessionId`、`branchId` 与 `config.cwd` 作为 A.2 的调用方。分发之前，它拒绝 `config.interactive === false` 或 `config.collaborationRole === "member"`。它不信任模型参数中提供的调用方身份。其同步声明在 §5.1 说明投递目标。清理开始后，保留的处理函数遵循 [功能绑定](../../../design/process-typescript.md#51-p6p7-access-through-declared-feature-dependencies) 的当前不可用提供方与重试合同。Scheduler 不硬编码该绑定的错误文案，也不假定某个特定的提供方重连路径。

进程行注册的声明是 A.3 的七个字面方法。`list`、`history` 与 `watch` 是非变更的 `interruption:"report"`；其余四个是变更的 `interruption:"drain"`。除 `watch` 外都用 `progress:false`；`watch` 声明 progress，其项是观察到的变化(§11.2、A.3)。它们的 JSON 值与错误使用既有 `MethodReply`；工具把 A.2 的回复映射到 `ToolResult.content` 与 `isError`。不新增 App Server 方法。

投递不读取任何权限状态。session 目标的任务不携带策略：投递的输入是目标分支的普通输入，其工具按该分支自己的 Permission 状态准入。launch 目标的 Session 收到任务可选的预设，由 `sessions.launch` 按实时宿主上限收拢(§3.3)。两条路径都不在保存时捕获策略，因此包不声明 `sessionPermissions` 依赖，也不保留复用比较。

## 2. 数据与状态

```mermaid
classDiagram
  class Job {
    id, name, schedule, prompt
    target session 或 launch
    enabled, enabled_at, revision, created_by, disabled_reason
  }
  class Delivery {
    run_id, job_id, window, state
    session_id, branch_id, input_event_id, submission_id
    deadline_at, detail, created_at, ended_at
  }
  class SettingsSource {
    业务来源 schedule
    类型化写入、revision
  }
  class ProcessStorage {
    scheduler/runs.json，内层版本 1
    原子替换、锁
  }
  class TargetTimeline {
    带 dim-scheduler 标记的 input/message
    input/applied、input/consumed、input/deleted
  }
  Job "1" --> "0..100" Delivery
  SettingsSource *-- Job
  ProcessStorage *-- Delivery
  Delivery ..> TargetTimeline : 写入一次
```

任务只存于 Settings 业务来源，投递只存于进程存储；不从 Timeline 重建任何东西，Scheduler 不拥有 `StateCell`。投递由它自己的写入决定：Scheduler 从不读取目标 Timeline，记录的状态就是写入与查询给出的答案。Session 部分不持有状态。

### 2.1 两种目标

任务的 `target` 只有两种形状，形状决定一个窗口做什么。

| 目标 | 字段 | 到期窗口 |
| --- | --- | --- |
| `session` | `session_id`、`branch_id`(已存行省略时为 `"main"`)、`input_mode?`(`queue` \| `steer` \| `append`；默认 `queue`) | 向该分支写入一条输入。不创建、不配置、不删除任何 Session。 |
| `launch` | `cwd`、`agent_id?`(新 Session 运行的 Agent profile；缺省为默认 profile)、`policy?`(可选预设)、`max_run_minutes?`(默认 60)、`model?`(`{providerId, modelId}`)、`reasoning_effort?`(字符串) | 启动一个非交互 Session，向其 `main` 分支写入一条输入，并在停止时刻停止它(§3.2)。 |

`session` 目标是 `loop` 工具保存持久任务的形状，也是工具唯一能保存的形状：调用方的 Session 与分支就是它的目标。管理端的保存省略 `branch_id` 时，在保存时记录该 Session 当前的默认分支(timeline branches §20.22)；此前写入的已存行省略它时仍表示 `main`(§2.3)。`launch` 目标用于必须在没有活动 Session 时运行的工作；只有 `schedule.save` 能设置它(A.2、A.3)，管理端的 create 必须命名目标，因为它没有可作默认的 Session。一个任务只存一个目标，一次保存整体替换它。

运维方可以独立指定模型与推理强度。结果目标包含任一覆盖值时，保存会在 Settings CAS 前调用 `sessions.validateLaunchModel`。不受支持的值返回 `schedule_invalid`，文档和任务修订号保持原值。暂时性故障沿用服务错误码。省略 `target` 时保留覆盖值，替换目标时只保留本次提供的覆盖值。`schedule.save` 与 `schedule.list` 均回读这些显式值。窗口到期时，Scheduler 将其传给 `sessions.launch`，后者在创建 Session 前按当时的模型目录重新解析。拒绝时，投递记录为 `failed` 并附带 Sessions 错误码。

客户端通过 `schedule.list` 回复的 `launch_model_overrides` 判断是否支持覆盖值，`jobs` 为空时也读取该标志。旧 daemon 省略该标志时，客户端禁用覆盖值编辑。连接支持该能力的 daemon 时，旧客户端可省略 `target` 来重命名任务。旧客户端若为修改项目或策略而重建整个目标，会丢弃它无法表示的覆盖值。对于已设覆盖值的任务，这类编辑需等客户端能回传两个字段或拒绝编辑后再开放；服务端收到的替换与主动清除的请求相同。[Desktop 跟踪](https://github.com/arcships/dim-electron/issues/795)

投递永不改变目标的名称、分支或身份。任务的目标在被一次保存替换之前固定；保存绝不改写已经记录的投递。

### 2.2 投递

一条投递记录一个窗口。它的状态在写入未结时是 `delivering`，之后是 `delivered`、`failed`、`lost` 或 `missed` 之一。

| 状态 | 含义 | 终态 |
| --- | --- | --- |
| `delivering` | 记录已命名目标，`launch` 在启动回复到达后还命名它创建的 Session；输入可能已被接受也可能没有。重启后由 `timelineContext.lookup` 结算(A.6)。 | 否 |
| `delivered` | 目标分支已发布该输入；`input_event_id` 是回执。 | 是 |
| `failed` | 该窗口没有写入输入，或要写入的 Session 无法创建。`detail` 携带原因。 | 是 |
| `lost` | 写入结果未在查询上限内确定(A.6)，且该窗口不重试。`detail` 命名最后一次查询回答。 | 是 |
| `missed` | 守护进程没有在宽限内观察到该窗口(A.4)，或该窗口因该任务仍有未结算的投递而被跳过(§3.1)；`detail` 说明是哪一种。 | 是 |

投递到达终态后永不更新，Scheduler 永不重发一个窗口。`session_id` 与 `branch_id` 命名实际使用的目标；对 `launch`，它们命名启动的 Session 及其 `main` 分支，`deadline_at` 是其停止时刻。`session` 目标以及从未启动运行的投递没有 `deadline_at`。

### 2.3 本次变更之前保存的任务与投递

存储形状是增量变化：本次变更之前保存的任务没有 `target`，其旧字段会被读出、映射为目标，并由写入保留。`Job` 把 `mode`、`session_id`、`cwd`、`model`、`agent_id`、`policy`、`policy_cap` 与 `max_run_minutes` 保留为旧字段(A.1)；它们永不被报告，任何保存也不写入其中之一。因此 `policy_cap` 只被读取并由写入保留，没有保存会捕获当时的宿主上限：启动在启动时刻应用当时的上限(§3.3)。

旧的任务级 `model` 不参与启动覆盖。只要任一启动目标包含覆盖值，任务文档根就带有 `format_version: 2`。旧版 Settings 读取器拒绝未知的文档字段，因此无法运行或改写该文档中的任务。清除或删除最后一项覆盖后省略版本字段。读取时拒绝未知版本，也拒绝版本号与覆盖字段存在状态不符的文档。

映射是固定的，取决于保存来源，而不是目标的方便：

| 旧任务 | 读作 |
| --- | --- |
| `created_by` 是工具，任何 `mode` | 该工具保存时所在 Session 与分支的 `session` 目标 |
| `created_by` 是用户，`mode: "create"` | 用存储的 `cwd`、`agent_id`、`policy` 与 `max_run_minutes` 组成 `launch` 目标 |
| `created_by` 是用户，`mode: "reuse"`，有存储的 `session_id` | 该 Session `main` 的 `session` 目标 |
| `created_by` 是用户，`mode: "reuse"`，无 `session_id` | 用存储字段组成 `launch` 目标 |

工具保存的任务无论旧 `mode` 是什么都映射到其保存分支：旧形状会启动 Session，而工具保存的任务必须不再这样做。对旧 `reuse` 任务，运行记录区分两种 Session 情形。出现在带 launch 来源的运行里的 Session 是 Scheduler 在首次运行时启动并绑定的：它仍归该任务所有，并随它一起删除(A.7)。任务只是复用的 Session 属于用户，永不被删除。改变该任务目标的保存会释放这份启动所有权。

投递存储保持内层 v1：记录旧的 `state` 名称按写入时原样解码，新记录使用 §2.2 的词表。不重写任何字节，也不改版本(A.7)。记录新增的字段有 `attempts`，即该 `delivering` 投递已进行的查询次数，以及 `released`，标记被改变目标的保存或删除所释放的 launch 记录(A.7)。两者都是可选的：缺少它们的记录读作零次尝试、未释放，内层版本保持 1。

## 3. 流程

### 3.1 窗口到期

```mermaid
sequenceDiagram
  participant T as Scheduler 定时器
  participant SET as Settings
  participant ST as 进程存储
  participant AG as Agents
  participant S as 目标分支
  participant IQ as InputQueue 与 Loop
  T->>SET: 读取任务文档
  T->>ST: 保存 delivering(目标、提交 id)
  T->>AG: timelineContext.input(sessionId, branchId, mode, 标记, 提示词)
  AG-->>T: InputWrite {event, written}，再 waitPublished
  T->>ST: 保存 delivered
  S->>IQ: Dispatcher：input/applied、input/consumed、turn
```

`launch` 目标记录窗口、启动一次、记下启动回复给出的 Session 与停止时刻、写一条输入，并起停止定时器：

```mermaid
sequenceDiagram
  participant T as Scheduler 定时器
  participant ST as 进程存储
  participant AG as Agents
  T->>ST: 保存 delivering，含 deadline_at
  T->>AG: sessions.launch(cwd, agent?, model?, reasoningEffort?, policy?, origin: "automation", title: job.name)
  AG-->>T: {sessionId, policy}
  T->>ST: 保存 sessionId、分支、policy
  T->>AG: timelineContext.input(sessionId, main, queue, 标记, 提示词)
  AG-->>T: InputWrite {event, written}，再 waitPublished
  T->>ST: 保存 delivered
  Note over T: 到 deadline_at：timelineContext.stop(main)
```

这就是目标的全部：一次启动、一条输入与停止定时器。Scheduler 不读被启动 Session 的历史，也不订阅其广播，因此投递只由它自己的写入结算，启动之后不再跟随任何东西(A.6)。

启动会声明这个 Session 是做什么用的，以及选择器如何标注它：`origin: "automation"` 给它"已保存的配置在无人在场时运行的工作"这一类，客户端用 `session.catalog` 的 `withAutomationSessions` 就能只列出它们，而不必连带列出所有 Collaboration 成员与 Workflow 阶段；`title: job.name` 是选择器在第一条输入之前显示的标签。标题由 SessionTitle 按其自身的文本规则写入（[SessionTitle](SessionTitle.md)）；任务名属于 Scheduler，App Server 不依赖 Scheduler。`session` 目标两者都不发送：它是用户自己的 Session，来源保持不变（[Session 分类](../appserver/session-classification.md#32-which-creation-entry-writes-which-value)）。

窗口求值遵循 `settings/schedule`、墙钟分钟变化、当前分钟内最早剩余窗口与已接受投递的结算。自有定时器每秒检查这些截止时刻，空闲节拍既不读 Settings 也不读存储。

`delivering` 记录先于任何外部效果持久化，因此重启靠查询结算它，而不是再写一次。`launch` 窗口在第一次写入时记下停止时刻，在启动回复到达时记下 Session，因此在这两者之间崩溃会留下一条不命名任何 Session 的 `delivering` 记录：没有任何查询能到它，它以 `detail: launch_reply_unknown` 结算为 `lost`(附录 F)。一个窗口至多写入一次：分支对每个 `submissionId` 只接受一次([sessions 服务 §6.2](../appserver/sessions-service.md#62-input))，以同一 id 重试返回同一回执。

**重叠。** 该任务只要还有任意一条 `delivering` 记录，窗口就被跳过，因此一个任务同时至多有一条 `delivering` 记录。被跳过的窗口不写输入，并记录一条带 `detail: previous_delivery_unsettled` 的 `missed` 投递(A.6)，它计入保留期(A.7)。这条记录是终态，本身不会放行下一个窗口：条件是该任务的 `delivering` 记录，而不是它前面那一条投递。`schedule.run_now` 遵循同一规则；它为手动窗口记录自己的投递，有它自己的 `run_id` 与 `window`，绝不返回定时器路径的记录，因此被该规则跳过的手动窗口返回那条 `missed` 记录。跳过持续的时间不超过那条 `delivering` 记录保持未结的时间，下面的上限固定了它。

**上限。** 查询回答只有在携带事实时才结算 `delivering` 记录。`accepted` 在任一次尝试都把它结算为 `delivered`，且不写第二条输入。`unknown`、`reloading`、`ambiguous` 与传输失败让它保持 `delivering`；每次回答计入五次上限，且计数在查询之前持久化为 `attempts`(A.1)。第五次这类回答把它结算为 `lost`，`detail` 命名该回答。`unknown` 不能结算记录：它只对查找开始前已返回的写入是最终结果([sessions 服务 §6.3](../appserver/sessions-service.md#63-lookup))，而回复丢失的写入会继续跑到它自己的结果([§6.2](../appserver/sessions-service.md#62-input))，因此 `unknown` 可能意味着尚未提交。因此，写入从未提交的窗口在五次查询后是 `lost` 而不是 `failed`，其间该任务的窗口被跳过。恢复会在不再查询的情况下结算耗尽的预算：存储的 `delivering` 记录若 `attempts` 已达上限，则在发送任何查询之前结算为带 `detail: lookup_budget_exhausted` 的 `lost`。该崩溃无法判断第五次写入是否被接受，因此分支实际已接受的输入会被记为 `lost`；不尝试第二次写入、也不重发，因此代价是一条低估某次投递的记录，绝不是重复。`lost` 是终态且可清理(A.7)，因此没有记录永久未结，跳过规则也不会超过这五次尝试。

**排队的输入。** 当前目标繁忙时可在多个窗口积压同一 job 的输入。D5（§12.5）在同 job、同有效目标的上一条实际输入仍待消费时跳过窗口。消费由目标的 InputQueue 负责。

### 3.2 完成与超时

**完成。** 投递在目标分支发布输入时完成；记录变为 `delivered` 并携带回执的 `input_event_id`。此后 Scheduler 不再看它。输入变成什么由目标自己决定：其 InputQueue 与 Loop 决定它起一个回合、排在某个回合之后还是等待，该回合的工具由目标自己的 Permission 状态管辖。Scheduler 不订阅广播、不读历史、不持有租约。

**超时。** 只有 `launch` 目标有超时。`max_run_minutes` 是 Session 的停止时刻，在投递被接受时固化为 `created_at + max_run_minutes`；定时器在到点时停止该 Session：

- `timelineContext.stop {sessionId, branchId:"main", reason:"scheduled run reached its stop time"}`。投递保持 `delivered`；停止是对启动工作的界，不是运行结果。
- 停止失败时，定时器在记录仍然存在期间至多每分钟重试一次。投递本身不变。
- 在停止时刻被停止的 Session，在其最后一条命名记录离开存储时由保留期删除(A.7)，绝不在停止时刻之前删除。

`session` 目标没有超时：投递属于用户的分支，Scheduler 永不撤回或停止它。

### 3.3 运行的权限

session 目标的投递不携带任何权限。它是目标分支的普通输入([§4 规则 1](../../../architecture/rust-agent/principles.md))；该分支自己的 Permission 状态准入该回合的工具，与用户键入的输入完全相同。任务不存策略，保存也不会改变其他分支的权限，因为没有可接管的东西。

launch 目标的 Session 用任务可选的预设创建，由 `sessions.launch` 按实时宿主上限收拢——即 S2 D4 的 `ServerConfig.session_defaults.permission_policy`([sessions 服务](../appserver/sessions-service.md#3-决定))。没有预设时请求为只读。返回的策略记录在投递上，作为启动时观察到的权限；它是记录，不是授权，之后的 Permission 变化会收窄它。

自动化永不扩大权限(E2)。因为任务不捕获策略也不做比较，没有保存时上限、接管或复用比较：保存只存一个预设，每次启动都应用 S2 的实时上限。高于宿主上限的预设在保存时不被拒绝；启动时收拢它，投递记录 Session 实际收到的策略。

## 4. 时序与冲突

Scheduler 让每个时刻都以它自有的一个时钟判断，并让定时器、停止定时器与查询轮询的每一次等待都经该时钟跨越。因此记录携带的时刻，与之后某一代判断该记录所用的时刻，来自同一来源，跨重启亦然。该时钟是进程状态，不是跨越边界的数据：没有任何方法参数或已存记录随它改变。记录的时刻在写入该记录的事务内读取，此时文件租约已持有，因此等待租约的时间不计入运行的时间预算。

```mermaid
sequenceDiagram
  participant S as Scheduler
  participant U as 用户
  participant IQ as InputQueue
  S->>IQ: 运行输入(Queue)at seq n
  U->>IQ: session.input.withdraw 写 input/withdraw at seq n+1
  IQ->>IQ: 输入仍被持有：input/deleted
  S->>S: 什么都不做：投递保持 delivered
```

写入之后 Scheduler 什么也不知道。投递与目标后来所做之事的任何差异都属于目标的历史，而不是运行状态。

| 场景 | 顺序 | 结果 | 所有者 |
| --- | --- | --- | --- |
| 目标分支忙 | — | 输入排队；在运行中的回合结束后被消费(A5) | InputQueue、Loop |
| 目标分支空闲卸载 | — | `timelineContext.input` acquire 并恢复它 | Agents |
| 目标分支有挂起审批 | — | 输入排在该回合之后；Scheduler 不参与 | Approval、InputQueue |
| 用户中断或撤回已投递的输入 | input < interrupt 或 withdraw | 输入被删除或随回合结束；投递保持 `delivered` | Loop、InputQueue |
| 目标 Session 被删除或关闭 | — | 写入失败 `session_closed`；运行为 `failed: session_closed`，任务被禁用(§A.3) | Agents、Scheduler |
| 目标分支已结束 | — | 写入失败 `branch_ended`；运行为 `failed: branch_ended`，任务被禁用 | Agents、Scheduler |
| Agents 索引重载 | — | 写入回答 `reloading`；进行中的投递由查询结算(A.6) | Agents |
| Scheduler 重载或重启 | — | `delivering` 记录由 `timelineContext.lookup` 结算；窗口不会被写两次 | Scheduler |
| 守护进程跨过窗口停机 | — | `missed`；不补做(E5) | Scheduler |
| 同一时刻两个窗口到期 | — | 每个窗口一条投递；超过宽限或在该任务有未结投递时到期的窗口为 `missed` | Scheduler |
| 任务删除时 launch Session 仍在运行 | — | 投递有效，Session 运行到停止时刻，之后由保留期删除(A14) | Scheduler |
| 任务被保存为新目标 | — | 后续窗口使用新目标；已记录投递不变 | Scheduler |
| 目标 Session 中创建了子分支 | — | 忽略；一条投递只命名一个分支 | Scheduler |

完整表见附录 B。

## 5. 上下文映射

| 何处 | 模型看到什么 | 形式 | 位置与存活 |
| --- | --- | --- | --- |
| 调用方 Session | `loop` 声明 | 已采用配置中的工具声明(每个 Session；仅交互式 leader 可用) | 配置；跨压缩存活 |
| 调用方 Session | `loop` 结果 | `ToolResult.content` | 批次结果位置；压缩后只剩摘要 |
| 目标分支 | `<dim-scheduler kind="scheduled-run" job="..." run="...">任务名</dim-scheduler>`，随后是作为用户内容的提示词 | 一条输入的原始标记块 + 用户文本 | 在其 `input/consumed` 位置；无 key，压缩后只能经摘要保留；若在切点前被消费，子分支会继承它 |
| loop 所在分支 | `<dim-scheduler kind="loop" loop="..." round="N"></dim-scheduler>`，随后是作为用户内容的提示词 | 一条输入的原始标记块 + 用户文本 | 在其 `input/consumed` 位置；无 key（§12） |

启动的 Session 是非交互的：Scheduler 处理函数拒绝模型的管理调用。任务与投递记录只经 `ToolResult.content` 到达调用模型；不存在把存储、定时器或诊断自动注入上下文的通路。

### 5.1 面向模型的文本

工具声明和输入 guide 有协议也有策略。描述与 guide 里的行为指引一起按 [model-facing prompts §8.1](../model-prompts.md#81-规则) 评测。

| 文本 | 类别与句子 |
| --- | --- |
| `loop` 声明与结果 | 协议。`start`、`update`、`stop`、`list`、日程形式、持久性、调用范围、下次到期与结束条件见 §12、A.2。 |
| 选择和结束 | 策略。等待本 Session 启动的后台命令用 `wait`，按时检查外部状态用 `loop`，工作完成后停止重复检查。用户设置的 Goal 在轮次结束时续行。 |
| 运行标记 | 协议：`dim-scheduler` 用 `scheduled-run` 标识任务投递，用 `loop` 标识轮次。两者都通过标记之后的用户内容传递提示词。 |
| 投递记录 | 协议：状态 `delivering`、`delivered`、`failed`、`lost` 与 `missed`，窗口、目标 Session 与分支，以及 `detail` |

在发布装配中对照原双工具基线与候选，预先固定时钟、外部结果、模型及推理设置、预算和评判者，两组按相同用户结果评分。A 十分钟后只查一次。B 每十分钟检查，第三轮构建结束时报告，此后不再查（旧版正确使用 `next` 同样得分）。C 每十分钟持续检查，超过有界期限仍有效并能在管理页看到。另测明确时区的 15:00 提醒、工作日 09:00 日报（复用已有 cron 场景）及本地后台测试完成后报告且没有遗留定时器。另记参数形式、持久性、调用结果及停止/续行步骤。主体 PR 按 §8.1 报告每组每例至少 20 次判分的计数、候选 token 成本和结论。

**退役的报告文本。** 退役报告种类会从 guide 条目(§5.2)中删除句子，该删除按 [model-facing prompts §4](../model-prompts.md#4-协议与策略) 逐句判定：

| 被删句子 | 类别 | 理由 |
| --- | --- | --- |
| "`<dim-scheduler kind="report" job="nightly-build" run="run-7f2">`: how that run ended." | 协议 | 命名标记种类与它开启的内容；该标记已不存在 |
| "job names the job, run names the run, in both." | 协议 | 说明两个标记携带的属性，而 "in both" 只在有两个标记时为真 |
| "In the report tag the body states the run's outcome and, when known, the session it ran in: the scheduler's account of how the run ended, information, not a request." | 协议 | 说明报告的主体与其信任类别；该主体已不存在 |
| "The report's last line is not part of that account: it is guidance on what to do next." | 协议 | 说明一个 Scheduler 输入已不再携带的主体的框架，而它所描述的指引行也随 `report_guidance` 一并消失 |

删掉的每一句都在说明运行时写什么、以及怎样读它。没有一句告诉模型该怎么工作，因此这次删除是协议变更：它随断言该条目的流程测试一起落地，不需要 §8.1 评估。声明自身已退役的策略句 "Inspect the old-to-new authority transition in the result." 已在上一次变更中随该过渡一起删除。

### 5.2 guide 条目

一个条目覆盖两种标记，其文本是代码([Prompt §5](Prompt.md#5-复现它的事实))：

```
<dim-scheduler kind="scheduled-run" job="nightly-build" run="run-7f2">: a scheduled job's saved prompt, delivered when the job runs. job names the job on a scheduled run and run names the run. In the scheduled-run tag the body is the job's name, and the message after the tag is the prompt saved for the job: the request this run carries out, in the operator's channel. A loop round is one of a loop's prompts, delivered when the loop is due; its attributes name the loop and the round. A recurring loop continues on its schedule until stopped or expired. Stop the recurring check when the requested work is complete.
```

guide 说明标记，并给出一条行为指引。

- "a scheduled job's saved prompt, delivered when the job runs" —— 任务标记的含义。
- "job names the job on a scheduled run and run names the run." —— 属性。
- "In the scheduled-run tag the body is the job's name, and the message after the tag is the prompt saved for the job: the request this run carries out, in the operator's channel." —— scheduled-run 输入的形状与其提示词到达的通道。
- loop 部分说明轮次身份和自动续行。完成工作后停止是策略（§5.1）。

它在形式与长度上遵循 exec 通知的条目(`<dim-notification>`，order 10，[WorkspaceTools](../../../architecture/rust-agent/plugins/WorkspaceTools.md#backgroundexec))：一条运行时通知，属性携带运行的标识符。

两种标记都携带该 guide 条目：Scheduler Session 部分在 `apply` 中注册一个 `dim-scheduler` 条目，作用域为 Session，接收任务或 loop 轮次的分支均使用本 Session 的条目([Prompt §6.2](Prompt.md#62-写入者))。

Scheduler 不写 `dim-scheduler kind="report"` 输入，因此没有条目描述该种类。在本次变更之前恢复的历史保留写下的任何这类块：没有任何东西重写历史，该标记只是一个没有条目描述的普通元素([model-facing prompts §6.1](../model-prompts.md#61-覆盖什么))。

## 6. 接口（摘要）

| 接口 | 种类 | 用途 |
| --- | --- | --- |
| `loop` | Session 工具，风险 `persistent_configuration` | 管理有界检查和持久任务（A.2） |
| `session.loop.*` | Session 方法 | 管理有界检查（§12.6） |
| `schedule.list/save/delete/set_enabled/run_now/history/watch` | `managementMethods`(进程，命名空间 `schedule`) | 运维方管理任务并读取投递 |
| 投递记录 | `schedule.history`；每个窗口一行；无 Session 通知(A.6) | 运行的持久结果 |
| CLI 入口 | `dimcode scheduled <verb>` 与 `/scheduled` 面板([管理界面](../cli-commands.md#管理界面)) | 运维方在终端经这些方法管理任务：面板每个任务一项，含开关、编辑、添加、删除、运行与历史；子命令是同一适配器，无 Session |
| `sessions` | 依赖(进程) | 向既有分支写输入；launch 目标则是无 starter 的策略、启动非交互 Session、停止与删除 |

## 7. 安全

两类操作仍为 `persistent_configuration`，沿用现有默认值（FullAccess 允许、WorkspaceWrite 询问、ReadOnly 拒绝）。显式工具规则保留原名。`start` 准入前，持久操作选 `schedule` 身份，有界操作选 `loop`。`update`、`stop` 由 owner 识别存储记录的种类，权限决定、审批和写入都绑定该种类、目标及记录。审批等待或管理端并发保存后，写入时复核范围。两个 owner 都识别同一无种类 ID 时，在变更前拒绝有歧义的请求。传入 ID 或 `persist` 标记不能选取较宽权限。合并 `list` 按两种 owner 各自的授权返回，相应授权仅能看到该种类。既有允许、拒绝规则无需改写。已投递的提示词按目标分支自身策略执行。

`list`、`update` 限调用分支。持久任务以当前 `effective_target`（含旧记录映射）为准，仅 `session` 目标有固定 Session/分支。已知 ID 时，同会话可跨兄弟分支 `stop`，回执及持久化的工具结果都只含身份、状态、时间。超出范围的 ID 不暴露记录或提示词。宿主范围管理、launch 目标、暂停、手动运行与完整历史保留在管理界面。

`schedule` 来源使用既有 [Settings 信任边界](../appserver/settings-service.md#7-安全)：用户拥有的持久配置是可信的。原生客户端使用 `schedule.*`；该 Rust 来源不经通用 `settings.read/update` 暴露。持久化文档可以提供 `target`、`created_by` 与旧字段；Scheduler 用这些声明值处理后继窗口。它们是配置，不是 Scheduler 捕获过分支策略的证明，而且这种形状根本不在保存时捕获策略。写入方负责文档的语义一致性，包括推进被改动任务的 `revision`；复用该修订的编辑不会被 A.5 的修订比较发现。用 `schedule.save` 获得 Scheduler 自己的校验与任务修订行为。

写入用户的完整文档是运维动作，可以改变所有任务及其目标；它比管理 `schedule.save` 更宽。任何项目来源都不能提供该权限。进程内插件仍然可信(AGENTS.md 规则 11)，不被 Settings 沙箱化。已记录的投递保留其目标与结果。不增加来源证明服务、签名、额外元数据存储、Settings 限制或核心协议。

### 7.1 Settings 来源

Scheduler 进程行在其 `apply` 中注册一个来源([Settings §3.1](../appserver/settings-service.md#31-来源登记))；Session 定义不注册它。

| 声明 | 值 |
| --- | --- |
| `source` | `schedule` |
| `userFile` | `schedule.json`；原生 profile 使用 Settings 既有的 `user/schedule` 行 |
| `projectFile` | 缺省：仅用户作用域，无项目作用域、无合并 |
| 文档根 | 含 `jobs`(数组，默认 `[]`)的对象。有启动覆盖时必须带有 `format_version: 2`，其余情况省略版本(§2.3)。任务字段与约束见 A.1/A.4 |
| 旧字段 | 存储的任务还可以携带 `mode`、`session_id`、`cwd`、`model`、`agent_id`、`policy`、`policy_cap` 与 `max_run_minutes`；它们按 §2.3 读取并映射，并由写入保留，任何保存都不写入其中之一(§2.3)。`max_concurrent_runs`(整数，最小 1，默认 4)保持可读，并仅因存储文档兼容而被任务写入保留；它不影响投递。无需用户可配置的并发字段或 `userOnly` 声明。 |

Settings 在边界处应用这些默认值并校验外部文档一次。非法文档是错误，不是空任务列表。来源只保存任务；A.7 的内层 v1 投递历史留在 `pluginFiles`。读取或修改该文档绝不结构性地重载包。

## 8. 规则检查

规则：[principles §1 与 §4](../../../architecture/rust-agent/principles.md)，[ADR 002](../../adr/002-plugin-scope.md) D1–D5。

| 规则 | 本文如何遵守 |
| --- | --- |
| §4.1 为他人状态写命令事件 | Scheduler 只经 `timelineContext.input` 写一条 `input/message` 改变目标分支；输入变成什么由 InputQueue 与 Loop 决定。launch 目标另用 `sessions.launch`、`stop` 与 `delete`，它们属于 Agents。 |
| §4.2 交接之后不收回 | Scheduler 永不撤回或停止已投递的输入。launch Session 只在其自己的停止时刻被停止，那是该 Session 创建的一部分。 |
| §4.3 只经 before 回调介入 | 不适用：Scheduler 不加入口检查、不加 before 回调；任务校验是所有者对其方法与工具的自有边界校验。 |
| §4.4 核心机制不承载业务含义 | Scheduler 使用既有工具、Settings、存储与 sessions 合同；投递策略归 Scheduler。 |
| §4.5 决策前读完整个批次 | 一条投递只依据自己的写入与查询回复决策，没有已发布前缀要读。A.3 的窗口规则每个节拍读一次完整任务文档。 |
| §4.6 模型上下文只持有已交接事件 | 已投递的提示词只作为目标分支已消费的输入到达模型；没有写入任何东西的窗口到达不了任何模型。 |
| §4.7 只用公开事件与服务 | 既有 `sessions`、`settings` 与 `pluginFiles`；规定的 `scheduleJobs` 归功能所有。不假定私有 Permission 读取或内部 AgentIndex 租约。 |
| §4.8 向机制所有者提出的需求 | §9 记录进程发布需求。§12.8 提出准入前选择权限身份的需求。 |
| §4.9 只有后续决策使用的事实进入 Timeline | 无 Scheduler Timeline 事件；任务留在 Settings，投递留在进程存储。 |
| §1 Capability 与 App Server 边界 | 进程插件拥有任务与投递；Session Capability 提供其工具。存储使用 `pluginFiles`；无 App Server 业务模块。 |
| ADR 002 D1 | 任务跨 Session(进程部分)；工具属于 Session(Session 部分)。 |
| ADR 002 D2 | 既有 Rpc 与 ToolRegistry 消费功能自有的方法/工具；无 wiring 插件或通知总线。进程行把其命名空间注册到 `managementMethods`；Scheduler 在包内实现自己的方法。 |
| ADR 002 D3 | 稳定的 `sessions` 隔离索引重载；C3 让核心不依赖可选行。可选工具行按 §1.1 的可用性约束声明其所有者依赖。 |
| ADR 002 D4 | 任务与任务上限是 Settings 业务来源 `schedule` 中的业务数据，在使用时读取；结构不变。 |
| ADR 002 D5 | 直接使用既有服务名/信封；区分规定的功能合同与绑定限制(§1.1、附录 G)。 |

## 9. 向机制所有者提出的需求

绑定使用的运行时装配入口(`AgentBuilder::optional_plugin`、`PluginRows` 与 `PartRegistry::register`)就是 §1.2 记录的既有入口。既有 C3/C4、S2、Settings 与 pluginFiles 机制仍是基线。另有两处命名了 Scheduler 旧归属的句子因本次变更而随之不成立，在同一变更中一并修正：[sessions 服务 §8.7](../appserver/sessions-service.md#87-删除运行用的-session) 与 [EventHub §10](EventHub.md#10-不在本设计内)。

### R1. 初始进程发布

- **受阻：** 启动恢复、定时器与恢复的停止定时器都是进程后台工作。[插件契约 §7.1](../plugin-contract.md#71-阶段)只为 Session 与分支部件定义了 Activated，因此 Scheduler 可能在 `AgentIndex` 仍在安装时调用 `timelineContext.lookup`。稳定门面回答 `reloading`；一次持久化尝试被消耗，健康的存储投递可能结算为 `lost`(A.6)，与 [S2 §17.1](../appserver/sessions-service.md#171-先装载持久所有权再发布索引) 的存储所有权验收相悖。
- **考虑过的既有机制：** `ServerControl` 持有确切就绪状态但属于 `internal(control)`；`AgentIndex` 属于 `internal(owner-api)`，`KeyedGate` 会让 Scheduler 随索引重载(S2 D1)；两阶段行装配改变每个可选行的启动；阻塞式或新的 `sessions` 回答改变 S2。它们都不能在不引入新消费者依赖或重试策略的情况下暴露进程发布。
- **需要：** 一个进程范围的数据面方法 `processActivity.activated() -> boolean`：每次宿主启动在必需进程行 Active 后开放时完成一次；启动失败或在观察前开始关闭时完成 `false`；行重载不重置。其共享服务目录名、`HostDispatch` 与原生绑定是同一操作、同一取消语义。它不携带业务含义、重试策略或存储。
- **影响：** 不改变 Timeline、事件、存储格式、Session 输入或 `sessions`；新增一个由既有就绪 watch 支撑的数据面方法。`hold`/`release` 准入合同不变。
- **所有者：** App Server 装配/生命周期(`ServerControl`)，由 Scheduler 消费，也可供有同样需求的其他进程部件使用。

## 10. 一次性提醒

对于「三小时后提醒我」，交互式 leader 在调用分支安排一次输入。

```json
{"action":"start","prompt":"Check the build.","schedule":{"after_minutes":180}}
```

带时区偏移的绝对 `at` 直接指定首个到期时刻。有界任务在 `due <= now < expires_at` 时从睡眠恢复，补发一次。持久一次任务适用 A.4，迟到满 60 秒记 `missed`，删除时释放名额。

### 10.1 升级兼容性

Scheduler 忽略旧的 `scheduler/wakeups.json` 并保留文件原字节，待执行记录不会产生输入。带有 `<dim-scheduler kind="wakeup">` 标记的已投递提醒，以及已保存的 `wakeup` 调用和结果，仍可通过 CLI 和 Web 的常规 Session 历史查看。升级测试使用原文件名、标记和工具名来验证这些行为。

## 11. 客户端变更通知

### 11.1 Session 通知

客户端通过 `schedule.list` 读取任务，通过 `schedule.history` 读取投递记录。

### 11.2 任务与运行

管理客户端通过发起调用的连接观察任务与投递的变化。`schedule.watch {}` 声明 `progress`，在观察期间保持调用打开，并把每一项作为该调用的 progress 发送：`management.progress {id, method: "schedule.watch", data}`，在回复之前写出，绝不会被回复扣住。每个观察从 0 开始编号：

| 项 | 时机 |
| --- | --- |
| `{seq: 0, kind: "watching"}` | 一次，在连接上的观察注册之后、任何变化能发给它之前 |
| `{seq: n, kind: "jobs"}` | `schedule` Settings 文档的一次写入提交：任务保存、删除、暂停/恢复；来自 `schedule` 来源的 `settings.changed` 事件 |
| `{seq: n, kind: "run", jobId, runId, state, terminal}` | 一条投递的记录改变：该次写入中记录经历的每个状态一项，按写入发生的顺序；`terminal` 恰在结束投递的状态上为 true：`delivered`、`failed`、`lost` 或 `missed` |

- 项只发给观察过的连接：没有广播，未观察的连接什么也收不到。
- 每个连接一个观察：同一连接上的第二次 `schedule.watch` 让前一个调用回答 `{}` 并接管，因此一次变化只发一项。前一个调用的 progress 在其回复处结束。
- 观察属于接纳它的那一代。调用按客户端看到的方式以三种之一结束：

  | 事件 | 打开的 `schedule.watch` 调用回答 |
  | --- | --- |
  | Scheduler 这一代卸载（重载、禁用、关闭） | `operation_interrupted`，由现有调用准入发出。客户端再次调用 `schedule.watch`；命名空间重载期间，该调用回答 `service_reloading`，可重试 |
  | 同一连接再次调用 `schedule.watch` | `{}`，新调用接管 |
  | 连接关闭 | `{}`，无人收到。断开本身不取消任何东西，因此处理器在 `caller.closed()` 上结束 |

- 观察以调用的回复结束，而不是以通知结束：被注入行的绑定被撤销时，rutis 取消消费者的代令牌，早于正在停止的这一代任何监听者或任务运行，此后它的 caller 一律回答 `gone`（A.2）。
- progress 是尽力而为：连接承受不了的投递会被丢弃，项可能丢失。每一项都带自己的 `seq`；缺口告诉客户端重新读取。
- 客户端规则：调用 `schedule.watch`，在 `seq: 0` 到达之后用 `schedule.list` 与 `schedule.history` 读取，从而关闭注册与读取之间的竞态；每收到一项就重新读取；遇到 `seq` 缺口就全部重新读取；收到 `operation_interrupted` 后再次调用 `schedule.watch`。`schedule.list` 与 `schedule.history` 才是真相。
- 不声明通知名：`hello.features` 与命名空间的其他方法一起列出 `schedule.watch`，这些项是该调用的 progress，不是通知。

## 12. Loop

模型通过一个工具安排一次检查、持续检查到工作完成或长期任务。有界轮次投给创建分支。持久定义在 Settings，投递记录在 `runs.json`。创建时 `persist` 选择 owner，以后用 `ToolResult.content` 中的 ID 找到原 owner。两种存储各自负责期限、配额及恢复。

### 12.1 记录

`scheduler/loops.json` 的有界记录升级到内层 **v2**，保留宿主 `{version, text}` 封套。在既有 `pluginFiles` 锁下验证完整 v1 文档后原子替换，可在中断后重试。坏文件、未知版本使行失败并保留原字节；旧版本拒读 v2。`schedule.json` 和 `runs.json` 保留格式。

| 字段 | 含义 |
| --- | --- |
| `loop_id` | 记录身份；工具与方法返回它 |
| `session_id`, `branch_id` | 目标；记录从不改变它们 |
| `prompt` | 每轮投递的文本（非空，至多 32 KiB，同 job prompt） |
| `cadence` | `once`（到期时刻取 `next_at`），或 `every` 的整分钟间隔和锚点 |
| `state` | `running`、`done`、`stopped` 或 `expired` |
| `next_at?` | 已安排的下一轮到期时刻 |
| `round` | 下一次投递携带的轮次，从 1 开始 |
| `delivering_round?` | 输入可能尚未结算的那一轮，写外部效果之前先持久化 |
| `expires_at` | 边界：创建 + 7 天 |
| `created_at`, `last_round_at?`, `stopped_reason?`, `settled_at?` | 规范 UTC 时刻；目标消失时 `stopped_reason` 写入错误码 |

一次输入已被接受时记 `done`。三个终态都按 `settled_at` 在结算七天后清理。迁移保留固定节奏、ID、目标、时间戳、轮次、待消费输入身份及已有终态。v1 活跃 `self_paced` 若有到期时刻，按原时刻转为 `once`；`waiting` 在迁移时结算为 `stopped`，原因为 `self_paced_retired`。已终止的 self-paced 及退役的 waiting 使用 `once` 且无 `next_at`，保留原有终态、原因及清理期限。若已有 `delivering_round`，先保留其 submission 身份走既有 lookup 结算，包括恢复期间到达期限的情形；活跃一次任务的输入已被接受就以 `done` 结算，只会出现一条输入；恢复保留已有终态。

### 12.2 每一轮都是一次投递

每轮都是一条经公共 `timelineContext.input` 写入的 `input/message`，`mode: queue`，投给开始该 loop 的分支，`submissionId` 为 `loop:<loop_id>:<round>`，首个原始块为 `<dim-scheduler kind="loop" loop="<id>" round="<n>">`。分支对每个身份只接受一次，因此重试幂等。目标自己的 InputQueue 与 turn 调度器决定这条输入变成什么：空闲分支起一轮，忙分支排在后面，与 job 投递完全相同（§3.2）。不调用其他任何东西，Scheduler 不读目标的 Timeline。

loop pass 与 job 窗口在同一个每秒 pass 中运行（§3.1）：读一次文件、取一次时钟、对它改动的记录至多写一次。`delivering_round` 在写任何外部效果之前持久化，因此重启后按 `timelineContext.lookup` 用同一 submission id 结算，而不是再写一轮（§A.6 对 job 投递的规则）。

用户 `/loop` 启动重复检查，带标记的首轮立即到期；模型 `start` 的首轮在指定时刻或完整间隔之后到期。模型回执给出实际首次到期时刻并说明只运行一次、重复到停止/到期，或长期运行。

### 12.3 自动续轮与更新

时钟推进 `every` 的窗口，模型无需续轮。上一轮输入尚在队列时跳过该窗口。睡眠后最多补一次，再移到首个将来窗口。有界 `update` 成功时重置已更改日程的锚点：`every_minutes` 等一个新间隔，`after_minutes` 从更新时计时，`at` 指定新时刻。仅改提示词保留下次到期时间。更新作用于以后的交接，已接受输入保留身份。更新不能延长原期限或复活已终止记录。持久任务保留 A.4 的锚点。

### 12.4 一次任务的期限

边界读一次时钟，将正整数 `after_minutes` 换算为绝对 `at`。两种形式均指将来时刻。有界创建与更新要求 `due < expires_at`；越界返回 `loop_invalid` 并说明持久选项。评估时 `now == expires_at` 即过期。期限前恢复只补一次。持久任务按 A.4。

### 12.5 边界与结果

| 情形 | 记录 | 它说明什么 |
| --- | --- | --- |
| 一轮的输入已发布 | `round` 前进，无未结算项 | 分支接受了这一轮一次 |
| 一次输入已被接受 | `done` | 分支可稍后消费 |
| `stop`，来自工具或客户端 | `stopped` | 第二次 stop 报送已结算记录且不写入 |
| 过了 `expires_at` | `expired` | 不重放 |
| 目标消失（`session_closed`、`branch_missing`、`branch_ended`） | `stopped` 并带 `stopped_reason` | 写入失败；loop 需要新目标 |
| 一轮的 turn 失败 | 不变 | loop 是时间安排，不是这一轮工作成果的裁判：下一轮照常到达，由模型决定是否停止 |
| 一个 Session 已有八个存活 loop 时 start | 存活 8 个时 `loop_limit` | 边界统计存活记录 |

**D5 单独实现**持久固定目标任务的忙时检查，定时窗口和 `run_now` 均适用。交接在途仍用 `previous_delivery_unsettled`。否则取同一 job 在同一有效 Session/分支上最近接受的 input ID，经目标公开 `inputQueue.pending` 判断是否尚未消费。若在队列中，窗口记 `missed`、`detail: previous_round_pending`，不向分支写入。消费后，下个有效窗口正常投递。其他 job、一般排队输入、已更换的目标、每次新建 Session 的 `launch` 均不触发该检查。读取失败不能证明分支空闲。即使连续超过 100 次 `missed` 后重启，也要保留带有检查所需 ID 的已接受投递；无需该证据后释放额外保留，常规历史仍按 A.7 限制。

### 12.6 接口

| 接口 | 种类 | 用途 |
| --- | --- | --- |
| `loop` | 用 `toolRegistry` 注册的工具（Session），risk `persistent_configuration` | 模型开始、更新、停止、列出任务（A.2） |
| `session.loop.start` | `sessionMethods`（命名空间 `session.loop`），mutating，`interruption: drain` | 客户端开始一个 loop |
| `session.loop.list` | `sessionMethods`，non-mutating，`interruption: report` | 客户端读本分支的 loop |
| `session.loop.update` | 新 mutating 方法，`interruption: drain` | 改本分支有界任务的日程或提示词 |
| `session.loop.stop` | `sessionMethods`，mutating，`interruption: drain` | 客户端停止一个 loop |
| Session 通知 | `{source: "Scheduler", kind: "loop", data: {branchId, loopId, state, round, nextAt?}}` | 记录已变更；`session.loop.list` 是真相 |
| `loops` | 进程组数据面，注册为 shared，在 `host_key("loops")` 提供 dispatcher | `start`、`update`、`list`、`stop`，即 Session 部分调用的 owner 操作；投递 pass、恢复与 `settle_delivering` 保持内部 |

工具与方法对非交互 Session 和 Collaboration member 一律拒绝。`session.loop.start` 与 `session.loop.list` 作用于所命名的分支；省略 `branchId` 时到达该 Session 的默认分支，`loops` 数据面中命名了 Session 但未命名分支的请求也一样(timeline branches §20.22)，每个请求读取一次。一轮的工具由目标分支自己的 Permission 状态授权；loop 不携带 policy，也不预批准任何东西。记录是 Scheduler 自己的业务存储，工具与方法都通过同一 typed 服务访问它：Session 部分用 `names.key()` 声明 `loops` 并直接调用原生 `Loops` 绑定，其他语言通过 `loops` 数据面访问同一 owner 操作。投递 pass、恢复与 `settle_delivering` 不在该面上。

原公开 RPC 为 `session.loop.start/list/stop`。新增 `session.loop.update {branchId?, loopId, schedule?, prompt?}`。`start` 接受 `schedule` 或旧可选 `everySeconds`，同时传入时报错；旧间隔保留向上取整到整分钟及范围检查。两者均省略时为十分钟。客户端重复任务的首轮立即到期；客户端与模型显式一次日程都按请求时刻投递。进程 `loops.next` 及模型 `next` 退役。回放和 CLI/Web 摘要保留旧工具调用、结果和标记。工具结果在 §7 范围内给出 ID、状态、下次时间和有上限的 prompt 预览（4 KiB，带 `prompt_truncated`）。

`/loop` 的读法：`/loop` 打印用法与本分支的 loop，`/loop <prompt>` 开始每十分钟一次的 loop 并在回执中写明间隔，`/loop <interval> <prompt>` 开始固定节奏，`/loop stop [id]` 停止一个。间隔只在行首且能解析时才算，否则整行都是 prompt。

### 12.7 规则检查

| 规则 | 本节如何满足 |
| --- | --- |
| §4.1 改动他人状态的指令事件 | 一轮是一经 `timelineContext.input` 写入的 `input/message`；由 InputQueue 与 Loop 决定它变成什么 |
| §4.2 交接后不撤回 | Scheduler 从不撤回已投递的一轮 |
| §4.6 模型上下文只含已交接事件 | 一轮只作为目标分支已消费的输入进入模型 |
| §4.9 只有后续决定用到的事实进入 Timeline | 没有 loop 事件；记录在 Scheduler 自己的存储里 |
| ADR 002 D1 | loop 跨 Session 且必须比客户端活得久，因此记录与 pass 属于 process 部件；工具属于 Session |

### 12.8 向机制所有者提出的需求

现有 Permission 按声明工具名处理显式规则。Scheduler 处理函数在准入之后运行，不能自行授予另一身份的权限。ToolRegistry/Permission 所有者需要在执行前判定适用的已有身份，并在审批、执行期间绑定该身份（§7、#2388）。与 [#2399 的 R5](https://github.com/arcships/dim/pull/2399#issuecomment-7274110253) 协调准入前选择权限身份的需求。其审批例与 Scheduler 的父工具拒绝规则不同：拒绝 `loop` 约束有界操作，持久操作仍以 `schedule` 判定。优先复用能表达该契约的既有准入和授权；若需扩展，只允许注册贡献自身拥有的身份，模型参数始终不可信。对 Timeline 排序、批次、中断和回放无影响。其余 §4 及 ADR 002 条目见 §8。

## 附录 A. 接口细节

### A.1 记录

| 记录 | 字段 |
| --- | --- |
| Job | `id`、`name`、`schedule`(A.4)、`prompt`(文本 ≤ 32 KiB)、`target`(`session` \| `launch`，A.2/§2.1)、`enabled`、`enabled_at?`(恰在 enabled 时必需)、`revision`、`created_by`(`user` \| `tool{session_id,branch_id}`；创建来源)、`disabled_reason?`(`{code, at}`；`code` 为 `session_closed`、`branch_missing` 或 `branch_ended`) |
| 任务目标 `session` | `session_id`、`branch_id`(已存行省略时为 `"main"`；新保存省略时记录该 Session 的默认分支)、`input_mode?`(`queue` \| `steer` \| `append`；默认 `queue`) |
| 任务目标 `launch` | `cwd`、`agent_id?`(一个 Agent profile；缺省为默认 profile)、`policy?`(可选预设)、`max_run_minutes?`(默认 60，A7)、`model?`、`reasoning_effort?`(§2.1) |
| Delivery | `run_id`、`job_id`、`window`(时刻或 `manual`)、`state`(§2.2)、`session_id?`、`branch_id?`、`input_event_id?`、`submission_id`、`deadline_at?`、`created_at`、`ended_at?`、`detail`、`attempts?`、`released?`、`job_revision?`。时间戳使用 UTC `YYYY-MM-DDTHH:mm:ss.sssZ`，恒为三位小数，因此时间顺序与字典顺序一致。 |

所有者报告的每个任务——`schedule.list`、`schedule.save` 与 `schedule.set_enabled` 的回复，以及 `scheduleJobs` 的结构化记录——都在结构化调度旁携带 `schedule_text`：由所有者从该调度派生的一行文本。它既不存储，也不被保存接受，因此无法构造 cron 或 `at` 调度的客户端渲染这段文本，绝不写入替代值。结构化 `schedule` 仍是唯一的写入形状(A.3、A.4)。`schedule.history` 返回投递记录，不带任务记录，因此不带 `schedule_text`。

| `schedule` | `schedule_text` |
| --- | --- |
| `{"cron": "*/30 * * * *", "tz": "Asia/Shanghai"}` | `cron */30 * * * * in Asia/Shanghai` |
| `{"cron": "*/30 * * * *"}` | `cron */30 * * * *` |
| `{"every_minutes": 30}` | `every 30 minutes` |
| `{"every_minutes": 1}` | `every 1 minute` |
| `{"at": "2030-01-01T00:00:00Z"}` | `at 2030-01-01T00:00:00Z` |

cron 字段是存储表达式按空白分隔的词元以单个空格连接，因此存储的换行、制表符或回车不会让显示变成多行；`schedule.cron` 本身保留存储文本。时区是存储的 `tz` 原样。`at` 时刻是 `schedule.at` 序列化所得的规范 UTC 形式，因此带偏移的输入按 UTC 读出。文本为固定英文：不随客户端区域、任务的启用状态、下一窗口或最近一次投递变化。`schedule_text` 始终出现在报告的任务上；携带它的保存会作为未知字段被拒绝。

投递状态：`delivering`、`delivered`、`failed`、`lost`、`missed`。终态投递带 `ended_at`；`delivering` 记录不带。`delivered` 同时需要 `input_event_id` 与目标身份；`launch` 投递还带 `deadline_at`。`missed` 记录不带目标也不带输入。`session_id` 与 `branch_id` 同时存在或同时缺省。`submission_id` 为 `scheduler:<run_id>`。`delivering` 记录可携带 `attempts`，即已为它进行的 `timelineContext.lookup` 尝试次数；第一次尝试之前它缺省，读作零。记录可在 launch 来源上携带 `released: true`(A.7)：记录保留其记录的 `session_origin: launch`，不再携带对该 Session 的删除权威。`released` 只在该记录的 `session_origin` 为 `launch` 时有效；来源为其他值或缺省的记录携带它即为非法数据。本次变更写入的投递还会记录 `job_revision`，即它到期时所依据的任务修订号(A.7)。

本次变更之前保存的任务还可能携带 `mode`、`session_id`、`cwd`、`model`、`agent_id`、`policy`、`policy_cap` 与 `max_run_minutes`。它们按 §2.3 读取并映射，由每次写入保留，永不被报告；任何保存都不写入其中之一。因此任务不存储任何被捕获的权限：它命名的唯一预设是 `target.policy`，由 `sessions.launch` 在启动时刻按当时的上限收拢(§3.3)。存储的 `enabled_at` 保持其含义：成功的 Settings CAS 在创建即启用或从禁用转为启用时把它设为该次保存的 UTC 时刻；禁用会移除它。已经启用的保存保留它，包括计划编辑。直接本地配置遵循同一不变量；没有 schema 默认值，也不在加载时以当前时间替换。

投递历史为每个现存任务保留最近 100 条终态投递，另加 `delivering` 记录以及命名 launch 自有 Session 的最后一条记录；D5 还保留检查当前目标待消费输入所需的投递（§12.5、A.7）。Settings 来源 `schedule` 保存一份含 §7.1 旧字段说明的任务文档。Settings 在写入时与读取持久数据时应用 Scheduler 的文档默认值与校验；Scheduler 直接使用交付的任务。任务写入是 Scheduler 对那份文档的类型化写入，按其修订做 CAS，因此工具与管理保存绝不会静默互相覆盖；这不对其他客户端/文件写入做认证(§7)。`Job.revision` 是所选任务的修订，由 Scheduler 在每次任务变更时推进。它与 CAS 使用的 Settings 不透明文档修订不同。投递记录使用既有 `pluginFiles` 事务(A.7)。

以下字段携带重启后需要的事实。它们属于那些既有记录；不引入单独的所有权存储或 scheduler 状态文档。

| 字段 | 生产者与不变量 | 消费者 |
| --- | --- | --- |
| `Job.enabled_at` | 成功的 Settings CAS 按上述规则设置。 | A.4 的 `every` 锚点；重载保留其相位。 |
| `Job.disabled_reason` | 投递以目标消失类代码结算为 `failed` 时与 `enabled = false` 一同写入(§A.3)；一次保存或重新启用任务会清除它。 | `schedule.list`，让客户端显示任务为何停止。 |
| `Delivery.deadline_at` | 与 launch 目标的 `delivering` 记录一同设为 `created_at + snapshot.max_run_minutes`；保留在 `delivered` 记录上。 | §3.2 的停止定时器，包括重启之后。启动与准入时间计入该上限。 |
| `Delivery.session_id`/`branch_id` | launch 目标在写入输入之前与启动回复的 `policy` 一同持久化；`session` 目标在接受时持久化。 | A.7 的所有权：只有 Scheduler 自己成功 `sessions.launch` 记录下的 Session 才会被删除。 |
| `Delivery.input_event_id` | 已发布回执，或确认输入的 `lookup` 回复。 | 投递是否为 `delivered`；恢复绝不为其记录再次写入。 |
| `Delivery.attempts` | 查询通道在发送查询之前持久化递增后的计数，遵循“在进行任何 `sessions` 调用之前释放文件事务”的规则；在持久化与查询之间崩溃仍计入该次尝试。 | 下一个查询通道，包括重启之后，读取存储的计数：已达上限的计数在发送任何查询之前把记录结算为带 `detail: lookup_budget_exhausted` 的 `lost`，第五次不带事实的回答把它结算为 `lost`(§3.1)。 |
| `Delivery.released` | 由改变目标的保存、删除或重新推导释放的保留期通道设置在 launch 来源记录上；记录保留其记录的来源。 | A.7 的删除权威：已释放记录不拥有任何 Session，与任何其他记录一样被保留并报告；较早构建把该文件整体拒绝为非法数据。 |
| `Delivery.job_revision` | 记录窗口时写入：产生该投递的那次读取所见的任务 `revision`。 | 目标消失的禁用把它与即将写入的文档比较(A.3)；没有该字段的记录永不禁用其任务。 |

### A.2 工具 `loop`

`loop` 准入交互式 leader（§7）。模型 `schedule` 声明退役，既有权限身份和管理方法保留该名。声明构建无 I/O，工具终态事实由 ToolExecutor 写入。

规定的 `scheduleJobs`，进程作用域：`call(JobRequest): async -> JobReply`，其中 `JobRequest = {action, job_id?, job?, enabled?, limit?, caller: {sessionId, branchId, cwd}}`，`JobReply = {content: string, records: JSON}` 或附录 C 的 `{code,message}`。调用方分支是 create 保存的投递目标。其依赖绑定遵循 §1.1；包实现这个插件自有业务服务。

| 动作 | 参数 | 结果 |
| --- | --- | --- |
| `start` | `prompt`、`schedule`、`persist?` | 默认有界；`persist: true` 将 job 保存到调用分支并返回其 ID，由 prompt 在 job 名上限内派生显示名。 |
| `update` | `loop_id`、`schedule?`、`prompt?` | 至少改一项，保留目标、种类和其余字段。 |
| `stop` | `loop_id` | 结算有界任务；持久任务删除 job 并释放名额。 |
| `list` | — | 返回范围内任务的种类、状态、时间和最近一次 job 投递（§7）。 |

持久操作经已有 `scheduleJobs` owner。工具创建的 job 投至调用 Session 和分支，模式 `queue`。每个 Session 的工具 job 限 16 条（含已停用）。管理端可选目标、模型、策略并手动运行、启停或查完整历史。有界操作经 `loops`（§12.6），每个 Session 最多 8 个活跃 loop。

把任务与投递 id、以及模型后续动作所需的全部记录放进 `ToolResult.content`。`structuredContent` 只用于持久化/UI。校验失败返回 `isError`，不把服务/协议失败伪装成成功结果。声明给出 A.4 的可用形式。有界日程非法时返回 `loop_invalid` 并给出所需形状；持久操作被拒绝时，指出 owner 错误和相关参数。被拒绝的创建和更新不写入任何内容。工具列表省略提示词正文。其他任务结果使用至多 4 KiB 的 UTF-8 提示词预览与显式 `prompt_truncated` 标志；任务名至多 256 字节，运行原因至多 512 字节。任务与投递身份留在 `content`，管理保留完整数据，模型调用的结构化结果也按 §7 隐去跨分支内容。这些是逐字段上限；列表输出仍随任务数量增长。

`scheduleJobs`、`loops` 数据面接收位置参数中的请求及可选取消信号或 Promise，格式错误返回约定的数据错误。取消或丢弃读取会结束其等待。已交接的修改操作在进程 owner 的任务跟踪器中完成结算及通知，调用方离开后仍完成，已提交的写入保持提交。交接前取消返回 `cancelled`，不写入。原生绑定共用 owner 操作，直接保留类型化结果。

### A.3 管理方法

命名空间 `schedule`，用 `managementMethods` 注册：其声明列出下面的方法(除 `list`、`history` 与 `watch` 外都是 `mutating`)；其 `call(MethodCall, cancelled, progress): async -> MethodReply` 分发它们。参数与结果是 JSON 对象；错误是带附录 C 业务代码的 `{code, message}`。Rpc 负责它们的 JSON-RPC 错误映射。`schedule.watch` 声明 `progress` 而不声明通知(§11.2)。

| 方法 | 参数 | 结果 |
| --- | --- | --- |
| `schedule.list` | `{}` | `{jobs, launch_model_overrides: true}`。任务带有 `next_window` 与最近一次投递。空列表也会报告该标志，旧版回复省略它。保存任一覆盖都要求宿主具备模型目录，否则返回 `schedule_invalid`(§2.1) |
| `schedule.save` | `{job, revision?}` | 规范化记录形状的已保存任务；新任务需要 `name`、`schedule`、`prompt` 与 `target`，更新在省略 `target` 时保留存储的目标；可选 `revision` 检查 `Job.revision`，内部写入同时使用 Settings 文档 CAS；任一冲突 → `schedule_conflict`。保存清除 `disabled_reason`。 |
| `schedule.delete` | `{job_id}` | 从 Settings 移除任务；按 A.7 退役其终态投递与 launch 自有 Session。已在运行的 launch Session 运行到其停止时刻(A14)；旧 `reuse` 任务启动的 Session 随任务一起删除，任务只是复用的 Session 永不被删除。 |
| `schedule.set_enabled` | `{job_id, enabled}` | 暂停/恢复。启用会清除 `disabled_reason`。 |
| `schedule.run_now` | `{job_id}` | 它为手动窗口记录的投递：`run_id`、`job_id`、`window`、`state`、`detail`、`created_at`、`ended_at`、`submission_id`，以及 A.1 定义的、该投递实际具有的可选字段。它为手动窗口记录自己的投递，有它自己的 `run_id` 与 `window`，绝不返回定时器路径的记录；被 §3.1 重叠规则跳过的手动窗口返回那条 `missed` 记录 |
| `schedule.history` | `{job_id, limit?}` | 投递，新的在前 |
| `schedule.watch` | `{}` | `{}`。注册调用连接的观察并在观察期间保持打开（§11.2）；同一连接的第二次观察让前一个调用回答 `{}` 并接管 |

`schedule.save` 是唯一能设置 `launch` 目标的入口，也是唯一能设置 `agent_id` 与 `policy` 的入口。`launch` 目标的 `cwd` 必需；`session` 目标的 `session_id` 必需，保存省略 `branch_id` 时记录该 Session 当前的默认分支。`policy` 预设在保存时原样存储；`sessions.launch` 在启动时按实时宿主上限收拢它，投递记录 Session 实际收到的策略。

以 `session_closed`、`branch_missing` 或 `branch_ended` 结算为 `failed` 的投递还会禁用任务：同一次 Settings CAS 设置 `enabled = false`、清除 `enabled_at` 并存入 `disabled_reason = {code, at}`。`schedule.list` 报告它；一次保存或 `set_enabled(true)` 会清除它。因其他原因 `failed` 的投递让任务保持启用。这次禁用是必需的状态，不是尽力而为的备注：输给并发写入的 CAS 会针对当前文档重试，只要任务仍命名该投递的 Session；替换目标的一次保存结束这份依据；读取或写入失败则留给定时通道，由它从任务最新的终态投递读回这份依据。这份依据归属于投递到期时所依据的任务修订号：每条投递记录该修订号，禁用写入在即将改动的文档上判断，且每次尝试(包括 CAS 重试)都判断，只有任务存在、处于启用、仍命名该投递的有效目标且带有该修订号时才禁用。否则依据已被取代：什么都不禁用，终态记录按原样留在 `schedule.history` 中。没有该修订号的记录——本次变更之前写入的记录——无法证明其依据仍然有效，永不禁用任务。当必需的禁用持续写入失败时，这次读回让任务留在窗口路径之外，任务不记录新窗口：任务在意图上已被禁用，向已消失的目标投递只会增加失败。

进程行的 `schedule` 命名空间(§1.3)使用既有方法准入：`list`/`history`/`watch` 是 `report`；变更是 `drain`，因此已接受操作在卸载前结算。Rpc 对 Pending/重载中的所有者返回 `service_reloading`，对 Failed/Unresolved 所有者返回 `service_unavailable`，在禁用/缺失时返回 `unknown_method`。

### A.4 调度格式

模型 `start` 和 `update` 提供 `schedule` 时恰选一种形式。有界任务接受 `{after_minutes: n}`、`{at: instant}`、`{every_minutes: n}`。cron 或越界的一次时刻报 `loop_invalid` 并提示持久选项。持久任务接受上述三种及 `{cron, tz?}`，`after_minutes` 在保存前换成 `at`。job owner 和管理方法沿用以下存储形式。

| 种类 | 形式 | 规则 |
| --- | --- | --- |
| `cron` | `{cron: "m h dom mon dow", tz?: IANA}` | 五字段，支持列表、区间、步长；`tz` 缺省为控制节点时区；DST 空档时刻跳过，重复时刻只触发一次 |
| `every` | `{every_minutes: n}` | `n` ≥ 1；窗口在 `anchor + k·n`（k ≥ 1），锚点为 `Job.enabled_at`(A.1)：首个窗口在任务保存或启用后一个间隔，因此保存时不投递任何东西，立即运行用 `schedule.run_now` |
| `at` | `{at: RFC 3339 时刻}` | 一个窗口；触发或错过之后任务被禁用 |

调度必须恰为上述对象中的一种；拒绝混合形式和未知字段。例如：

```json
{"cron": "*/30 * * * *", "tz": "Asia/Shanghai"}
{"every_minutes": 30}
{"at": "2030-01-01T00:00:00Z"}
```

`every_minutes` 是正整数。cron 形式省略 `tz` 时使用宿主本地时区，而非 UTC。`at` 值包含 UTC 偏移量（`Z` 或显式偏移量）。已启用的 `every` 任务总带 `enabled_at`，即窗口计数的保存或启用时刻：新任务与重新启用的任务首窗都在一个间隔之后；保持启用的保存或调度编辑不移动它(A.1)。

固定分钟间隔优先使用 `every_minutes`，所选时区中的日历时间使用 `cron`，特定时刻的一次投递使用 `at`。

粒度一分钟(A1)。间隔之后只考虑最近的到期窗口：在其实刻 60 s 内被观察到就触发(A2)；否则一条 `missed` 记录概括这一段。更早的窗口永不重放。定时器在每次节拍与唤醒时求值墙钟，因此挂起的时间永不补做。

### A.5 Timeline 与 Capability 机制

一条投递只经写入一条输入接触 Timeline 一次；Scheduler 从不读它。下面的步骤就是全部机制，两种目标都适用。

| 步骤 | 路径 |
| --- | --- |
| 触发 | 定时器任务为每个启用任务计算下一个窗口；窗口到期时应用宽限与启用规则，并以新的 `run_id` 持久化 `delivering` |
| Session 目标 | `timelineContext.input {sessionId, branchId, mode, submissionId:"scheduler:<run_id>", rawBlocks:[{text:"<dim-scheduler …>…</dim-scheduler>"}], content:[{type:"text",text:prompt}]}` → `{inputId,sequence}`。标记文本在 Scheduler 的外部输入边界构造/转义；S2 接受 `RawBlock {text,key?}`，而不是结构化的标记对象。 |
| launch 目标 | `sessions.launch {agent?, cwd, policy?, origin, title}` → `{sessionId,policy}`，其中 `origin` 为 `"automation"`、`title` 为 `job.name`。Agents 选择 profile 的模型并按实时上限收拢策略；Scheduler 不解析这两者。在 `delivering` 记录上持久化 Session 身份与回复中的 `policy`，起它的停止定时器，然后向该 Session 的 `main` 分支写入同一形状的输入。除此之外什么都不调，之后也不跟随该 Session。 |
| 结算 | `{inputId,sequence}` → `delivered` 并带 `input_event_id`。确定性拒绝 → `failed: <code>`；目标消失类代码同时禁用任务(A.3)。 |
| 不确定回复 | `reloading`、`publication_unknown`、`ambiguous` 或传输失败 → `timelineContext.lookup {sessionId,branchId,submissionId}`(§A.6)。 |
| 错过 | 超过宽限的窗口记为一条 `missed`；不启动、不写输入。 |
| 停止 | launch Session 由记录自己的停止定时器在 `deadline_at` 停止；记录保持 `delivered`(§3.2)。 |

被接受的任务快照是为该窗口从 Settings 读取的 `Job` 值。每个窗口只发生一次写入，因此除了文档读取与分支自己的 `submissionId` 规则之外，没有复核、CAS 或绑定来保护它：在投递期间落地的保存只影响后续窗口。

### A.6 运行结果投递

Scheduler 不向任何 Session 投递运行结果、不写报告输入，也不发送通知。一次投递的结果就是它的记录：`schedule.history` 读取它(A.7)，`schedule.watch` 流式送出它的状态变化(§11.2)。本节定义每条已结算记录的含义，以及不确定写入如何被解决。

| 情况 | 记录 | 它说明什么 |
| --- | --- | --- |
| 输入已发布 | `delivered` | `input_event_id` 是回执；分支只接受过一次该提示词 |
| 目标拒绝 | `failed: <code>` | 没有写入，或没有创建 Session；`detail` 携带代码 |
| 目标已消失 | `failed: session_closed` / `branch_missing` / `branch_ended`，且任务被禁用 | 没有写入；任务需要新目标 |
| 回复丢失而查询找到了输入 | `delivered` | 查询的 `{inputId,sequence}` 确认了那一次写入 |
| 查询回答 `unknown`、`reloading`、`ambiguous` 或传输失败 | 记录保持 `delivering`；该回答计入上限的一次尝试，且计数在查询之前持久化到 `attempts` | 回答不携带事实：`unknown` 可能意味着尚未提交(§3.1)。在记录未结期间不尝试第二次写入 |
| 第五次不带事实的回答 | `lost`，带命名该回答的 `detail` | 结果未在上限内确定；记录是终态且可清理(A.7) |
| 该任务仍有 `delivering` 投递时窗口到期 | `missed: previous_delivery_unsettled` | 不写输入；该窗口不重试，记录可清理(A.7) |
| 守护进程错过了窗口 | `missed` | 不启动、不写输入 |

恢复绝不重写已结算记录，也绝不重发窗口。在持久化 `delivering` 与输入回复之间崩溃，由下次启动时的 `timelineContext.lookup` 结算；在 launch Session 已创建、其身份尚未记录时崩溃，会留下一条没有记录命名的 Session(附录 F 的已知限制)，而它的记录不命名任何 Session，因此没有查询能到它，它以 `detail: launch_reply_unknown` 结算为 `lost`。查询总是以该趟开始时其记录持有的身份为目标，因此 launch 回复在调用方自己的快照过期之后才到达的投递，会对 launch 出的 Session 对账，而不是凭过期的副本结算为 `lost`。携带其 Session 的 launch 记录以任何状态恢复其停止定时器，`delivered`、`lost` 或 `failed` 皆可：定时器就是记录携带的 `deadline_at`，它属于被 launch 的 Session，直到保留期移除该记录为止(A.7)。每条 `delivering` 记录每个定时器节拍查询一次，总共至多五次，跨重启累计。`accepted` 回答把它结算为 `delivered`；第五次不带事实的回答把它结算为 `lost`(§3.1)。恢复会在查询任何东西之前，把存储的 `attempts` 已达上限的记录结算为带 `detail: lookup_budget_exhausted` 的 `lost`。每个节拍在查询之前持久化递增后的 `attempts`，因此在两次尝试之间崩溃不会重新开始计数。“未结期间永不被清理”因此仍然成立，同时有了上限：目标持续失败的任务，既不会无界增长记录，也不会写两次。

初始进程发布不是查询回答。在 `processActivity.activated()` 完成之前，恢复不发送查询，也不持久化尝试，因此存储记录保持原样。发布之后，来自所有者代次停止或加载的 `reloading` 回答是真实回答：它按本节所述计入上限，包括第五次回答结算为 `lost`。

### A.7 运行存储与保留期

进程所有者打开一个 `pluginFiles` 作用域，使用 `scheduler/runs.json`(相对宿主授权根)。其文本是一份 JSON 文档 `{ "version": 1, "runs": [Delivery] }`，`Delivery` 定义见 A.1。宿主的 S10 `{version:1,text}` 信封是另一层：Scheduler 只提供内层 JSON 文本，从不读写该信封本身。任务仍只存于 Settings；一条投递记录任务身份与该窗口做了什么，而不是另一份可编辑的任务配置。

内层 v1 不变并保留旧字节：它解码 `state` 为本文状态之一的投递，也解码本次变更之前写下的状态名——`skipped`、`submitted`、`running`、`completed`、`cancelled`、`timed_out`、`lost`、`launching`——按它们写入时的不变量。新记录使用 §2.2 的词表并省略不再适用的字段。没有迁移过程重写该文件，版本保持 1，因为没有已写记录改变含义。投递还可以携带 `attempts`，即已为它进行的 `timelineContext.lookup` 尝试次数。该字段是增量且可选的：缺少它的记录读作零，重启后的第一个查询通道就是第一次尝试。本次变更之前写入的状态中没有 `delivering`，因此更早构建的存储记录绝不会缺少该字段。投递还记录它到期时所依据的任务修订号 `job_revision`；没有该字段的记录无法证明其依据仍然有效，永不禁用其任务(A.3)。

文件缺失意味着没有投递历史。在这个持久化边界上，拒绝畸形 JSON、缺失或未知版本、非法记录字段与重复 `run_id`。不自动重置、重写、备份或迁移非法字节。读取时校验一次，之后直接传递类型化记录。已提交格式的变更需要新的内层版本与明确的兼容决定。旧读取方把不认识的字段或状态视为非法数据并拒绝写入([runs.rs](../../../../crates/dim-agent-scheduler/src/runs.rs))；因此本设计写出的文件在降级时以 `invalid_data` 被整体拒绝，绝不会被静默丢弃或重置，`attempts`、`released` 与 `job_revision` 和状态 `delivering`、`delivered` 一样属于这一类。版本保持 1，因为没有已写记录改变含义；降级可读性不在提供范围内。任务文档遵循同一规则：本设计保存的任务携带 `target`，因此不认识该字段的较早版本的读取器会拒绝整个文档，保留其字节，只有 Scheduler 在升级前不可用；不提供任务文档的降级可读性，旧构建拒绝它而不重写。

每次投递转换使用既有 `scope.withLock` 读/改/`file.replace` 事务。`delivering` 记录先于输入或 launch 的输入持久化；在进行任何 `sessions` 调用之前释放文件事务。不增加 JavaScript 互斥、存储服务、日志或会成为另一权威的内存副本。读取或替换失败会停止新的投递并暴露存储失败；它不是空历史，也不是已确认的转换。清理停止新窗口、结算自有操作与待写记录，然后关闭文件作用域。

保留期遵循 [S2 §8.7](../appserver/sessions-service.md#87-删除运行用的-session)。D5 另保留 §12.5 检查当前目标所需的已接受投递。按 `ended_at` 为每个现存任务选择最近 100 条终态投递，以 `run_id` 作为稳定次序，并保留所有 `delivering` 记录；A.6 限制了它保持未结的时长，因此本设计写出的每条记录最终都会成为终态并可被清理，包括在恢复时计数耗尽的那条。本次变更之前写入的非终态记录——`submitted`、`running` 或 `launching`——按原样解码并保留：没有东西结算它，最近 100 条终态选择永远不会选中它，它也永不被清理。这以这类记录的数量为上限，拥有它们的任务是仅草稿期的旧任务(#317)。launch 投递的停止定时器在记录存在的整个期间从 `deadline_at` 运行，因此停止时刻未到的记录不可被清理；这是在线 I/O 所有权，不是持久化的待办状态。

只有来自 Scheduler 自己成功 `sessions.launch` 回复的 Session 身份才会被删除。`session` 目标指向的 Session 永不被删除，投向 `session` 目标的投递所命名的 Session 同样如此。旧 `reuse` 任务启动的 Session 仍归该任务所有：删除任务会删除它，而改变该任务目标的保存会转而释放它。释放是在记录本身上退役所有权：在其可选字段中设置 `released` 标志，记录保留其记录的 `session_origin: launch`，每条记录保留原位置，`schedule.history` 展示相同的投递，已释放记录与任何其他记录一样被保留并报告，较早版本的读取器会把携带 `released` 的文件整体拒绝为 `invalid_data` 且不重写。保留期通道还会从文档重新推导释放——目标已设置且遗留 `reuse` 绑定命名某 Session 的任务会释放该 Session 的 launch 记录——因此自身释放写入失败的保存会在下一趟自愈；删除在任务离开文档之前释放。该规则只覆盖旧 `reuse` 绑定——唯一命名 Session 的遗留字段：旧 `create` 或工具保存的任务没有这种绑定，其 launch 来源记录遵循普通保留规则。运行记录决定是哪一个 Session(§2.3)：记录带 launch 来源的 Session 属于启动方，任务只是复用的 Session 是外来的，永不被删除。fork 与外部提供的 Session 身份永不被删除。在移除最后一条携带该自有 Session 身份的过期记录之前调用既有 `sessions.delete`，且只在 Session 的停止时刻之后。失败或不确定的删除保留该记录并暴露其失败；下一次保留期通道重新读取它，而不是使用单独的清理队列。删除确认后，原子地移除过期记录。因此删除与记录移除之间崩溃会留下可用于对账的身份。失败的清理可能暂时保留超过 100 条终态记录。没有持久化 Session 身份的丢失启动仍是附录 F 的已知限制。

在启动恢复、每次投递结算与 `schedule.delete` 之后运行一次保留期通道。若失败清理后仍有过期记录，经所有者的定时器每分钟重试一次，即使没有剩余任务或新投递。每次通道先读投递快照，再读当前 Settings 任务引用；任一读取失败就跳过删除与清理，保留全部记录并报告失败。不可用的 Settings 文档绝不意味着 reuse 任务已被删除。因读取失败跳过的通道按同一分钟节奏重试。

## 附录 B. 完整冲突表

| 场景 | 顺序 | 结果 | 所有者 |
| --- | --- | --- | --- |
| 窗口投递进行中执行 `run_now` | — | 手动窗口记为 `missed: previous_delivery_unsettled`；不写第二次(A.6) | Scheduler |
| 一个节拍里两个窗口到期 | — | 每个窗口一条投递；超过宽限或在该任务有未结投递时到期的窗口为 `missed` | Scheduler |
| 目标分支忙 | 先前事实 < 运行输入 | 输入排队；在运行中的回合结束后被消费(A5) | InputQueue、Loop |
| `queue` 任务的目标分支持续繁忙 | — | D5 在本 job 的上次输入仍排队时，将新窗口记为 `missed: previous_round_pending`（§12.5） | InputQueue |
| 目标分支等待审批 | — | 输入排在该回合之后；Scheduler 不参与 | Approval、InputQueue |
| 用户中断或撤回已投递输入 | input < interrupt 或 withdraw | 输入被删除或随回合结束；投递保持 `delivered` | Loop、InputQueue |
| 写入前目标 Session 被删除 | — | `failed: session_closed`，任务以该原因被禁用 | Agents、Scheduler |
| 写入前目标分支已结束 | — | `failed: branch_ended`，任务以该原因被禁用 | Agents、Scheduler |
| 投递进行中目标 Session 被删除 | — | 写入失败 `session_closed`，或已提交并发布；两种结果都归入记录 | Agents |
| 投递与读取之间目标 Session 空闲卸载 | — | 没有读取会失败：下一个窗口的 `timelineContext.input` acquire 并恢复它 | Agents |
| Agents 索引重载 | — | `reloading`；`delivering` 记录由查询结算 | Agents |
| `unknown`、`reloading` 或传输失败持续 | — | 查询在五次不带事实的回答后停止并结算 `lost`，计数跨重启保留；其间到期的窗口为 `missed: previous_delivery_unsettled`；本设计写出的每条记录都是终态且可清理 | Scheduler、Agents |
| 第五次尝试已持久化后崩溃 | — | 恢复在不再次查询的情况下把记录结算为 `lost` 并带 `detail: lookup_budget_exhausted`；分支已接受的输入记为 `lost`，且绝不写两次 | Scheduler |
| `submitted`、`running` 或 `launching` 的旧记录 | — | 按原样解码并保留；保留期永不选中也永不清理；以仅草稿期的旧任务(#317)为上限 | Scheduler |
| Scheduler 重载或重启 | — | `delivering` 记录由查询结算；窗口不会被写两次 | Scheduler |
| 守护进程跨过窗口停机 | — | `missed`；不补做 | Scheduler |
| 启动被拒(cwd 缺失、未知 Agent、策略拒绝) | — | `failed: <code>`；无输入 | Agents、Scheduler |
| 启动回复丢失 | — | `lost: launch_reply_unknown`；若有 Session，没有记录命名它(附录 F) | Scheduler |
| 停止定时器在 Session 忙时触发 | — | `timelineContext.stop` 结束其回合；投递保持 `delivered` | Agents、Scheduler |
| 任务删除时 launch Session 仍在运行 | — | 投递有效；Session 运行到停止时刻，之后由保留期删除(A14) | Scheduler |
| 任务在文档读取与写入之间被编辑 | — | 该窗口使用读取快照；后续窗口使用新任务 | Scheduler |
| 任务被保存为新目标 | — | 后续窗口使用新目标；已记录投递不变 | Scheduler |
| 目标 Session 中创建了子分支 | — | 忽略；一条投递只命名一个分支 | Scheduler |
| 客户端分离 | — | 无影响 | — |

## 附录 C. 错误与恢复

| 情况 | 结果 |
| --- | --- |
| 非法任务(计划、提示词大小、目标、预设形状) | `schedule_invalid` 或错误工具结果 |
| 非法原始 cron | 列表包含该任务的 `schedule_error`；定时器跳过该任务，继续其他任务 |
| 工具 create 超过 16 条上限 | `schedule_invalid`，不写入任何东西 |
| 新任务的保存未指定目标 | `schedule_invalid` |
| 保存或数据面请求省略分支，而该 Session 的默认分支无法读取 | Session 已消失为 `session_closed`，索引重载为 `service_reloading`，其他为 `service_unavailable`；不写入任何东西 |
| 窗口前的 Settings 读取失败 | 该窗口结算为 `failed: settings_read_failed`；其他任务继续 |
| 投递写入失败 `reloading`，或回复丢失 | 记录保持 `delivering`；由查询结算(A.6) |
| 投递写入失败 `session_closed`、`branch_missing` 或 `branch_ended` | `failed: <code>`，任务以该原因被禁用 |
| 投递写入因其他原因失败 | `failed: <code>`；任务保持启用 |
| 查询回答 `unknown` | 记录保持 `delivering`，该回答计入上限；之后的 `accepted` 结算为 `delivered`，绝不写第二条输入 |
| 查询回答 `reloading`、`ambiguous` 或传输失败 | 记录保持 `delivering`，每分钟重试；每次回答都计入，第五次不带事实的回答结算为 `lost` |
| 启动失败 | `failed: <code>`；该窗口不重试 |
| 停止定时器调用失败 | 在记录仍然存在期间每分钟重试；投递不变 |
| 存储不可读或未知格式版本 | Scheduler 应用失败(不静默重置) |
| 进程退出 | 定时器停止；`delivering` 记录在下次启动结算 |

错误代码：`schedule_invalid`、`schedule_conflict`、`schedule_not_found`、`service_reloading`、`service_unavailable`、`invalid_data`、`session_closed`。

## 附录 D. 验收

用可控时钟，经管理方法与 `loop` 工具验证真实流程。

#2388 通过发布装配的工具和输入路径验收 A/B/C（§5.1），覆盖首次及更新后的到期时间、自动续轮、持久 `stop` 释放名额。运行旧客户端请求及 §12.1 各状态的 v1 升级夹具，包括接收后丢回执、恰在第七天到期、坏文件保持原字节。用升级前的两类允许/拒绝配置覆盖 `start/list/update/stop`，检查兄弟分支 list/update/stop、其他 Session、launch 目标、持久化回执及等待审批时目标改变。D5 单独验收定时与手动窗口、在途交接、已接受待消费输入、消费后继续、更换目标以及连续跳过百余次后重启。

1. 每种调度种类产生预期窗口，包括 DST 空档/重叠与 `at` 自我禁用。重启保留 `enabled_at`；编辑已启用任务保留锚点，而禁用/重新启用会重置它。缺少锚点的启用配置被拒绝且字节不变。
2. 到期的 `session` 任务恰好向保存分支写入一条带标记与提示词的输入，记录读作 `delivered`；不向任何其他 Session 写入，任何地方都不存在报告输入。验证默认 `queue` 以及存储的 `steer` 与 `append`。
3. 工具 create 保存调用方的 Session 与分支，不能设置目标、模型、Agent 或策略；工具 update 保留存储的目标；第 17 条工具创建的任务为 `schedule_invalid`。
4. 管理 `schedule.save` 设置 `launch` 目标；到期窗口用保存的 Agent 与收拢后的预设启动一个非交互 Session，向 `main` 写入一条输入，并记录带启动回复给出的停止时刻的 `delivered`。记录中不再跟随该 Session。验证 Session 在停止时刻被停止且不早于它，以及任务不存储任何被捕获的权限。
5. 超过宽限的窗口记为一条 `missed`，不启动、不写输入。跨窗口重启守护进程得到 `missed`。
6. 触发时目标已消失的投递以对应代码结算 `failed` 并禁用任务；`schedule.list` 显示原因，保存清除它，后续窗口不再触发。
7. 丢失的投递回复由查询结算：任一次尝试回答 `accepted` → `delivered` 且无第二条输入；`unknown`、`reloading`、`ambiguous` 或传输失败保持 `delivering` 并计入上限，不写入(第 9 项)。
8. **未结重叠。** 任务仍有 `delivering` 投递时，它的下一个到期窗口记录 `missed: previous_delivery_unsettled`，不写输入，且该记录计入保留期；同一状态下的 `schedule.run_now` 为手动窗口记录自己的 `missed` 投递并不写入。
9. **有界查询。** 查询持续回答 `unknown`、`reloading`、`ambiguous` 或传输失败的 `delivering` 记录，在第五次这类回答时结算为 `lost`，`detail` 命名该回答；记录可清理，且不再写入任何输入。写入从未提交的窗口是 `lost`，而不是 `failed`。
10. 带 `delivering` 记录重启：无重复输入、无重复启动；启动从未得到回复的记录结算为 `lost: launch_reply_unknown`。带停止时刻已过的 `delivered` launch 记录重启：停止该 Session，绝不在其停止时刻之前删除它。较早构建留在 `launching`、`submitted` 或 `running` 的记录按原样保留。
11. 旧文档：任何旧 `mode` 的工具保存任务投递到其保存 Session 与分支；用户 `create` 任务映射为 launch 目标；有 Session 的用户 `reuse` 任务映射为该 Session 的 `main`；没有的用户 `reuse` 任务映射为 launch。每种都能读取、投递并往返，且不重写旧字节。旧 `reuse` 任务启动的 Session 仍随其任务；任务只是复用的 Session，以及其他所有目标 Session，在任务删除后存活。
12. `schedule.history` 读取新词表，并且仍能解码本次变更之前写下的记录；非法内层字节被保留。
13. 保留期保留未结的 `delivering` 记录与每个任务最近 100 条终态投递；启动的 Session 只在其停止时刻之后被删除；删除失败保留记录并重试。
14. `schedule.watch` 以新运行词表流式送出，每个状态一项，最后一项 `terminal` 为 true。
15. 工具创建的任务在非交互与成员 Session 中被拒绝；无显式规则时，`loop` 在 WorkspaceWrite 下询问，在 FullAccess 下允许（§7）。
16. 缺失或失败的 Scheduler 行不阻塞原生 Session；管理命名空间回答 `service_unavailable`，工具回答卸载通知。
17. **每个任务一条未结写入。** 窗口 B 到期时投递 R1 仍是 `delivering`，窗口 C 到期时 R1 仍是 `delivering`。B 与 C 各记录一条 `missed: previous_delivery_unsettled`，且都不写输入；R1 在查询结算它之前保持 `delivering`。
18. **尝试次数跨重启保留。** 存储的 `attempts` 为二的 `delivering` 记录，在重启后的下一个通道进行第三次查询尝试；在持久化一次尝试与发送其查询之间崩溃，仍计入该次尝试。
19. **缺少 attempts 读作零。** 存储的 `delivering` 记录没有 `attempts` 时读作零次尝试，重启后的第一个查询通道就是第一次尝试。
20. **在途写入不会被 `unknown` 结算。** 查询回答 `unknown`，记录保持 `delivering` 且该次尝试计入；之后的查询回答 `accepted`，记录结算为 `delivered`，且没有写入第二条输入。
21. **查询预算耗尽。** 存储的 `delivering` 记录 `attempts` 已达上限，在重启后读取时结算为带 `detail: lookup_budget_exhausted` 的 `lost`；不为其发送任何查询，也不写输入。
22. **初始发布。** 宿主未发布进程期间，Scheduler 不发送 `timelineContext.lookup`，也不持久化尝试；释放发布后执行一次真实尝试。存储的计数上限在发布后结算且不发送查询。等待期间宿主关闭或代次卸载保持记录与尝试不变，留给下次启动。恢复的过期停止定时器在发布后执行，不产生 60 秒重试。

## 附录 E. 假设

| # | 假设 | 依据 | 被拒后的影响 |
| --- | --- | --- | --- |
| A1 | 格式 `cron`、`every`、`at`；一分钟粒度 | 功能列表("recurrence")；判断 | 格式改变 |
| A2 | 窗口 60 s 宽限 | 判断 | 其他错过检测 |
| A4 | 每个窗口一条投递；超过宽限才被观察到的窗口记为 missed，永不重放 | 判断 | 排队或补做投递 |
| A5 | 目标分支忙时投递排队，在运行中的回合结束后被消费 | 判断 | 忙目标丢窗口 |
| A6 | 失败或不确定的投递不为该窗口重试，也不回退到其他目标 | 判断 | 回退策略 |
| A7 | `max_run_minutes` 默认 60，作为 launch 目标的停止时刻 | 判断 | 启动工作无界 |
| A8 | 每个现存任务最近 100 条终态投递 | 数量为判断；所有权/顺序遵循 S2 §8.7 | 其他保留期 |
| A9 | 工具只在交互式 leader Session 可用；其他处处理函数拒绝 | [Overview §6.2](../overview.md#62-约束) 约束 15；判断 | 启动的 Session 也能创建任务 |
| A10 | 所有动作一个风险类别 | [Overview §6.2](../overview.md#62-约束) 约束 7 | 拆分只读工具 |
| A11 | 工具创建的任务使用调用方的资源节点 | 判断（overview §6.3） | 允许其他节点 |
| A13 | 每个 Session 通过工具保存的任务至多 16 条，且工具保存的任务没有最小间隔 | 判断；条数限制的是 agent 能留下多少任务，而每次保存都需要变更持久配置的权限，且一个任务永远不会同时有两次未结写入(A.2、§3.1) | 工具创建任务无上限 |
| A14 | 删除任务不停止正在运行的 launch Session | 判断 | 删除即停止 Session |

已定：投递是任务的唯一效果；一个任务一个目标；工具不能设置 launch 目标，也不能设置任何模型、Agent 或策略；`queue` 为默认模式；目标消失会禁用任务；§2.3 的旧记录映射；运行历史存于 `pluginFiles`；不投递运行结果；启动的 Session 权限是经实时收拢的预设(E2)；FullAccess 允许 `persistent_configuration`(E1)；守护进程存活(E5)；作用域([ADR 002](../../adr/002-plugin-scope.md))。

## 附录 F. 就绪与交付边界

首个版本的业务选择与公开绑定已规定。剩余的是交付，不是未决的设计选择。

| 表面 | 状态 |
| --- | --- |
| 受闸门行的失败报告 | 固定版本的 rutis 提供失败所有者诊断与 `service_unavailable`。附录 D 第 10、14 项检查不完整 v1 拒绝、已知失败所有者与非法内层版本，依赖与断言不变。 |
| 公开运行存储 | process-typescript §5.2 提供既有 pluginFiles 提供方与真实的公开存储验收。包必须在效果之前持久化 `delivering`；不使用私有托管插件槽位或直接文件系统访问。 |
| Sessions | `timelineContext.input`、`launch`、`stop` 与 `delete` 是已交付的 S2 方法；§1.1 保持其信封。 |
| 原生输入生命周期 | 已准入的输入跨卸载与索引重载继续运行；记录的结算等待它。 |
| 启动停止定时器 | 由进程部分在其任务跟踪器中拥有；通过 `deadline_at` 跨越重启，本进程继承的 launch 记录以任何状态恢复它。较早构建留在 `launching`、`submitted` 或 `running` 的记录在这里没有停止定时器：它按原样保留(A.7)。 |
| 记录 | A.1 定义任务与投递字段，A.7 定义内层 v1 存储；附录 D 演练重启、不确定回复、停止定时器与保留期。无需核心或协议需求。 |
| 原生空闲生命周期 | [#126](https://github.com/arcships/dim/issues/126) 由已合入的 #331 交付。Scheduler 使用既有 S2 持有，不实现宿主卸载。 |

本次变更按四个拉取请求交付。第一个即本文档与两处随附修正(§9)。其后三个是后续工作：

| PR | 范围 |
| --- | --- |
| 2 | `session` 目标端到端：任务记录、工具的 schema 与描述、`scheduleJobs` 的目标与 16 条上限、定时器的投递路径、投递记录与 `schedule.history`，同时保留 launch 目标的旧行为；以及所有客户端对它所改形状的读写，使在它之后切出的版本仍可工作 |
| 3 | `launch` 目标收敛为一次启动、一条输入与停止定时器；退役运行追踪器、报告、`report_guidance`、guide 条目的 report 种类与保存时策略捕获 |
| 4 | PR 3 所改形状的客户端读写：launch 路线退役的字段及其报告 |

客户端跟进不是对另一所有者的要求：本仓库内的客户端随形状一起改变；桌面客户端在其自己的仓库中采纳 A.3 的形状。App Server 对这些形状移除的字段不保留兼容窗口或闸门。

已知限制：一次 `launch` 可能在调用方消失、其身份尚未持久化时完成。没有该身份的投递记为 `lost`，永不重启；Scheduler 无法识别由此产生的 Session 用于停止定时器或保留期。为后续统一恢复设计保留这一限制的明确说明，不在此增加幂等、注册表或基础设施闸门。

## 附录 G. Rust 绑定

本附录描述 #2388 之前的实现绑定。更新后的声明与 owner 操作见 A.2、§12.6。

Scheduler 是原生 Rust，无 TypeScript 包、Node 进程或回退。上面的合同不变；只有它的绑定在移动。

放置：一个专用业务 crate `crates/dim-agent-scheduler`，不是 App Server 代码(principles §1)。产品入口经 App Server 的原生 profile 安装器(`process_entry(args, provider, install)`)安装它，因此 App Server crate 不依赖它；未安装它的宿主没有 `schedule.*` 方法或 `schedule` 工具。进程部分用 `AgentBuilder::optional_plugin` 加入，并从其 `apply` 经 `partRegistry` 注册 `SchedulerSession` 部分。两个部分都使用今天已有的 Rust 名称：`Names::key`、`Key<T>`、`require_at`、`provide_as` 与 `PartRegistry::register`。

| 中立 | Rust |
| --- | --- |
| 注册到 `toolRegistry` 的工具 `schedule` | Session 部分经 `names.key()` 取得 `ToolRegistry`，并在 `apply` 中调用 `tools.register(ctx, ToolContribution {definition, handler})`，与 `dim-agent-questions` 相同 |
| 注册到 `managementMethods` 的命名空间 `schedule` | 进程部分取得 `ManagementMethods` 并调用 `methods.register(ctx, "schedule", declarations, handler)`；Rpc 每次调用查找它，不持有对 Scheduler 的依赖 |
| `scheduleJobs`、`loops` | 注册为 shared 的进程组数据面，在各自的 `host_key` 提供 dispatcher。原生 `ScheduleJobs`、`Loops` 是同一 owner 操作的绑定，在类型键提供。原生 Session 部分用 `names.key()` 声明这些依赖并直接调用；wire 投影仅在 bridge 边界发生。`loops` 提供 `start`、`next`、`list`、`stop`；投递 pass、恢复与 `settle_delivering` 保持内部（§12.6） |
| `settings`、`pluginFiles` | 用 `names.key()` 键入的 App Server 类型化服务(`SettingsService`、`PluginFiles`)；该 crate 依赖 `dim-app-server`，`xtask check` 允许 |
| `sessions` | 共享的宿主分发名称，以其 JSON 信封调用；其原生请求类型对 App Server 私有 |
| 进程存储 | App Server 的类型化 `PluginFiles` 服务([可信插件存储](../../../../crates/dim-app-server/README.md#trusted-plugin-storage))。宿主写入 `{version: 1, text}` 信封；Scheduler 提供内层 v1 文本，即 TypeScript 版本写下的同一批字节。 |
| 定时器、投递写入与停止定时器 | 由进程部分拥有：定时器、投递任务与保留期在其任务跟踪器中运行，并在其方法与服务注册之后、进程发布之后启动(§9 R1)。卸载时(`ctx.cancellation_token()`)，新工作停止、等待结束，清理在关闭存储作用域之前等待跟踪器；已准入的 `sessions` 调用先结算。仍为 `delivering` 的记录留在文件中，交给下一代的恢复。Session 工具按 §1.3 返回卸载结果。`schedule` 在交接前取消时返回 `schedule: cancelled before handover`。 |
| 策略文本 | `install_with(builder, SchedulerTexts {description})`；`install` 使用内置文本。描述只含协议，因此不携带评估成员，也不需要校验。 |
| guide 条目 | Session 部分取得 `GuideEntries` 并注册 §5.2 的条目，作用域为 Session，order 110 |
| 可选行 | `AgentBuilder::optional_plugin`：宿主不等待该行，因此缺失依赖或不可读的投递存储只使 Scheduler 失败(附录 D 第 14 项) |
| cron 与时区 | `croner` 与 `chrono-tz`，由 `deny.toml` 检查。Scheduler 跳过墙钟落在 DST 空档的发生，并把重复的秋季回溯时刻在较早的那一刻触发一次 |
| 时钟与等待 | 一个 crate 内的 `Clock` trait(`src/clock.rs`)拥有进程部分读取的每个时刻与跨越的每次等待：`now()` 与 `wait_until(until, stop)`。`SystemClock` 是生产实现：产品 `install` 路径读取系统时间，并按真实时间等待。测试装入 `ManualClock`，它读真实时间加一个由 `advance` 加入的偏移，因此从不推进的流程按真实时间运行，而推进的流程只移动本 Scheduler 的截止时刻。位于 feature `testing` 之后。 |
| 测试 | 经管理方法、`schedule` 和 `loop` 工具与 CLI 线上测试的公开流程，使用能保持回合的脚本化模型；不新增私有辅助单元测试(AGENTS.md Testing) |
