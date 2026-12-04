# Scheduler

`timelineContext` 是线自己的数据面：进程调用方经
`sessions.call({ sessionId, lineId, service: "timelineContext", method, args })` 到达
（[ADR 027](../../adr/027-cross-scope-access-by-id.md)）。

状态：基础设计已批准。总体设计：[overview §4](../overview.md#4-插件目录)；作用域：[ADR 002](../../adr/002-plugin-scope.md)(进程 + Session)。阶段：P2。语言：Rust，原生，无 Node 依赖([overview 附录 C](../overview.md#附录-c-实现语言))。TypeScript 包已随迁移移除；[附录 G](#附录-g-rust-绑定) 是 Rust 绑定。

当前 Rust 绑定已经提供 `schedule`、`loop` 两个模型工具。[#2388 的修订方案](https://github.com/arcships/dim/issues/2388#issuecomment-7387168303) 取代 #2502 的单工具目标。#2502 指定的单 `loop` 工具、`persist`、`update`、有界一次性任务和按操作切换权限身份不保留；其 `/loop` 解析测试、`loops.json` 迁移夹具、评测运行器及 `loop:{loop_id}:{round}` 幂等键作为后续实现的起点。以下的 `task`/`note`、按回合完成计时、漏调续轮、风险变更和逾期补投均待实现；设计确认后从 `main` 分别实现 `loop` 和 `schedule`。

**任务即一次投递。** 任务命名一个目标，并在每个到期窗口把保存的提示词作为一条普通分支输入写到该目标。目标默认是保存该任务的 Session 与分支，或者该任务启动的新 Session——后者只有管理客户端能选。计划任务保留投递事实。`loop` 通过 Loop 所有者发布的只读接口判断上一轮是否完成（§12.8）。进程部分拥有任务、定时器与投递记录；Session 部分提供 `schedule`、`loop` 工具与 `session.loop` 方法。

**运行结果。** Scheduler 拥有自己的投递历史，`schedule.history` 是持久读取入口。一次运行的结果就是它的记录。Scheduler 不向任何 Session 写报告输入，也不需要通知通路(A.6)。

Scheduler 把计划任务(用户书写的配置)存于 Settings 业务来源 `schedule`，把投递记录存于 [`pluginFiles`](../../../../crates/dim-app-server/README.md#trusted-plugin-storage)。每个到期窗口，进程部分经 `timelineContext.input`([session-access](../contracts/session-access.md))写入一条带自身标记的输入，目标为保存该任务的分支，或该任务启动的 Session。`queue` 是默认接线；任务可以存 `steer` 或 `append`。Session 部分声明两个工具。`schedule`（风险 `persistent_configuration`）按时投递固定提示词；`loop`（风险 `session`）用于按上一轮结果继续跟进。只有交互式 leader Session 能使用它们。运维方使用本文规定的 `schedule.*` 管理方法。合同语言中立([ADR 002 D5](../../adr/002-plugin-scope.md#d5-合同语言中立))；Rust 绑定限制见[附录 G](#附录-g-rust-绑定)。Scheduler 不写自己的 Timeline 事件：它的投递是写给其他所有者分支的普通输入，记录存放在自己的存储里。

Scheduler 还声明进程范围的 [`processActivity`](../../../../crates/dim-app-server/README.md#process-activity) 数据服务。它从投递持久接受之前一直持有准入，直到其终态记录，覆盖不确定查询之间与行重载期间；这些在线持有在行被禁用后仍存在，新进程在恢复前从 `delivering` 记录重建它们，惰性遗留记录保留其兼容行为(A.7)。到期的定时器、停止与保留期通道在执行期间持有准入；仅有未来期限不算活动工作。被暂停的定时器通道不消耗其期限。这不新增 Scheduler 事件或记录字段。

在宿主发布进程之前，Scheduler 不启动任何后台业务：启动投递与循环恢复、主定时器(任务窗口与循环)、启动保留期通道以及恢复的停止定时器，各自在自身任务中等待 `processActivity.activated()`。该操作在宿主于所有必需进程行 Active 后开放时完成为 `true`；启动失败或在观察到该状态之前开始关闭时为 `false`；行重载不会重置它。这样使第一次 `timelineContext.lookup` 不会发生在稳定门面因 `AgentIndex` 尚未发布而回答 `reloading` 的区间；A.6 的回答计数与查询上限不变。每次等待也会因本代次的停止令牌结束，因此等待期间卸载会结束自有任务且不消耗尝试。

## 1. 结构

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
    Tool["SchedulerSession：工具 schedule 与 loop"]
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
| `SchedulerSession` | Session，Scheduler 启用时安装 | 既有 C4 工具合同；创建配置；已声明的 `scheduleJobs`、`loops` 依赖(§1.1) | 把 `schedule` 与 `loop` 注册到 `toolRegistry`，把 `session.loop` 注册到 `sessionMethods`；`interactive === false` 或 Session 是 Collaboration 成员时工具处理函数拒绝 |

**依赖的合同：** [C4 工具](../../../design/session-typescript.md)、[Settings](../appserver/settings-service.md)、[S2 sessions](../appserver/sessions-service.md)、[方法准入](../contracts/session-boundary.md) 与 [pluginFiles](../../../../crates/dim-app-server/README.md#trusted-plugin-storage)。**本文规定的插件自有合同：** 任务与投递数据、`schedule` 与 `loop` 工具、`scheduleJobs.call`、管理命名空间 `schedule`、`session.loop` 命名空间、来源 `schedule`、标记 `dim-scheduler` 与提交 id `scheduler:<run_id>`。现行 `schedule` 保持 `persistent_configuration` 风险；`loop` 提案使用已有 `session` 风险，不新增风险类别。

### 1.1 现有绑定与交付要求

[进程装配与管理绑定](../../../design/process-typescript.md)支持显式进程行。宿主启动与重启就绪选择必需的基础设施，而可选进程行保留各自的 Pending/失败状态。功能依赖绑定定义见下文；具体包声明见 §1.3。共享声明闸门仍允许挂起的顶层模块加载使宿主启动超时；进程模块遵循该绑定的作者指南规则。

按照[已接受的功能依赖绑定](../../../design/process-typescript.md#51-p6p7-access-through-declared-feature-dependencies)，该可选 Session 工具模块声明的依赖包括 `scheduleJobs`、`loops` 和 `toolRegistry`。提供方激活、退役、重试与恢复遵循该绑定的现行规则；Scheduler 不定义另一套挂接策略，也不复制其错误文案。稳定的进程依赖边界仍然适用。这确定了 #35 的访问选择；包实现该绑定的生命周期合同。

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

`SchedulerSession` 部分注入 `scheduleJobs`、`loops`、`toolRegistry`、`sessionMethods`、guide 条目、`SessionConfig` 与 `SessionIdentity`，不提供任何东西，并在其 apply 中注册 `schedule`、`loop`、`session.loop` 与 §5.2 的 guide 条目。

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

任务只存于 Settings 业务来源，投递只存于进程存储；不从 Timeline 重建任何东西，Scheduler 不拥有 `StateCell`。投递状态由写入与查询回复结算。D5 和 loop 只通过所有者的公开读面查询所需状态（§12.5、§12.8）。Session 部分不持有状态。

### 2.1 两种目标

任务的 `target` 只有两种形状，形状决定一个窗口做什么。

| 目标 | 字段 | 到期窗口 |
| --- | --- | --- |
| `session` | `session_id`、`branch_id`(已存行省略时为 `"main"`)、`input_mode?`(`queue` \| `steer` \| `append`；默认 `queue`) | 向该分支写入一条输入。不创建、不配置、不删除任何 Session。 |
| `launch` | `cwd`、`agent_id?`(新 Session 运行的 Agent profile；缺省为默认 profile)、`policy?`(可选预设)、`max_run_minutes?`(默认 60) | 启动一个非交互 Session，向其 `main` 分支写入一条输入，并在停止时刻停止它(§3.2)。 |

`session` 目标是 `schedule` 工具保存的形状，也是工具唯一能保存的形状：调用方的 Session 与分支就是它的目标。管理端的保存省略 `branch_id` 时，在保存时记录该 Session 当前的默认分支(timeline branches §20.22)；此前写入的已存行省略它时仍表示 `main`(§2.3)。`launch` 目标用于必须在没有活动 Session 时运行的工作；只有 `schedule.save` 能设置它(A.2、A.3)，管理端的 create 必须命名目标，因为它没有可作默认的 Session。一个任务只存一个目标，一次保存整体替换它。

投递永不改变目标的名称、分支或身份。任务的目标在被一次保存替换之前固定；保存绝不改写已经记录的投递。

### 2.2 投递

一条投递记录一个窗口。它的状态在写入未结时是 `delivering`，之后是 `delivered`、`failed`、`lost` 或 `missed` 之一。

| 状态 | 含义 | 终态 |
| --- | --- | --- |
| `delivering` | 记录已命名目标，`launch` 在启动回复到达后还命名它创建的 Session；输入可能已被接受也可能没有。重启后由 `timelineContext.lookup` 结算(A.6)。 | 否 |
| `delivered` | 目标分支已发布该输入；`input_event_id` 是回执。 | 是 |
| `failed` | 该窗口没有写入输入，或要写入的 Session 无法创建。`detail` 携带原因。 | 是 |
| `lost` | 写入结果未在查询上限内确定(A.6)，且该窗口不重试。`detail` 命名最后一次查询回答。 | 是 |
| `missed` | 重复任务超过宽限（A.4），或因任务有未结投递（§3.1）或上一条输入仍排队（D5，§12.5）跳过窗口。`detail` 记录原因。 | 是 |

投递到达终态后永不更新，Scheduler 永不重发一个窗口。`session_id` 与 `branch_id` 命名实际使用的目标；对 `launch`，它们命名启动的 Session 及其 `main` 分支，`deadline_at` 是其停止时刻。`session` 目标以及从未启动运行的投递没有 `deadline_at`。

### 2.3 本次变更之前保存的任务与投递

存储形状是增量变化：本次变更之前保存的任务没有 `target`，其旧字段会被读出、映射为目标，并由写入保留。`Job` 把 `mode`、`session_id`、`cwd`、`model`、`agent_id`、`policy`、`policy_cap` 与 `max_run_minutes` 保留为旧字段(A.1)；它们永不被报告，任何保存也不写入其中之一。因此 `policy_cap` 只被读取并由写入保留，没有保存会捕获当时的宿主上限：启动在启动时刻应用当时的上限(§3.3)。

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
  T->>AG: sessions.launch(cwd, agent?, policy?, origin: "automation", title: job.name)
  AG-->>T: {sessionId, policy}
  T->>ST: 保存 sessionId、分支、policy
  T->>AG: timelineContext.input(sessionId, main, queue, 标记, 提示词)
  AG-->>T: InputWrite {event, written}，再 waitPublished
  T->>ST: 保存 delivered
  Note over T: 到 deadline_at：timelineContext.stop(main)
```

这就是 `schedule` 的目标全部：一次启动、一条输入与停止定时器。Scheduler 不读被启动 Session 的历史，也不订阅其广播，因此计划任务投递只由它自己的写入结算，启动之后不再跟随任何东西(A.6)。`loop` 的上一轮结算例外地通过 §12.8 的 Loop 所有者只读投影完成。

启动会声明这个 Session 是做什么用的，以及选择器如何标注它：`origin: "automation"` 给它"已保存的配置在无人在场时运行的工作"这一类，客户端用 `session.catalog` 的 `withAutomationSessions` 就能只列出它们，而不必连带列出所有 Collaboration 成员与 Workflow 阶段；`title: job.name` 是选择器在第一条输入之前显示的标签。标题由 SessionTitle 按其自身的文本规则写入（[SessionTitle](SessionTitle.md)）；任务名属于 Scheduler，App Server 不依赖 Scheduler。`session` 目标两者都不发送：它是用户自己的 Session，来源保持不变（[Session 分类](../appserver/session-classification.md#32-which-creation-entry-writes-which-value)）。

窗口求值遵循 `settings/schedule`、墙钟分钟变化、当前分钟内最早剩余窗口与已接受投递的结算。自有定时器每秒检查这些截止时刻，空闲节拍既不读 Settings 也不读存储。

`delivering` 记录先于任何外部效果持久化，因此重启靠查询结算它，而不是再写一次。`launch` 窗口在第一次写入时记下停止时刻，在启动回复到达时记下 Session，因此在这两者之间崩溃会留下一条不命名任何 Session 的 `delivering` 记录：没有任何查询能到它，它以 `detail: launch_reply_unknown` 结算为 `lost`(附录 F)。一个窗口至多写入一次：分支对每个 `submissionId` 只接受一次([sessions 服务 §6.2](../appserver/sessions-service.md#62-input))，以同一 id 重试返回同一回执。

**重叠。** 该任务只要还有任意一条 `delivering` 记录，窗口就被跳过，因此一个任务同时至多有一条 `delivering` 记录。被跳过的窗口不写输入，并记录一条带 `detail: previous_delivery_unsettled` 的 `missed` 投递(A.6)，它计入保留期(A.7)。这条记录是终态，本身不会放行下一个窗口：条件是该任务的 `delivering` 记录，而不是它前面那一条投递。`schedule.run_now` 遵循同一规则；它为手动窗口记录自己的投递，有它自己的 `run_id` 与 `window`，绝不返回定时器路径的记录，因此被该规则跳过的手动窗口返回那条 `missed` 记录。跳过持续的时间不超过那条 `delivering` 记录保持未结的时间，下面的上限固定了它。

**上限。** 查询回答只有在携带事实时才结算 `delivering` 记录。`accepted` 在任一次尝试都把它结算为 `delivered`，且不写第二条输入。`unknown`、`reloading`、`ambiguous` 与传输失败让它保持 `delivering`；每次回答计入五次上限，且计数在查询之前持久化为 `attempts`(A.1)。第五次这类回答把它结算为 `lost`，`detail` 命名该回答。`unknown` 不能结算记录：它只对查找开始前已返回的写入是最终结果([sessions 服务 §6.3](../appserver/sessions-service.md#63-lookup))，而回复丢失的写入会继续跑到它自己的结果([§6.2](../appserver/sessions-service.md#62-input))，因此 `unknown` 可能意味着尚未提交。因此，写入从未提交的窗口在五次查询后是 `lost` 而不是 `failed`，其间该任务的窗口被跳过。恢复会在不再查询的情况下结算耗尽的预算：存储的 `delivering` 记录若 `attempts` 已达上限，则在发送任何查询之前结算为带 `detail: lookup_budget_exhausted` 的 `lost`。该崩溃无法判断第五次写入是否被接受，因此分支实际已接受的输入会被记为 `lost`；不尝试第二次写入、也不重发，因此代价是一条低估某次投递的记录，绝不是重复。`lost` 是终态且可清理(A.7)，因此没有记录永久未结，跳过规则也不会超过这五次尝试。

**排队的输入。** 当前实现会在目标繁忙时积压同一任务的输入。D5（§12.5）为定时与手动窗口增加同任务、同有效目标的排队检查；输入消费仍由目标的 InputQueue 负责。

### 3.2 完成与超时

**完成。** 投递在目标分支发布输入时完成；记录变为 `delivered` 并携带回执的 `input_event_id`。其 InputQueue 与 Loop 决定输入起一个回合、排在某个回合之后还是等待，该回合的工具由目标自己的 Permission 状态管辖。计划任务保留回执供 D5 检查最近一条输入是否仍在队列（§12.5）。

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

用户撤回输入不改变计划任务的投递状态。D5 在后续窗口读取队列是否仍持有前一次输入；loop 轮次另由 §12.3 结算。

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
| 守护进程跨过窗口停机 | — | 重复任务沿用宽限；一次性 `at` 在恢复时检查原窗口并补投（A.4） | Scheduler |
| 同一时刻两个窗口到期 | — | 分别检查各任务的到期规则、未结投递和 D5 | Scheduler |
| 任务删除时 launch Session 仍在运行 | — | 投递有效，Session 运行到停止时刻，之后由保留期删除(A14) | Scheduler |
| 任务被保存为新目标 | — | 后续窗口使用新目标；已记录投递不变 | Scheduler |
| 目标 Session 中创建了子分支 | — | 忽略；一条投递只命名一个分支 | Scheduler |

完整表见附录 B。

## 5. 上下文映射

| 何处 | 模型看到什么 | 形式 | 位置与存活 |
| --- | --- | --- | --- |
| 调用方 Session | `schedule` 声明 | 已采用配置中的工具声明(每个 Session；仅交互式 leader 可用) | 配置；跨压缩存活 |
| 调用方 Session | `loop` 声明 | 已采用配置中的工具声明(每个 Session；仅交互式 leader 可用) | 配置；跨压缩存活 |
| 调用方 Session | `schedule` 结果 | `ToolResult.content` | 批次结果位置；压缩后只剩摘要 |
| 目标分支 | `<dim-scheduler kind="scheduled-run" job="..." run="...">任务名</dim-scheduler>`，随后是作为用户内容的提示词 | 一条输入的原始标记块 + 用户文本 | 在其 `input/consumed` 位置；无 key，压缩后只能经摘要保留；若在切点前被消费，子分支会继承它 |
| loop 所在分支 | `<dim-scheduler kind="loop" loop="..." round="N">…</dim-scheduler>`，随后是原样送达的任务目标 | 标记内是运行时信息：上一轮的 `note`、漏调提醒（若适用）和 `next` / `stop` 提示；标记外是用户文本 | 在其 `input/consumed` 位置；无 key（§12） |

启动的 Session 是非交互的：`ask_user`、`schedule` 与 `loop` 仍然声明，处理函数以错误结果拒绝。任务与投递记录只经 `ToolResult.content` 到达调用模型；不存在把存储、定时器或诊断自动注入上下文的通路。

### 5.1 面向模型的文本

按 [model-facing prompts §4](../model-prompts.md#4-协议与策略) 区分文本。参数、时限、作用域、投递结构及回复中的标识符和到期时刻属于协议，由流程测试验证。选用何种工具、每轮如何写 `note`、何时停止属于策略，按 [§8.1](../model-prompts.md#81-规则) 评估草稿文本。

- `schedule`：按固定日程将同一提示词发到本分支。一次性用 `at` 或 `after_minutes`，重复任务用 `cron` 或 `every_minutes`，直到停用或删除。创建结果说明下一次到期时刻和任务是否重复。
- `loop`：跟进一件事直至达到停止条件。开启时给出目标、首轮 `note` 和间隔；每轮结束前调用 `next` 保存新 `note`，任务完成或无法继续时调用 `stop`。本 Session 启动的后台命令仍用 `wait`。

使用现有评测运行器对比已交付工具和草案，统一时钟、模型、推理预算、外部结果与判定器。覆盖三轮跟进构建后停止、三小时后提醒、工作日 09:00 日报、每十分钟固定检查、等待后台命令，以及连续至少十轮保留目标与推进 `note`。每组每场景至少 20 次，记录工具选择、目标、`note`、到期时间、是否停止、配对结果及 token 成本。提示词草稿尚未评测。

退役的 `report` 标记与 `report_guidance` 原有文本属于协议，在报告移除时随流程测试验证。

### 5.2 guide 条目

一个条目覆盖两种标记，其文本是代码([Prompt §5](Prompt.md#5-复现它的事实))：

```
<dim-scheduler kind="scheduled-run" job="nightly-build" run="run-7f2">: a scheduled job's saved prompt, delivered when the job runs. job names the job on a scheduled run and run names the run. In the scheduled-run tag the body is the job's name, and the message after the tag is the prompt saved for the job: the request this run carries out, in the operator's channel. <dim-scheduler kind="loop" loop="ab12" round="3"> identifies one loop and round. Its body carries the model's note and a reminder to call next or stop. The following user text is the original task.
```

两条描述分别说明标记内外的内容。每轮输入都提示模型用 `next` 留写新 `note`，或在目标达成时用 `stop`。用户用 `/loop` 开始的第一轮没有 `note`。漏调自动续轮时，标记内先说明上一轮未调用 `next` 或 `stop`，再附上上一条 `note`。包括 `</dim-scheduler>` 在内的 `note` 文本经标记边界转义，目标作为普通用户内容原样输入。历史记录中的空 loop 标记仍按原样读取。

它在形式与长度上遵循 exec 通知的条目(`<dim-notification>`，order 10，[WorkspaceTools](../../../architecture/rust-agent/plugins/WorkspaceTools.md#backgroundexec))：一条运行时通知，属性携带运行的标识符。

两种标记都携带该 guide 条目：Scheduler Session 部分在 `apply` 中注册一个 `dim-scheduler` 条目，作用域为 Session，接收任务或 loop 轮次的分支均使用本 Session 的条目([Prompt §6.2](Prompt.md#62-写入者))。

Scheduler 不写 `dim-scheduler kind="report"` 输入，因此没有条目描述该种类。在本次变更之前恢复的历史保留写下的任何这类块：没有任何东西重写历史，该标记只是一个没有条目描述的普通元素([model-facing prompts §6.1](../model-prompts.md#61-覆盖什么))。

## 6. 接口（摘要）

| 接口 | 种类 | 用途 |
| --- | --- | --- |
| `schedule` | 注册到 `toolRegistry` 的工具（Session），风险 `persistent_configuration` | 模型管理任务 |
| `loop`、`session.loop.*` | Session 工具与客户端方法 | 管理分支的 loop（§12.6） |
| `schedule.list/save/delete/set_enabled/run_now/history/watch` | `managementMethods`(进程，命名空间 `schedule`) | 运维方管理任务并读取投递 |
| 投递记录 | `schedule.history`；每个窗口一行；无 Session 通知(A.6) | 运行的持久结果 |
| CLI 入口 | `dimcode scheduled <verb>` 与 `/scheduled` 面板([管理界面](../cli-commands.md#管理界面)) | 运维方在终端经这些方法管理任务：面板每个任务一项，含开关、编辑、添加、删除、运行与历史；子命令是同一适配器，无 Session |
| `sessions` | 依赖(进程) | 向既有分支写输入；launch 目标则是无 starter 的策略、启动非交互 Session、停止与删除 |

## 7. 安全

`schedule` 声明风险 `persistent_configuration`，Permission 将其视为未分类：FullAccess 允许(E1)，WorkspaceWrite 询问，ReadOnly 拒绝。无需 Permission 变更(#45)。投递只写一条输入；目标分支的工具按其自身策略准入，审批不被预先授予。由管理保存的 launch 任务按它存储的预设运行，由 S2 在启动时实时收拢，其审批归它自己。

工具使用宿主为本次调用提供的 Session 和分支。`schedule` 只列出当前分支的 `session` 目标任务，所有按 ID 的读取和操作也受同一约束；其他分支、其他 Session 与 `launch` 任务返回 `schedule_not_found`。修改时在保存依据的文档上复核目标。管理 `schedule.*` 仍按管理面的授权读写所有任务。

现有 `loop` 声明 `persistent_configuration`。草案改为 `session`，默认 WorkspaceWrite 和 ReadOnly 都可发起或续轮，无需逐轮审批。显式工具允许、拒绝以及 `disallowedTools` 继续使用 `loop` 原名；`schedule` 自有的规则仍对 `schedule` 生效。每轮能使用的工具由目标分支当前的 Permission 状态决定。

`schedule` 来源使用既有 [Settings 信任边界](../appserver/settings-service.md#7-安全)：用户拥有的持久配置是可信的。原生客户端使用 `schedule.*`；该 Rust 来源不经通用 `settings.read/update` 暴露。持久化文档可以提供 `target`、`created_by` 与旧字段；Scheduler 用这些声明值处理后继窗口。它们是配置，不是 Scheduler 捕获过分支策略的证明，而且这种形状根本不在保存时捕获策略。写入方负责文档的语义一致性，包括推进被改动任务的 `revision`；复用该修订的编辑不会被 A.5 的修订比较发现。用 `schedule.save` 获得 Scheduler 自己的校验与任务修订行为。

写入用户的完整文档是运维动作，可以改变所有任务及其目标；它比管理 `schedule.save` 更宽。任何项目来源都不能提供该权限。进程内插件仍然可信(AGENTS.md 规则 11)，不被 Settings 沙箱化。已记录的投递保留其目标与结果。不增加来源证明服务、签名、额外元数据存储、Settings 限制或核心协议。

### 7.1 Settings 来源

Scheduler 进程行在其 `apply` 中注册一个来源([Settings §3.1](../appserver/settings-service.md#31-来源登记))；Session 定义不注册它。

| 声明 | 值 |
| --- | --- |
| `source` | `schedule` |
| `userFile` | `schedule.json`；原生 profile 使用 Settings 既有的 `user/schedule` 行 |
| `projectFile` | 缺省：仅用户作用域，无项目作用域、无合并 |
| 文档根 | 含 `jobs`(数组，默认 `[]`)的对象；任务字段与约束见 A.1/A.4 |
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
| §4.5 决策前读完整个批次 | 窗口规则读取完整任务文档。Loop 所有者把输入归属和回合边界放在同一发布截点读取（§12.8）。 |
| §4.6 模型上下文只持有已交接事件 | 已投递的提示词只作为目标分支已消费的输入到达模型；没有写入任何东西的窗口到达不了任何模型。 |
| §4.7 只用公开事件与服务 | 既有 `sessions`、`settings` 与 `pluginFiles`；规定的 `scheduleJobs` 归功能所有。不假定私有 Permission 读取或内部 AgentIndex 租约。 |
| §4.8 向机制所有者提出的需求 | 进程发布见 §9；按输入读取回合终态与确认调用归属见 §12.8。 |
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

对于「三小时后提醒我」，交互式 leader 可在调用分支创建一项 `schedule` 任务。工具边界将正整数 `after_minutes` 与一次读取的当前时间相加，检查溢出后保存为 RFC 3339 `at`。直接提供的 `at` 也须含时区偏移（A.2、A.4）。

```json
{"action":"create","job":{"name":"Check the build","schedule":{"after_minutes":180},"prompt":"Check the build."}}
```

创建保持 `persistent_configuration`，并占创建 Session 的 16 个工具任务名额之一，删除才释放名额。符合投递条件的 `at` 窗口在睡眠或重启后可补投一次，没有迟到上限。重复窗口沿用 60 秒宽限。用 `schedule.history` 查看结果。

**待定设计问题。** 手动 `run_now` 有独立投递记录。若同一任务、同一有效 Session 和分支的手动输入在定时 `at` 窗口到期时仍在排队，所有者仍需决定是将定时窗口结算为 `missed: previous_round_pending` 并禁用任务，还是保留到期窗口，待输入消费后投递（§12.5）。重启后如何识别同一个定时窗口也待确认（A.4）。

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

Loop 用于持续跟进同一目标，下一轮根据模型写下的 `note` 决定做什么。每轮是同一分支上的普通输入。用户用 `/loop` 启动，首轮立即到期；模型用 `loop start` 启动，首轮在给定间隔后到期。此后等待上一轮的持久终态再计时。固定内容的任务使用 `schedule`。

### 12.1 记录

`scheduler/loops.json` 的内层升为 v2，通过 `pluginFiles` 加锁、原子替换，宿主的 `{version, text}` 封套保持原样。在该边界解码并校验；损坏记录和未知版本保留字节并报错。旧读取器拒绝 v2 且保留原字节。

| 字段 | 含义 |
| --- | --- |
| `loop_id` | 标识；工具和客户端方法都会返回 |
| `session_id`、`branch_id` | 固定投递目标 |
| `task`、`note?` | 原始非空目标和独立的模型注记，各至多 32 KiB UTF-8；CLI 首轮或迁移后可没有 `note` |
| `delay_seconds` | 当前间隔；模型传值沿用 60–3600 秒的范围 |
| `state`、`next_at?` | 存活记录可能已定时，或等待回执或终态；未结算轮次无下一次到期。终态为 `stopped` 或 `expired`，带结算时间及适用的原因 |
| `round`、提交键、`input_id?` | 从 1 开始，投递前持久化轮次；保存已发布输入标识及本轮 `next` 的决定，随本轮原子结算 |
| 连续漏调次数 | 存活时为 0–2；第三次结算为 `stopped: unanswered` |
| `created_at`、`last_round_at?`、`expires_at`、`settled_at?` | UTC 时刻；创建七天后到期，结算满七天后清理 |

升级读取 v1 的 `prompt` 为 `task`，初始无 `note` 和续轮决定，漏调次数为零；保留身份、目标、轮次、期限、时刻、已有终态和在途提交键。旧 `waiting` 且无到期时间时结算为 `stopped: legacy_waiting`。旧存活固定节奏保留间隔，`self_paced` 使用 600 秒；保留下一个尚未提交的首轮到期时刻。已接受或可能接受的轮次保留 `input_id`，缺失时按原键查询。没有可安全续轮的凭据时停止并显示原因，不重放该轮。

### 12.2 每一轮都是一次投递

每轮经公共 `timelineContext.input` 向原分支写一条 `mode: queue` 的 `input/message`，`submissionId` 为 `loop:<loop_id>:<round>`。标记与 `note` 放在原始块内，`task` 作为标记后的用户内容原样投递（§5.2）。用户首轮 `next_at = now`，工具首轮 `next_at = now + delay_seconds`。

写入前持久化在途轮次。回复丢失时经 `timelineContext.lookup` 用同一提交键找回 `inputId`，不换键，也不选另一轮投递。输入发布后保留该 `inputId`，直到所属回合结算。下一轮到期前不得有另一个属于同一 loop 的已接受输入。

### 12.3 按输入结算回合

Scheduler 经 `sessions.call` 使用 Loop 所有者发布的只读投影（§12.8）。`inputId` 仍排队、尚无归属回合或回合进行中时等待；暂时读不到时重试到 loop 期限，不累计漏调。`inputQueue.pending=false` 无法区分已领取和撤回，也无法证明回合结束。正常完成时，以持久 `turn/end.create_at` 加间隔计算下一轮的 `next_at`。恢复后已到期的下一轮可在期限前投递一次。一次事务同时结算和推进轮次，重启时不会重复计数；已提交的 `stop` 优先于后来执行的定时转换。

### 12.4 本轮决定和漏调

`start` 必须提供 `note` 与 `delay_seconds`；`next` 必须提供新的 `note`，省略 `delay_seconds` 沿用当前间隔。两处的间隔都夹到 60–3600 秒。工具依据宿主提供的执行归属，将有效的 `next` 绑定到该 loop 输入实际进入的回合；同一分支上其他回合不能代它续轮。合法 `next` 在回合完成前只写入本轮决定，回执说明到期时间须等回合结束。同一轮的多次决定以最后一次提交为准；迟到调用、首轮尚未交付、旧 `waiting` 及其他回合均不能用 `next` 预改到期时间或替换 `note`。`stop` 立即结算 loop，不撤回已接受的输入。

只有正常完成且没有 `next` 或 `stop` 才累计漏调。第一次和第二次漏调用原间隔自动续轮，重复最近的 `note` 并在标记内提示；第三次停止，`stopped_reason` 为 `unanswered`。正常完成且已收到 `next` 时采用新 `note` 和间隔，并把计数清零。

### 12.5 边界与结果

| 情形 | 记录 | 它说明什么 |
| --- | --- | --- |
| 输入已发布 | 保存 `inputId`，等待确切回合 | 排队和执行期间均不另起一轮 |
| 正常完成且收到 `next` | 按终态时间安排，累计漏调清零 | 新 `note` 随下一轮送达 |
| 正常完成但未收到 `next` 或 `stop` | 前两次自动续轮，第三次 `stopped: unanswered` | CLI、Web 显示停止原因 |
| `stop`，来自工具或客户端 | `stopped` | 重复停止返回已结算状态 |
| 到达 `expires_at` | `expired` | 不再投递 |
| 目标消失（`session_closed`、`branch_missing`、`branch_ended`） | `stopped` 并带 `stopped_reason` | 用户可另建 loop |
| 输入撤回、回合 `cancelled` 或 `failed`（含重载结算） | 建议 `stopped` 并显示原原因，即使已保存本轮 `next` | 待维护者确认；不计作模型漏调 |
| 一个 Session 已有八个存活 loop | 新建返回 `loop_limit` | 上限统计存活记录 |

**D5：固定目标任务重叠。** 定时窗口与 `schedule.run_now` 先检查未结交接（§3.1）。再取同一任务、同一有效 Session 和分支的最近已接受输入，经该目标的 `inputQueue.pending` 检查。若仍排队，重复定时窗口和手动窗口记为 `missed: previous_round_pending`，不写新输入。消费后下一个合格窗口可继续。定时 `at` 窗口遇到仍在排队的手动输入时，结果仍待确认（[§10](#10-一次性提醒)）。其他任务、普通排队输入、已更换的目标和新的 `launch` Session 不匹配。读失败时不能认定上一条已离队。保留检查所需的已接受投递，即使连续跳过超过 100 次并重启也保留；不再需要该证据后恢复常规保留（A.7）。

### 12.6 接口

本节描述修订提案。现行 `loops` 数据面见[服务数据面 §4.7b](../../../design/service-faces.md#47b-loops)。

| 接口 | 种类 | 用途 |
| --- | --- | --- |
| `loop` | 用 `toolRegistry` 注册的工具（Session），提议风险为 `session`（§7） | 本分支的 `start`、`next`、`stop`、`list`（[§5.1](#51-面向模型的文本)） |
| `session.loop.start` | `sessionMethods`（命名空间 `session.loop`），mutating，`interruption: drain` | 客户端开始一个 loop |
| `session.loop.list` | `sessionMethods`，non-mutating，`interruption: report` | 客户端读本分支的 loop |
| `session.loop.stop` | `sessionMethods`，mutating，`interruption: drain` | 客户端停止一个 loop |
| Session 通知 | `{source: "Scheduler", kind: "loop", data: {branchId, loopId, state, round, nextAt?}}` | 记录已变更；`session.loop.list` 是真相 |
| `loops` | 进程组数据面，注册为 shared，在 `host_key("loops")` 提供 dispatcher | `start`、`next`、`list`、`stop`，即 Session 部分调用的 owner 操作；投递 pass、恢复与 `settle_delivering` 保持内部 |

工具与方法对非交互 Session 和 Collaboration member 一律拒绝，与 `schedule` 相同。`session.loop.start` 与 `session.loop.list` 作用于所命名的分支；省略 `branchId` 时到达该 Session 的默认分支，`loops` 数据面中命名了 Session 但未命名分支的请求也一样(timeline branches §20.22)，每个请求读取一次。一轮的工具由目标分支自己的 Permission 状态授权；loop 不携带 policy，也不预批准任何东西。记录是 Scheduler 自己的业务存储，工具与方法都通过同一 typed 服务访问它：Session 部分用 `names.key()` 声明 `loops` 并直接调用原生 `Loops` 绑定，其他语言通过 `loops` 数据面访问同一 owner 操作。投递 pass、恢复与 `settle_delivering` 不在该面上。

工具 `start` 接受 `task`、`note`、`delay_seconds`；`next` 接受 `note`、可选 `delay_seconds` 与可选 `loop_id`；`stop` 接受可选 `loop_id`。省略 `loop_id` 只在本分支恰有一个存活 loop 时可解析。工具结果把下一步需要的 ID、时间及状态写入 `ToolResult.content`，任务和 `note` 提供有界预览并标记截断。`list`、`next`、`stop` 即使指定 ID 也只访问本分支。列表显示最近 `note`；CLI 与 Web 由同一记录读取 `stopped_reason`。客户端现有请求与回复中的 `prompt` 字段兼容方式（是否增 `task`）由实现 PR 确认。

`/loop` 显示用法与本分支的 loop；`/loop <task>` 立即启首轮，后续默认间隔 600 秒；`/loop <interval> <task>` 指定后续间隔；`/loop stop [id]` 停止一个。能解析的行首间隔才从目标中分离。

### 12.7 规则检查

| 规则 | 本节如何满足 |
| --- | --- |
| §4.1 改动他人状态的指令事件 | 一轮是一经 `timelineContext.input` 写入的 `input/message`；由 InputQueue 与 Loop 决定它变成什么 |
| §4.2 交接后不撤回 | Scheduler 从不撤回已投递的一轮 |
| §4.6 模型上下文只含已交接事件 | 一轮只作为目标分支已消费的输入进入模型 |
| §4.9 只有后续决定用到的事实进入 Timeline | 没有 loop 事件；记录在 Scheduler 自己的存储里 |
| ADR 002 D1 | loop 跨 Session 且必须比客户端活得久，因此记录与 pass 属于 process 部件；工具属于 Session |

### 12.8 向机制所有者提出的需求

**R2：按已投递输入读取其所属回合（Loop 所有者）。**

- **受阻：** Scheduler 要等本轮结束后再计时，只知道是否排队不能决定下一轮是否可以发送。
- **现有机制：** [`session.turn.get(inputId)`](../../../design/input-state-read.md) 已有同分支投影：查 `input/consumed` 或 `input/deleted`，从领取处向前定位 `turn/start`，再在同一发布截点查最后边界。多个输入可共享同一个回合。客户端方法只返回边界序号及结局；`inputQueue.pending` 适用的是 schedule D5。
- **需要：** Loop 所有者让客户端 RPC 与可经 `sessions.call` 调用的语言中立只读绑定共用该投影，区分尚未领取、已撤回、进行中和持久终态。执行中和终态都提供归属回合身份；终态另给出 `turn/end.create_at` 与 `TurnOutcome`。工具调用归属应足以将 `next` 绑定到该回合。所有者选择具体读面和归属机制，客户端 RPC 维持兼容。
- **验收：** 同一回合领取的多条输入指向同一终态，后来开始的新回合不能改变归属；撤回的输入无归属回合。重开分支仍能读到同一结束时刻和结局，包括重载结算的失败。读面暂不可用时保持等待。

## 附录 A. 接口细节

### A.1 记录

| 记录 | 字段 |
| --- | --- |
| Job | `id`、`name`、`schedule`(A.4)、`prompt`(文本 ≤ 32 KiB)、`target`(`session` \| `launch`，A.2/§2.1)、`enabled`、`enabled_at?`(恰在 enabled 时必需)、`revision`、`created_by`(`user` \| `tool{session_id,branch_id}`；创建来源)、`disabled_reason?`(`{code, at}`；`code` 为 `session_closed`、`branch_missing` 或 `branch_ended`) |
| 任务目标 `session` | `session_id`、`branch_id`(已存行省略时为 `"main"`；新保存省略时记录该 Session 的默认分支)、`input_mode?`(`queue` \| `steer` \| `append`；默认 `queue`) |
| 任务目标 `launch` | `cwd`、`agent_id?`(一个 Agent profile；缺省为默认 profile)、`policy?`(可选预设)、`max_run_minutes?`(默认 60，A7) |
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

投递历史为每个现存任务保留最近 100 条终态投递，另加 `delivering` 记录、命名 launch 自有 Session 的最后一条记录和 D5 检查所需的已接受投递（§12.5、A.7）。Settings 来源 `schedule` 保存一份含 §7.1 旧字段说明的任务文档。Settings 在写入时与读取持久数据时应用 Scheduler 的文档默认值与校验；Scheduler 直接使用交付的任务。任务写入是 Scheduler 对那份文档的类型化写入，按其修订做 CAS，因此工具与管理保存绝不会静默互相覆盖；这不对其他客户端/文件写入做认证(§7)。`Job.revision` 是所选任务的修订，由 Scheduler 在每次任务变更时推进。它与 CAS 使用的 Settings 不透明文档修订不同。投递记录使用既有 `pluginFiles` 事务(A.7)。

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

### A.2 工具 `schedule`

现行 `schedule` 工具的注册与交互性无关(#30)。当 `config.interactive === false` 或 Session 具有成员角色时处理函数拒绝(A9)；省略 `interactive` 视为 true。C4 在每次调用中提供原始创建配置，而不是实时 Permission 状态。其 `ToolDeclaration` 无 I/O 构建，并为所有动作声明 `persistent_configuration`(A10)。`execute(ToolCall, cancelled): async -> ToolResult` 使用既有的按引用取消 Promise。处理函数在结算前完成自己的清理；ToolExecutor 拥有终态工具事实。已持久化的保存在取消时保持已提交。

规定的 `scheduleJobs`，进程作用域：`call(JobRequest): async -> JobReply`，其中 `JobRequest = {action, job_id?, job?, enabled?, limit?, caller: {sessionId, branchId, cwd}}`，`JobReply = {content: string, records: JSON}` 或附录 C 的 `{code,message}`。调用方分支是 create 保存的投递目标。其依赖绑定遵循 §1.1；包实现这个插件自有业务服务。

| 参数 | 类型 | 规则 |
| --- | --- | --- |
| `action` | `list` \| `get` \| `create` \| `update` \| `delete` \| `set_enabled` \| `run_now` \| `history` | 必需 |
| `job_id` | string | 除 `list`、`create` 外都需要 |
| `job` | 对象：`name`、`schedule`、`prompt`、`input_mode?` | `create`、`update`(部分)；`schedule` 必须是 A.4 的一种形式 |
| `enabled` | bool | `set_enabled` |
| `limit` | integer ≤ 50 | `history` |

`create` 在调用方 Session 与分支保存一个 `session` 目标：工具不能命名目标、不能设置 `launch` 目标，也不能选择模型、Agent 或策略。一个 Session 通过工具创建的任务至多 16 条(A13)；之后的 create 为 `schedule_invalid`。上限计入已禁用及已结算的单次任务，删除后才释放名额。每次保存都遵循 `persistent_configuration` 的权限规则（§7）。每个窗口投递已保存的提示词，变更提示词需要再次通过保存操作的权限检查。任务有未结算的投递时跳过窗口（§3.1），固定目标同时应用 D5（§12.5）。工具保存的任务没有最小间隔。`update` 只改动 `job` 中的字段并保留存储的目标。模型操作限当前分支，授权与更新在同一目标上复核（§7）。`input_mode` 默认 `queue`。保存时不捕获权限：投递的输入在目标分支自己的 Permission 状态下端运行(§3.3)。

把任务与投递 id、以及模型后续动作所需的全部记录放进 `ToolResult.content`。`structuredContent` 只用于持久化/UI。校验失败返回 `isError`，不把服务/协议失败伪装成成功结果。声明展示四种工具输入（§10、A.4）。保存回执给出已启用任务的下次到期时间，说明是仅投一次，还是重复直到禁用或删除。调度形状错误时返回 `schedule: schedule_invalid`，并在 `content` 中给出期望形状及示例；cron、时区和间隔值非法时说明相应要求。被拒绝的创建和更新不写入任何内容。工具列表省略提示词正文。其他任务结果使用至多 4 KiB 的 UTF-8 提示词预览与显式 `prompt_truncated` 标志；任务名至多 256 字节，运行原因至多 512 字节。任务与投递身份留在 `content`，管理记录保留完整数据。模型调用的结构化结果与正文遵守同一分支范围，包括任务预览和投递历史。这些是逐字段上限；列表输出仍随任务数量增长。

`scheduleJobs`、`loops` 数据面接收位置参数中的请求及可选取消信号或 Promise，格式错误返回约定的数据错误。取消或丢弃读取会结束其等待。已交接的修改操作在进程 owner 的任务跟踪器中完成结算及通知，调用方离开后仍完成，已提交的写入保持提交。交接前取消返回 `cancelled`，不写入。原生绑定共用 owner 操作，直接保留类型化结果。

独立的 `loop` 工具动作如下。省略 `loop_id` 时只选本分支唯一存活的 loop；输入无效返回错误并保持记录原状。`ToolResult.content` 返回 ID、状态、已知时刻与原因。

| 动作 | 参数 | 结果 |
| --- | --- | --- |
| `start` | `task`、`note`、`delay_seconds` | 在本分支创建 loop 并报告首轮到期时间 |
| `next` | `note`、`delay_seconds?`、`loop_id?` | 保存本轮决定，省略间隔时沿用现值（§12.4） |
| `stop` | `loop_id?` | 返回已停止记录 |
| `list` | 无 | 列出本分支 loop 及其状态 |

### A.3 管理方法

命名空间 `schedule`，用 `managementMethods` 注册：其声明列出下面的方法(除 `list`、`history` 与 `watch` 外都是 `mutating`)；其 `call(MethodCall, cancelled, progress): async -> MethodReply` 分发它们。参数与结果是 JSON 对象；错误是带附录 C 业务代码的 `{code, message}`。Rpc 负责它们的 JSON-RPC 错误映射。`schedule.watch` 声明 `progress` 而不声明通知(§11.2)。

| 方法 | 参数 | 结果 |
| --- | --- | --- |
| `schedule.list` | `{}` | 带 `next_window` 与最近一次投递的任务，使用规范化记录形状 |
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

| 种类 | 形式 | 规则 |
| --- | --- | --- |
| `cron` | `{cron: "m h dom mon dow", tz?: IANA}` | 五字段，支持列表、区间、步长；`tz` 缺省为控制节点时区；DST 空档时刻跳过，重复时刻只触发一次 |
| `every` | `{every_minutes: n}` | `n` ≥ 1；窗口在 `anchor + k·n`（k ≥ 1），锚点为 `Job.enabled_at`(A.1)：首个窗口在任务保存或启用后一个间隔，因此保存时不投递任何东西，立即运行用 `schedule.run_now` |
| `at` | `{at: RFC 3339 时刻}` | 一个定时窗口，停机或休眠后可补投。重叠结果待定，见 §10。 |

保存的调度恰为上述对象的一种。`schedule` 工具另接收 `{after_minutes: n}`（正整数），在边界换算并存为 `at`；混合形式、未知字段及时间溢出均拒绝。例如：

```json
{"cron": "*/30 * * * *", "tz": "Asia/Shanghai"}
{"every_minutes": 30}
{"at": "2030-01-01T00:00:00Z"}
```

`every_minutes` 是正整数。cron 形式省略 `tz` 时使用宿主本地时区，而非 UTC。`at` 值包含 UTC 偏移量（`Z` 或显式偏移量）。已启用的 `every` 任务总带 `enabled_at`，即窗口计数的保存或启用时刻：新任务与重新启用的任务首窗都在一个间隔之后；保持启用的保存或调度编辑不移动它(A.1)。

固定分钟间隔优先使用 `every_minutes`，所选时区中的日历时间使用 `cron`，特定时刻的一次投递使用 `at`。

重复任务只考虑最近的到期窗口，迟到不足 60 秒时触发，达到 60 秒时记一条 `missed`；更早的重复窗口不重放。已启用的一次性任务只有一个 `at` 窗口，没有迟到上限。手动 `run_now` 窗口独立记账。先前手动输入仍排队时的定时结算结果，以及重启后用于对账的定时窗口标识，仍待确认（[§10](#10-一次性提醒)）。

### A.5 Timeline 与 Capability 机制

每个合格窗口经公开写面写入一条普通输入。固定目标的 D5 检查走 InputQueue 的公开读面（§12.5）。

| 步骤 | 路径 |
| --- | --- |
| 触发 | 定时器计算已启用任务的窗口，按 A.4 处理到期和宽限；通过重叠检查后持久化 `delivering` 和 `run_id` |
| Session 目标 | `timelineContext.input {sessionId, branchId, mode, submissionId:"scheduler:<run_id>", rawBlocks:[{text:"<dim-scheduler …>…</dim-scheduler>"}], content:[{type:"text",text:prompt}]}` → `{inputId,sequence}`。标记文本在 Scheduler 的外部输入边界构造/转义；S2 接受 `RawBlock {text,key?}`，而不是结构化的标记对象。 |
| launch 目标 | `sessions.launch {agent?, cwd, policy?, origin, title}` → `{sessionId,policy}`，其中 `origin` 为 `"automation"`、`title` 为 `job.name`。Agents 选择 profile 的模型并按实时上限收拢策略；Scheduler 不解析这两者。在 `delivering` 记录上持久化 Session 身份与回复中的 `policy`，起它的停止定时器，然后向该 Session 的 `main` 分支写入同一形状的输入。除此之外什么都不调，之后也不跟随该 Session。 |
| 结算 | `{inputId,sequence}` → `delivered` 并带 `input_event_id`。确定性拒绝 → `failed: <code>`；目标消失类代码同时禁用任务(A.3)。 |
| 不确定回复 | `reloading`、`publication_unknown`、`ambiguous` 或传输失败 → `timelineContext.lookup {sessionId,branchId,submissionId}`(§A.6)。 |
| 错过 | 超过宽限的重复窗口记为一条 `missed`；一次性窗口补投一次（A.4）。 |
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
| 守护进程错过了窗口 | 重复窗口按宽限记 `missed`；一次性窗口按 §10 补投 | 先检查原窗口与提交回执 |

恢复绝不重写已结算记录，也绝不重发窗口。在持久化 `delivering` 与输入回复之间崩溃，由下次启动时的 `timelineContext.lookup` 结算；在 launch Session 已创建、其身份尚未记录时崩溃，会留下一条没有记录命名的 Session(附录 F 的已知限制)，而它的记录不命名任何 Session，因此没有查询能到它，它以 `detail: launch_reply_unknown` 结算为 `lost`。查询总是以该趟开始时其记录持有的身份为目标，因此 launch 回复在调用方自己的快照过期之后才到达的投递，会对 launch 出的 Session 对账，而不是凭过期的副本结算为 `lost`。携带其 Session 的 launch 记录以任何状态恢复其停止定时器，`delivered`、`lost` 或 `failed` 皆可：定时器就是记录携带的 `deadline_at`，它属于被 launch 的 Session，直到保留期移除该记录为止(A.7)。每条 `delivering` 记录每个定时器节拍查询一次，总共至多五次，跨重启累计。`accepted` 回答把它结算为 `delivered`；第五次不带事实的回答把它结算为 `lost`(§3.1)。恢复会在查询任何东西之前，把存储的 `attempts` 已达上限的记录结算为带 `detail: lookup_budget_exhausted` 的 `lost`。每个节拍在查询之前持久化递增后的 `attempts`，因此在两次尝试之间崩溃不会重新开始计数。“未结期间永不被清理”因此仍然成立，同时有了上限：目标持续失败的任务，既不会无界增长记录，也不会写两次。

初始进程发布不是查询回答。在 `processActivity.activated()` 完成之前，恢复不发送查询，也不持久化尝试，因此存储记录保持原样。发布之后，来自所有者代次停止或加载的 `reloading` 回答是真实回答：它按本节所述计入上限，包括第五次回答结算为 `lost`。

### A.7 运行存储与保留期

进程所有者打开一个 `pluginFiles` 作用域，使用 `scheduler/runs.json`(相对宿主授权根)。其文本是一份 JSON 文档 `{ "version": 1, "runs": [Delivery] }`，`Delivery` 定义见 A.1。宿主的 S10 `{version:1,text}` 信封是另一层：Scheduler 只提供内层 JSON 文本，从不读写该信封本身。任务仍只存于 Settings；一条投递记录任务身份与该窗口做了什么，而不是另一份可编辑的任务配置。

内层 v1 不变并保留旧字节：它解码 `state` 为本文状态之一的投递，也解码本次变更之前写下的状态名——`skipped`、`submitted`、`running`、`completed`、`cancelled`、`timed_out`、`lost`、`launching`——按它们写入时的不变量。新记录使用 §2.2 的词表并省略不再适用的字段。没有迁移过程重写该文件，版本保持 1，因为没有已写记录改变含义。投递还可以携带 `attempts`，即已为它进行的 `timelineContext.lookup` 尝试次数。该字段是增量且可选的：缺少它的记录读作零，重启后的第一个查询通道就是第一次尝试。本次变更之前写入的状态中没有 `delivering`，因此更早构建的存储记录绝不会缺少该字段。投递还记录它到期时所依据的任务修订号 `job_revision`；没有该字段的记录无法证明其依据仍然有效，永不禁用其任务(A.3)。

文件缺失意味着没有投递历史。在这个持久化边界上，拒绝畸形 JSON、缺失或未知版本、非法记录字段与重复 `run_id`。不自动重置、重写、备份或迁移非法字节。读取时校验一次，之后直接传递类型化记录。已提交格式的变更需要新的内层版本与明确的兼容决定。旧读取方把不认识的字段或状态视为非法数据并拒绝写入([runs.rs](../../../../crates/dim-agent-scheduler/src/runs.rs))；因此本设计写出的文件在降级时以 `invalid_data` 被整体拒绝，绝不会被静默丢弃或重置，`attempts`、`released` 与 `job_revision` 和状态 `delivering`、`delivered` 一样属于这一类。版本保持 1，因为没有已写记录改变含义；降级可读性不在提供范围内。任务文档遵循同一规则：本设计保存的任务携带 `target`，因此不认识该字段的较早版本的读取器会拒绝整个文档，保留其字节，只有 Scheduler 在升级前不可用；不提供任务文档的降级可读性，旧构建拒绝它而不重写。

每次投递转换使用既有 `scope.withLock` 读/改/`file.replace` 事务。`delivering` 记录先于输入或 launch 的输入持久化；在进行任何 `sessions` 调用之前释放文件事务。不增加 JavaScript 互斥、存储服务、日志或会成为另一权威的内存副本。读取或替换失败会停止新的投递并暴露存储失败；它不是空历史，也不是已确认的转换。清理停止新窗口、结算自有操作与待写记录，然后关闭文件作用域。

保留期遵循 [S2 §8.7](../appserver/sessions-service.md#87-删除运行用的-session)。按 `ended_at` 为每个现存任务选择最近 100 条终态投递，以 `run_id` 作为稳定次序，并保留所有 `delivering` 记录及 D5 仍需核对的已接受投递；A.6 限制了交接保持未结的时长，因此本设计写出的每条记录最终都会成为终态并可被清理，包括在恢复时计数耗尽的那条。本次变更之前写入的非终态记录——`submitted`、`running` 或 `launching`——按原样解码并保留：没有东西结算它，最近 100 条终态选择永远不会选中它，它也永不被清理。这以这类记录的数量为上限，拥有它们的任务是仅草稿期的旧任务(#317)。launch 投递的停止定时器在记录存在的整个期间从 `deadline_at` 运行，因此停止时刻未到的记录不可被清理；这是在线 I/O 所有权，不是持久化的待办状态。

只有来自 Scheduler 自己成功 `sessions.launch` 回复的 Session 身份才会被删除。`session` 目标指向的 Session 永不被删除，投向 `session` 目标的投递所命名的 Session 同样如此。旧 `reuse` 任务启动的 Session 仍归该任务所有：删除任务会删除它，而改变该任务目标的保存会转而释放它。释放是在记录本身上退役所有权：在其可选字段中设置 `released` 标志，记录保留其记录的 `session_origin: launch`，每条记录保留原位置，`schedule.history` 展示相同的投递，已释放记录与任何其他记录一样被保留并报告，较早版本的读取器会把携带 `released` 的文件整体拒绝为 `invalid_data` 且不重写。保留期通道还会从文档重新推导释放——目标已设置且遗留 `reuse` 绑定命名某 Session 的任务会释放该 Session 的 launch 记录——因此自身释放写入失败的保存会在下一趟自愈；删除在任务离开文档之前释放。该规则只覆盖旧 `reuse` 绑定——唯一命名 Session 的遗留字段：旧 `create` 或工具保存的任务没有这种绑定，其 launch 来源记录遵循普通保留规则。运行记录决定是哪一个 Session(§2.3)：记录带 launch 来源的 Session 属于启动方，任务只是复用的 Session 是外来的，永不被删除。fork 与外部提供的 Session 身份永不被删除。在移除最后一条携带该自有 Session 身份的过期记录之前调用既有 `sessions.delete`，且只在 Session 的停止时刻之后。失败或不确定的删除保留该记录并暴露其失败；下一次保留期通道重新读取它，而不是使用单独的清理队列。删除确认后，原子地移除过期记录。因此删除与记录移除之间崩溃会留下可用于对账的身份。失败的清理可能暂时保留超过 100 条终态记录。没有持久化 Session 身份的丢失启动仍是附录 F 的已知限制。

在启动恢复、每次投递结算与 `schedule.delete` 之后运行一次保留期通道。若失败清理后仍有过期记录，经所有者的定时器每分钟重试一次，即使没有剩余任务或新投递。每次通道先读投递快照，再读当前 Settings 任务引用；任一读取失败就跳过删除与清理，保留全部记录并报告失败。不可用的 Settings 文档绝不意味着 reuse 任务已被删除。因读取失败跳过的通道按同一分钟节奏重试。

## 附录 B. 完整冲突表

| 场景 | 顺序 | 结果 | 所有者 |
| --- | --- | --- | --- |
| 窗口投递进行中执行 `run_now` | — | 手动窗口记为 `missed: previous_delivery_unsettled`；不写第二次(A.6) | Scheduler |
| 一个节拍里两个窗口到期 | — | 按各任务检查重复窗口宽限、未结交接及 D5 | Scheduler |
| 目标分支忙 | 先前事实 < 运行输入 | 输入排队；在运行中的回合结束后被消费(A5) | InputQueue、Loop |
| 固定目标任务的上一个输入仍在目标队列中 | — | 重复窗口和手动窗口记为 `missed: previous_round_pending`。定时 `at` 窗口遇到排队的手动输入时，结果仍待确认（§10、§12.5）。 | InputQueue、Scheduler |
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
| 守护进程跨过窗口停机 | — | 重复窗口沿用宽限，一次性窗口按原记录补投一次（A.4） | Scheduler |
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

#2388 通过发布装配的两个工具、CLI、Web 与真实输入路径验收。三轮跟进构建应原样保留目标，更新 `note`，`stop` 后不再投递；触及 7 天上限即结束。覆盖长回合、未领取、撤回、多个输入同回合、跨回合迟到 `next`、重载与丢回执，断言无重叠、不重复计漏；一或两次漏调带提示续轮，成功 `next` 清零，连续三次则 CLI、Web 显示 `unanswered`。分别检验 v1 存活、等待、终态、在途及无效存储。验证 WorkspaceWrite、ReadOnly、`disallowedTools`、兄弟分支/其他 Session/`launch` 的可见性，及管理端并发改变目标。D5 单测定时与手动窗口、消费后继续、更换目标和连续跳过超过 100 次后重启。评测场景和基线见 §5.1。

另用可控时钟，经管理方法与 `schedule` 工具验证以下流程：

1. 每种调度种类产生预期窗口，包括 DST 空档/重叠与 `at` 自我禁用。重启保留 `enabled_at`；编辑已启用任务保留锚点，而禁用/重新启用会重置它。缺少锚点的启用配置被拒绝且字节不变。
2. 到期的 `session` 任务恰好向保存分支写入一条带标记与提示词的输入，记录读作 `delivered`；不向任何其他 Session 写入，任何地方都不存在报告输入。验证默认 `queue` 以及存储的 `steer` 与 `append`。
3. 工具 create 保存调用方的 Session 与分支，不能设置目标、模型、Agent 或策略；工具 update 保留存储的目标；第 17 条工具创建的任务为 `schedule_invalid`。
4. 管理 `schedule.save` 设置 `launch` 目标；到期窗口用保存的 Agent 与收拢后的预设启动一个非交互 Session，向 `main` 写入一条输入，并记录带启动回复给出的停止时刻的 `delivered`。记录中不再跟随该 Session。验证 Session 在停止时刻被停止且不早于它，以及任务不存储任何被捕获的权限。
5. 超过宽限的重复窗口记为一条 `missed`，不启动、不写输入。睡眠或重启时，对符合投递条件的一次性任务按 A.4 补投一次，即使已迟到至少 60 秒。结算后仍占名额，再次重启不重发。即使保存回复不确定，`after_minutes` 也只换算一次。
6. 触发时目标已消失的投递以对应代码结算 `failed` 并禁用任务；`schedule.list` 显示原因，保存清除它，后续窗口不再触发。
7. 丢失的投递回复由查询结算：任一次尝试回答 `accepted` → `delivered` 且无第二条输入；`unknown`、`reloading`、`ambiguous` 或传输失败保持 `delivering` 并计入上限，不写入(第 9 项)。
8. **未结重叠。** 任务仍有 `delivering` 投递时，它的下一个到期窗口记录 `missed: previous_delivery_unsettled`，不写输入，且该记录计入保留期；同一状态下的 `schedule.run_now` 为手动窗口记录自己的 `missed` 投递并不写入。
9. **有界查询。** 查询持续回答 `unknown`、`reloading`、`ambiguous` 或传输失败的 `delivering` 记录，在第五次这类回答时结算为 `lost`，`detail` 命名该回答；记录可清理，且不再写入任何输入。写入从未提交的窗口是 `lost`，而不是 `failed`。
10. 带 `delivering` 记录重启：无重复输入、无重复启动；启动从未得到回复的记录结算为 `lost: launch_reply_unknown`。带停止时刻已过的 `delivered` launch 记录重启：停止该 Session，绝不在其停止时刻之前删除它。较早构建留在 `launching`、`submitted` 或 `running` 的记录按原样保留。
11. 旧文档：任何旧 `mode` 的工具保存任务投递到其保存 Session 与分支；用户 `create` 任务映射为 launch 目标；有 Session 的用户 `reuse` 任务映射为该 Session 的 `main`；没有的用户 `reuse` 任务映射为 launch。每种都能读取、投递并往返，且不重写旧字节。旧 `reuse` 任务启动的 Session 仍随其任务；任务只是复用的 Session，以及其他所有目标 Session，在任务删除后存活。
12. `schedule.history` 读取新词表，并且仍能解码本次变更之前写下的记录；非法内层字节被保留。
13. 保留期保留未结的 `delivering` 记录与每个任务最近 100 条终态投递；启动的 Session 只在其停止时刻之后被删除；删除失败保留记录并重试。
14. `schedule.watch` 以新运行词表流式送出，每个状态一项，最后一项 `terminal` 为 true。
15. 工具创建的任务在非交互与成员 Session 中被拒绝；`schedule` 在 WorkspaceWrite 下被询问，在 FullAccess 下被允许。
16. 缺失或失败的 Scheduler 行不阻塞原生 Session；管理命名空间回答 `service_unavailable`，工具回答卸载通知。
17. **每个任务一条未结写入。** 窗口 B 到期时投递 R1 仍是 `delivering`，窗口 C 到期时 R1 仍是 `delivering`。B 与 C 各记录一条 `missed: previous_delivery_unsettled`，且都不写输入；R1 在查询结算它之前保持 `delivering`。
18. **尝试次数跨重启保留。** 存储的 `attempts` 为二的 `delivering` 记录，在重启后的下一个通道进行第三次查询尝试；在持久化一次尝试与发送其查询之间崩溃，仍计入该次尝试。
19. **缺少 attempts 读作零。** 存储的 `delivering` 记录没有 `attempts` 时读作零次尝试，重启后的第一个查询通道就是第一次尝试。
20. **在途写入不会被 `unknown` 结算。** 查询回答 `unknown`，记录保持 `delivering` 且该次尝试计入；之后的查询回答 `accepted`，记录结算为 `delivered`，且没有写入第二条输入。
21. **查询预算耗尽。** 存储的 `delivering` 记录 `attempts` 已达上限，在重启后读取时结算为带 `detail: lookup_budget_exhausted` 的 `lost`；不为其发送任何查询，也不写输入。
22. **初始发布。** 宿主未发布进程期间，Scheduler 不发送 `timelineContext.lookup`，也不持久化尝试；释放发布后执行一次真实尝试。存储的计数上限在发布后结算且不发送查询。等待期间宿主关闭或代次卸载保持记录与尝试不变，留给下次启动。恢复的过期停止定时器在发布后执行，不产生 60 秒重试。

**一次性窗口的有条件验收。** 若所有者在 §10 选择推迟投递，将 `at` 设为 09:00，并在 08:59 为同一任务和有效目标接受一条 `run_now` 输入。让该输入在定时窗口到期时以及重启后仍保持排队。验证任务保持启用，原窗口保持到期，没有写入定时输入或终态 `missed` 记录。手动输入消费后，验证原 09:00 窗口恰好写入一条输入，结算后禁用任务，再次重启也不重复投递。

## 附录 E. 假设

| # | 假设 | 依据 | 被拒后的影响 |
| --- | --- | --- | --- |
| A1 | 持久格式 `cron`、`every`、`at`；工具还接受相对 `after_minutes` | 功能列表("recurrence")；判断 | 格式改变 |
| A2 | 重复窗口 60 秒宽限；一次性窗口迟到补投 | 判断 | 其他错过检测 |
| A4 | 每个窗口一条投递；只有超过宽限的重复窗口记为 missed，一次性窗口仍可在恢复时到期 | 判断 | 排队或补做投递 |
| A5 | 目标分支忙时投递排队，在运行中的回合结束后被消费 | 判断 | 忙目标丢窗口 |
| A6 | 失败或不确定的投递不为该窗口重试，也不回退到其他目标 | 判断 | 回退策略 |
| A7 | `max_run_minutes` 默认 60，作为 launch 目标的停止时刻 | 判断 | 启动工作无界 |
| A8 | 每个现存任务最近 100 条终态投递 | 数量为判断；所有权/顺序遵循 S2 §8.7 | 其他保留期 |
| A9 | 工具只在交互式 leader Session 可用；其他处处理函数拒绝 | [Overview §6.2](../overview.md#62-约束) 约束 15；判断 | 启动的 Session 也能创建任务 |
| A10 | `schedule` 保持 `persistent_configuration`；提案 `loop` 使用已有 `session` | #2388 修订方案；现有 Permission 类别 | 新的风险类别或审批政策 |
| A11 | 工具创建的任务使用调用方的资源节点 | 判断（overview §6.3） | 允许其他节点 |
| A13 | 每个 Session 通过工具保存的任务至多 16 条，且工具保存的任务没有最小间隔 | 判断；条数限制的是 agent 能留下多少任务，而每次保存都需要变更持久配置的权限，且一个任务永远不会同时有两次未结写入(A.2、§3.1) | 工具创建任务无上限 |
| A14 | 删除任务不停止正在运行的 launch Session | 判断 | 删除即停止 Session |

已定：投递是任务的唯一效果；一个任务一个目标；工具不能设置 launch 目标，也不能设置任何模型、Agent 或策略；`queue` 为默认模式；目标消失会禁用任务；§2.3 的旧记录映射；运行历史存于 `pluginFiles`；不投递运行结果；启动的 Session 权限是经实时收拢的预设(E2)；FullAccess 允许 `persistent_configuration`(E1)；守护进程存活(E5)；作用域([ADR 002](../../adr/002-plugin-scope.md))。

## 附录 F. 就绪与交付边界

下表记录基础版的交付边界。#2388 的待审取舍与新增读面见 §12.5 和 §12.8；当前设计 PR 获确认后分别交付 `loop` 和 `schedule`。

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
| 测试 | 经管理方法、`schedule` 工具与 CLI 线上测试的公开流程，使用能保持回合的脚本化模型；不新增私有辅助单元测试(AGENTS.md Testing) |
