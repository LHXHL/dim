# Modality

状态：草案。总体设计：[overview §4 插件目录](../overview.md#4-插件目录)、[ADR 002](../../adr/002-plugin-scope.md)。阶段：P3。语言：由提供方执行的类别优先使用 TypeScript（[overview 附录 C](../overview.md#附录-c-实现语言)）。

> **适配器按提供方、按调用解析。** [#40](https://github.com/arcships/dim/issues/40) 在 [#19](https://github.com/arcships/dim/issues/19) 中决定：Modality 在任务需要时解析适配器，而不是把适配器收集为依赖。每次先读被调模型的提供方专属副本、再读家族名副本（A.2）。内置适配器只提供家族名副本，把提供方 key 留给专用适配器。解析到的副本通过 `operations` 回答服务什么；解析到兜底副本不代表支持未知提供方。两级读取都未取得副本时，只有受影响的操作不可用，Modality 保持 Active。这些可选读取不产生依赖或重载关系。

> **P3：按 rutis 现有能力重新设计。** rutis 是外部依赖，本文向 rutis 提出的需求已撤回（[原则 §4 第 8 条](../../../architecture/rust-agent/principles.md)）。

Modality 是一个进程插件（[ADR 002](../../adr/002-plugin-scope.md)：任务与提供方连接在各 Session 间共享），是九个类别非对话式多模态工作的唯一入口：图像、视频、语音、音乐、音频、3D 资产、动作、实时和 OCR。它按类别报告可用性及原因，按操作从它自己的 `modality` 设置文档解析默认模型（显式 → 配置的默认值 → 经 Provider 选择自动解析），运行异步任务（提交、状态、等待、取消）并通过 `pluginFiles`（扩展）保存，并持有绑定到发起客户端连接的实时连接。提供方适配器内置于 Modality，或由进程内的 Rust 适配器插件以 `modalityAdapter` 的进程副本提供；在 Provider 暴露执行操作之前，外部语言适配器完全无法执行媒体，而 Provider 目前不提供该操作（[Provider 管理 §3.8](../appserver/provider-management.md#38-适配器的媒体执行)），因为 `submit`、`wait`、`cancelRemote` 和 `realtimeOpen` 携带不可序列化的 `ModalityConnection`；OCR 作为控制节点上的宿主任务运行，由 Modality 经 HostPlatform 的受限 spawn 启动所解析目标的 helper——Apple Vision 用本构建自带的 `dimcode` helper，插件提供的目标用其进程插件提供的 helper。它的方法是它注册到 `managementMethods` 的命名空间 `modality`：关于宿主的进程插件方法，由 Rpc 分发，从不提供给已配对的远程设备。Modality 的设置（含其操作默认值）是业务配置，存放在它自己的 Settings 业务来源中，经 Settings 类型化操作写入，在使用时读取。它有一个 Session 部分和一个分支部分（[#2242](https://github.com/arcships/dim/issues/2242)）：名为 `modality` 的 Session 部分贡献唯一的模型可见工具 `modality`（动作 `capabilities`、`submit`、`status`、`wait`、`cancel`；`params` 是 owner 校验的开放对象；声明中不含类别或适配器 schema），分支部分在 Permission 本就要询问时向审批提示补充计费与视频不可取消的事实。该工具经 `modalityTasks` 提交和读取，不持有任何模态状态；任务、并发、计费、轮询、取消、恢复与保留仍在这里，Timeline 只记录工具调用及其文本结果。没有进程插件的 Session 不声明该工具。Rust 实现位于 `dim-modality` crate，它依赖 App Server 提供 Settings 服务与管理方法；OCR helper 的契约与 Apple Vision 引擎位于 `dim-ocr` crate；产品的安装器把它们与执行 aimux 媒体操作（A.2）的内置 `dim-modality-aimux` 适配器一起加入进程装配。

## 1. 结构

```mermaid
flowchart LR
  subgraph PROC["进程（控制节点）"]
    Mod["Modality：目录、任务、实时、<br/>内置适配器"]:::new
    AdPlug["适配器插件<br/>modalityAdapter 服务"]
    Rpc["Rpc<br/>读取 managementMethods"]
    Prov["Provider：模型选择、<br/>连接解析"]
    Set["Settings 业务来源 modality"]
    Store["pluginFiles（扩展），含二进制"]
  end
  subgraph NODE["控制节点"]
    HP["控制节点的 HostPlatform"]
    OCR["OCR helper：dimcode（Apple Vision）"]
  end
  CLI["CLI dimcode modality、image、ocr、realtime"]
  AdPlug -->|"按提供方解析"| Mod
  Mod -->|"每个 OCR 任务"| HP
  HP --> OCR
  Mod -->|"校验模型、解析连接"| Prov
  Mod -->|"记录、输入、结果"| Store
  Mod -->|"使用时读取"| Set
  Rpc -->|"modality.* managementMethods"| Mod
  CLI -->|"modality.* 方法"| Rpc
  classDef new fill:#d3f9d8,stroke:#2b8a3e,color:#000
```

所有依赖都是同一作用域的进程服务（[ADR 002 D3](../../adr/002-plugin-scope.md)）。适配器查找是 [#40](https://github.com/arcships/dim/issues/40) 在 [#19](https://github.com/arcships/dim/issues/19) 中决定的按任务解析：Modality 每次调用先读被调模型的提供方专属副本、再读家族名副本，不声明适配器依赖；两级读取都未取得副本时解析为空，因此重载由下一次调用看到，既不门控也不重载 Modality。这样每个提供方至多选中一个适配器；该适配器是否服务某个操作仍由它自己回答（A.2 `operations`）。§9.1 说明为何这不需要运行时改动。Rpc 按调用在 `managementMethods` 中查找 Modality 的 `modality` 命名空间，不随它重载（[方法 §3.2](../contracts/session-boundary.md#32-管理方法)）。只有 A.3.1 的 Session 部分与分支部分依赖 Modality，且只经 `modalityTasks`；没有其他 Session 或分支部分依赖它的任何接口。

| 部分 | 作用域 | 依赖 | 提供 |
| --- | --- | --- | --- |
| `Modality` | 进程（控制节点） | Provider 的模型选择（`ModelSelectionHost`）与非对话连接解析；`pluginFiles`（UTF-8 与二进制），分页读取使用 `pluginFiles.read`；Settings 业务来源 `modality`；按提供方适配器副本、并以家族名副本兜底的按调用读取（[#40](https://github.com/arcships/dim/issues/40) 已决定，A.2）；控制节点的 HostPlatform（OCR）；诊断 | `modalityTasks` 与 `modalityTargets` 进程服务；把 `modality`（`modality.*`）注册到 `managementMethods` |
| 适配器插件 | 进程 | 各自的提供方依赖 | `modalityAdapter` 提供方专属副本（以该提供方的 id 为 key）；内置适配器只提供服务没有专属副本的提供方的家族名副本（A.2） |
| `ModalitySession` | Session | `toolRegistry`、`sessionScope`（cwd 与 Session id）；按调用读取 `fileAccessFacts`；在 apply 时可选读取 `modalityTasks` | 唯一的 `modality` 工具（A.3.1） |
| `ModalityApproval` | 分支 | `permission`（它注册的建议随该部分结束） | 在 Permission 询问处补充计费与视频不可取消事实的审批建议（A.3.1） |

**依赖的契约：**[方法](../contracts/session-boundary.md)契约（注册到 `managementMethods` 的命名空间、每次调用的进度接收器、绑定连接的通知）；按提供方适配器副本、并以家族名副本兜底的按调用读取（[#40](https://github.com/arcships/dim/issues/40) 已决定，§1 与 A.2）；Provider 的模型选择（`ResolveModelSelection::resolve`，拒绝不可选的显式模型；[AuxiliaryModel](../appserver/auxiliary-model.md)）、用于选项列表的可选模型读取（§9.2），以及每个适配器操作与实时会话所需的非对话连接解析（[overview 附录 B.2](../overview.md#b2-app-server-进程插件)，§9.3）；`pluginFiles`（扩展），含二进制原子替换与格式版本（[App Server README](../../../../crates/dim-app-server/README.md#trusted-plugin-storage)）；带隔离的 HostPlatform spawn（[HostPlatform](../../../architecture/rust-agent/plugins/HostPlatform.md)，隔离补充见 [overview 附录 B.1](../overview.md#b1-session-与分支-capability)）。
**此处定义的契约：**类别与操作标识符；`modality` 设置文档中的默认值 key `modality.<category>` 与 `modality.<category>.<operation>`（Modality 自有；Provider 不持有任何 key）；`modalityAdapter` 与 `modalityTasks` 服务（A.2 与 A.3；`modalityAdapter` 目前是进程内 Rust 绑定，因为它的调用携带不可序列化的 `ModalityConnection`，而 `modalityTasks` 是语言中立的；Rust 绑定见附录 G）；`modality` 设置文档及其 schema；任务记录与结果格式（管理面提交的记录为格式版本 1，Session 提交的记录为格式版本 2）；`modality.*` 方法与 `modality.realtime.event`、`modality.realtime.ended` 通知。Provider 对模态一无所知；Modality 在适配器之外不了解任何提供方特有语义。

## 2. 数据与状态

```mermaid
flowchart TB
  subgraph PS["pluginFiles（扩展），Modality 根目录（控制节点）"]
    Rec["tasks/id/task.json：记录 v1，含 revision"]
    In["tasks/id/input/：内联输入文件（二进制）"]
    Res["tasks/id/result/：结果文件（二进制）"]
    Work["tasks/id/work/：执行方的工作目录"]
  end
  subgraph SET["Settings 业务来源 modality"]
    Cfg["操作默认值 modality.image.* 与<br/>modality.ocr，<br/>并发与保留上限"]
  end
  subgraph MEM["Modality 内存（不持久化）"]
    Idx["client_task_id 索引"]
    Run["运行中的工作：令牌、轮询循环、子进程"]
    RT["实时会话：connection_id、所属连接、channel"]
    Av["按类别与维度的可用性快照"]
  end
  Mod["Modality"] -->|"在每任务锁下原子替换"| Rec
  Mod --> In
  Mod --> Res
  Mod -->|"每个任务一个工作目录"| Work
  Mod -->|"modality.configure 经 Settings 所有者写入（CAS）"| Cfg
  Rec -->|"apply 时重建"| Idx
  Cfg -->|"使用时读取"| Mod
```

任务记录是唯一的持久状态；索引在 `apply` 时从记录重建，非终态记录由启动规则（§4）结算。运行中的工作与实时连接从不重建。Modality 设置（含操作默认值）是业务配置（[ADR 002 D4](../../adr/002-plugin-scope.md)），按 Modality 声明的 schema 经 Settings 类型化操作写入业务来源 `modality`：变更是带通知的数据更新，下次使用时读取，从不触发重载（A16）。适配器插件集合是 loader 行中的结构性配置。Modality 每次调用先读被调模型的提供方专属副本、再读内置适配器提供的家族名副本，不声明依赖（§1、A.2）。任务的 `node` 指明其执行方所在的节点（A15）；OCR 在控制节点上运行，指明其他节点的任务以 `node_unavailable` 失败，因为没有别的节点的 HostPlatform 可达。没有 Timeline 状态，没有 `StateCell`；竞争写入的顺序由每任务锁下的记录 `revision` 决定。

`defaults` 成员按操作 key 每项一条，每项是一个 Provider 模型引用。图像操作使用按操作的 key，本设计中不设类别回退；`modality.` 前缀是设置名，不是又一层嵌套：

```json
{
  "defaults": {
    "modality.image.generate": {"providerId": "openai", "modelId": "gpt-image-2"},
    "modality.image.edit": {"providerId": "openai", "modelId": "gpt-image-2"}
  }
}
```

## 3. 流程

### 3.1 提交、等待与取回（`dimcode image generate`）

```mermaid
sequenceDiagram
  participant C as CLI
  participant R as Rpc
  participant D as Modality
  participant P as Provider
  participant A as Adapter
  participant S as Process storage
  C->>R: modality.task.submit，带内联文件
  R->>D: 调用
  D->>P: 校验模型（显式或设置中的操作默认值），解析连接
  D->>S: 写入 queued 记录 rev 1 与输入文件
  D-->>C: task
  D->>S: 写入 running 及已解析的执行方
  D->>A: submit(job, connection, cancel)
  A-->>D: remote_handle
  D->>S: 写入 remote_handle
  C->>R: modality.task.wait
  A-->>D: 输出文件与数据
  D->>S: 在锁下终态写入，比较 revision
  D-->>C: task succeeded
  C->>R: modality.task.result 分块
  C->>C: 写入 --out 文件
```

CLI 自行读取输入并写出输出；Modality 只在其存储根目录内写入（A7）。

### 3.2 在控制节点上运行 OCR

```mermaid
sequenceDiagram
  participant C as CLI
  participant D as Modality
  participant H as 控制节点的 HostPlatform
  participant E as 所解析目标的 helper
  C->>D: modality.task.submit ocr.recognize
  D->>D: 读取目标的描述（A.2）
  D->>H: spawn 描述中的可执行文件与参数（受限）
  H->>E: 运行
  H-->>D: result.json、text.txt、page-NNNN.png（layout）
  D-->>C: task succeeded，带 data.pages
```

Modality 没有 Session，因此 OCR 在控制节点上运行。`node` 参数与 `node_unavailable` 保留在契约中：指明控制节点以外节点的任务以 `node_unavailable` 失败，因为没有别的节点的 HostPlatform 可达。

OCR 目标是宿主目标：`local/apple-vision`（本构建自带的 helper）或 `local/pp-ocr`（进程插件提供的 helper，A.2）。Modality 以同一方式启动两者：读取目标的描述——可执行文件、其参数与必须可读的路径——并经 HostPlatform 的受限 spawn 启动（§7、A.14）；其产物与参数见 A.1 与 A.2。Modality 不点名任何产品可执行文件：描述属于目标，Apple Vision 目标的描述属于本构建。

### 3.3 实时连接

```mermaid
sequenceDiagram
  participant C as CLI connection
  participant R as Rpc
  participant D as Modality
  participant A as Adapter
  C->>R: modality.realtime.open
  R->>D: 携带连接通知接收器调用
  D->>A: realtimeOpen(connection, params, cancel)
  A-->>D: channel、transport、connection?
  D-->>C: { connection_id, transport, connection? }
  C->>R: modality.realtime.send 帧
  A-->>D: 提供方事件
  D-->>C: modality.realtime.event 通知，仅发往发起连接
  C->>R: modality.realtime.close
  D-->>C: modality.realtime.ended 通知 { connection_id, reason }
```

会话在以下情况结束：`close`；发起它的客户端连接结束，此时静默结束，因为已无处可写；提供方结束它；`direct` 连接的 `expires_at` 到期；连续 10 分钟既无 `send` 也无提供方事件（A9）；Modality 卸载，尽力以 `unloaded` 上报；以及进程退出。慢客户端会被传输的持有额度断开，其会话随之结束。会话没有任务记录、从不持久化，也不会在守护进程重启后恢复。帧有上限：`send` 的数据解码后超过 1 MiB 以 `invalid_input` 失败且会话保持打开，而提供方消息超过套接字自身的上限（WebSocket 库的默认值）属于套接字失败，会话以 `ended {reason: "error"}` 结束。每个进程至多四个会话；超过时 `open` 在任何提供方调用之前以 `realtime_limit` 失败。来自非发起连接的 `send` 与 `close` 以 `not_found` 拒绝。

### 3.4 Capability 列表与默认模型

`dimcode modality` 和 Web 设置页调用 `modality.capabilities`，返回每个类别与操作及其可用性原因、可选选项、已持久化的默认值，以及任务或使用方现在会使用的模型。不隐藏任何内容，也没有 `--all`。每个不可用的类别或操作都按维度显示原因，例如“not in this build”“Apple Vision needs macOS 12 or later on Apple Silicon”“the PP-OCR plugin is not running”“the PP-OCR plugin needs an update”“no adapter”“not configured”“no adapter for the configured model”（决策 E16）。最后一项由 Modality 已采纳的业务配置（`modality` 设置文档中的默认值或显式模型，及其 Provider 连接）对照 Modality 能解析到的适配器得出（§9.1）。

图像操作是第一个实现切片，产品构建现在为该切片的一部分内置了适配器：内置 `dim-modality-aimux` 适配器（A.2）经 aimux 服务 `generate`，并在提供方的包读取编辑输入文件时服务 `edit`，而 `enhance` 仍是没有任何构建服务的适配器操作，因此以 `adapter` 原因报告 `unavailable`。可用性是运行时的属性，并按模型回答：安装后 `available` 即为 true，具体服务什么由 `operations` 针对任务所指的模型决定。内置家族名副本为 A.2 列出的内建目录提供方回答图像 `operations`。自建提供方的 UUID 没有专属副本时，仍会解析到家族名副本，该副本的 `operations` 按模型的协议族回答（A.2）：路由到 OpenAI 兼容族的模型被服务，路由到兼容族之外的模型报 `adapter` 原因。已解析的适配器若不为 Provider 列出的任何模型服务，不算缺少适配器，并如实说明：图像操作仍用 `adapter` 维度，报“the adapter serves no image model Provider lists”，其选项是已声明的模型，每个都 `available: false` 并带上没有适配器运行它的原因，因此选项从不声称能运行一个其操作会拒绝的模型。`understand` 为 Session 使用方解析目标（§9.4）。可配置性是设置的属性：只要模型在该操作的选项中（无论是否有适配器服务），`configure` 就接受任何有默认 key 的 A.1 操作的默认值，因此默认值可以在运行时落地之前持久化；保存后的默认值显示 `available: false` 及其原因，本构建不能运行的操作仍保持 `available: false` 及其 `build` 或 `adapter` 原因。主机目标例外：只有在本机能运行时才可配置（A.2.1）。流程测试配置 fixture 适配器服务它们所覆盖的适配器操作，端到端流程则让内置适配器对着桩提供方运行。

当 Modality 无法为任何 Provider 候选模型解析到适配器时，图像任务操作、其已声明的选项以及这些选项中的默认值都报告 `adapter`，详情为 “No image adapter in this build”。

可用性要说清缺失的事实，而不是最接近的表象。适配器通过 `categories`（A.2）声明本构建实现了哪些类别，与具体模型无关。没有任何已解析适配器声明的类别报 `build`；音乐、音频、3D 资产与动作这四个类别本来就没有实现。适配器声明了该类别、但没有任何 Provider 模型服务时，报 `configuration`，详情为 “No configured model serves `<category>.<operation>`”；ChatGPT 计划预览是唯一已配置 Provider 时，图像生成会点名该计划自身缺失的能力（#1929）。候选模型存在、但其提供方绑定不服务该操作时，报 `adapter`，详情为 “No available adapter serves `<category>.<operation>`”。图像操作沿用上文的措辞与上一段的规则：构建中没有图像适配器时图像操作报 `adapter` 与 “No image adapter in this build”；而没有 Provider 模型声明某个图像操作时，该操作报 `configuration`。

Realtime 选项跟随 Provider 的传输声明：列表不经解析到的适配器的 `operations` 收窄，因此不服务 realtime 的提供方专属副本会让声明过的模型仍留在选项中。每个模型是否可用仍由它自己的绑定决定：绑定须可用并服务该操作；否则该模型留在列表中、标为 `available: false` 并带该绑定的原因，`realtime.open` 以 `unavailable` 拒绝。已存在的提供方副本缺少某个操作时，不会重试家族名副本。完全没有已声明的 realtime 模型时，已实现 realtime 类别报 `configuration`；一旦存在任何 realtime 候选，没有任何候选绑定服务的操作保持 `adapter` 维度并点名该操作，而服务它但不可用的绑定报 `runtime`。

`dimcode modality set-default image.generate <provider>/<model>` 和 Web 页调用 `modality.configure`，由它按操作的选项校验模型（A.3）。该操作提供的 Provider 模型即使标为 `available: false` 也可以保存。OCR 宿主目标必须能在本机运行（A.2.1）。随后经所有者写入（Settings CAS）把默认值写入 Modality 自己的 `modality` 设置文档。`model: null` 清除该默认值。回复与 `modality.capabilities` 返回的是同一个快照，含新的 `revision`，客户端无需再读一次。

任务先使用请求中的显式 `model`，省略时使用该操作 key 已持久化的默认值。两者都缺失时进入自动解析。Provider 的全局默认选择是该操作的可用选项时优先使用，否则取第一个可用选项。适配器操作的选项沿用 Provider 的 Modality 声明顺序（§9.2）。显式模型或已持久化的默认值不再可选时任务失败（`model_unavailable` 或 `default_unavailable`）；解析出的模型没有可用适配器服务时以 `unavailable` 失败。Modality 从不替换成别的模型。只有默认值缺失时才进入自动解析，因此清除默认值即恢复自动解析。解析出的模型写入任务记录，之后默认值变化不影响它。

`image.understand` 使用同样的解析但没有任务：Modality 经 `modality.capabilities` 与 `modalityTargets` 暴露生效目标。Session 使用方是 [ImageUnderstanding](../../../design/plugins/ImageUnderstanding.md)，它每次工具调用时解析目标（§9.4），独立于对话模型。

`modality` 来源只有用户作用域：操作默认值属于用户，不属于项目。来源缺失时读为空默认值。这些方法是对 protocol-v3 的增量管理方法；旧 daemon 返回 `unknown_method`，客户端把该类别显示为不可用。旧产品的 `modality-settings.json` 不导入；将来的迁移是另一项改动。Provider 记录、模型描述符与聊天默认选择不变；Modality 不存 Provider 或 Session 状态，也不写 Timeline 事件。

## 4. 时序与冲突

Modality 不是分支工作：轮次与分支事实从不影响任务。竞争由每任务锁下的任务记录 `revision` 裁决。

```mermaid
sequenceDiagram
  participant C as Client
  participant D as Modality
  participant A as Adapter
  participant S as Task record
  Note over C,S: 情形 1，取消与完成竞争
  C->>D: modality.task.cancel
  A-->>D: 输出就绪
  D->>S: 第一个终态写入持有锁并胜出
  D->>S: 第二个写入看到终态 revision，被丢弃，其文件被删除
  Note over D,S: 情形 2，带运行中提供方任务的重载或重启
  D->>S: apply 读取记录
  alt running，有 remote_handle 且其适配器可用
    D->>A: wait(handle) 仅观察，从不重新提交
  else queued、宿主任务或无句柄
    D->>S: interrupted，未能在恢复中存活
  end
```

适配器那一行对每份适配器副本都成立；其余各行今天即成立。

| 场景 | 结果 | 负责方 |
| --- | --- | --- |
| 适配器插件重载 | Modality 从不随适配器重载。运行中的适配器调用可能被中断；其任务变为 `interrupted`，从不重新提交。新调用先读被调模型的提供方专属副本、再读家族名副本，因此重载只影响该适配器服务的操作。有句柄的任务只通过记录的副本轮询恢复，不把句柄交给另一个副本；实时连接关闭 | Modality |
| Modality 重载 | Modality 重新激活前 `modality.*` 返回 `unknown_method`，Rpc 不重载；在途调用遵循[方法](../contracts/session-boundary.md)契约；disposer 取消本地工作，终止运行中的 OCR helper，关闭实时连接，为宿主任务和无句柄任务写入 `interrupted` | Rpc、Modality |
| 设置变更 | 下次使用时读取；重新计算可用性；已有任务保留其已解析的执行方；不重载 | Modality |
| 以相同 `client_task_id` 重复 `submit` | 返回已有任务 | Modality |
| 等待期间客户端脱离 | 任务继续；该客户端的实时连接关闭 | Modality |

完整表格见附录 B。

## 5. 上下文映射

Session 工具（A.3.1）让模型以一次普通工具调用及其结果看到任务。结果的文本给出任务 id、状态、执行器、每个结果文件的名称、媒体类型、大小与真实路径，以及有上限的转写或 OCR 文本；`structuredContent` 为 `{ taskId, state, files: [{ name, mediaType, bytes }] }`，供不解析文本的客户端使用。二者都不是 Session source，也不复制任何东西：结果文件只有在客户端导入后才成为 Session 文件（[Session sources](../appserver/session-sources.md#committed-representation-and-compatibility)）。上下文中不出现图像块，模型也看不到别的 Session 的记录、进度或诊断；可用性与默认值只经工具的 `capabilities` 回复到达模型。因此压缩、子分支和非交互 Session 不受影响。

## 6. 接口（摘要）

| 接口 | 类型 | 用途 |
| --- | --- | --- |
| `modality.capabilities` | 管理方法 | 每个类别与操作，含可用性原因、可选选项、已持久化的默认值、生效模型与设置 revision |
| `modality.configure` | 管理方法 | 先校验，再在 Modality 的 `modality` 设置文档中设置或清除一个操作默认值（所有者写入，Settings CAS）；返回新快照 |
| `modality.task.submit/status/list/wait/cancel/result` | 管理方法 | 任务生命周期；分块二进制结果取回 |
| `modality.realtime.open/send/close`、`modality.realtime.event`、`modality.realtime.ended` | 管理方法及绑定连接的通知 | 实时会话 |
| `modalityTasks` | 进程服务，无 key | 与任务方法相同的操作，供其他进程插件使用 |
| `modalityTargets` | 进程服务，无 key | 向进程使用方回答某个操作当前解析到的目标，或它不可用的原因（§9.4）；无任务、无凭据 |
| `modalityAdapter` | 进程内 Rust 绑定（A.2），进程服务，按提供方 id 的专属副本加家族名副本；按调用读取，不声明适配器依赖（§1、A.2） | 由提供方执行的类别 |
| `ocrHelper` | 进程服务，无 key，由插件的进程行提供；Modality 每次调用时读取（§9.1） | `local/pp-ocr` 目标的描述：可执行文件、参数、可读路径（A.2.1） |
| `modality` 设置文档 | 业务配置（Settings 来源，schema 由 Modality 声明，经 Settings 类型化操作写入） | 操作默认值、上限；使用时读取 |
| `dimcode modality`、`image`、`video`、`speech`、`music`、`audio`、`asset`、`motion`、`ocr`、`realtime` | CLI | 方法的薄客户端 |

详见附录 A。

## 7. 安全

- 所有 `modality.*` 方法都是管理方法（它们消耗提供方额度并运行宿主进程）：只由进程插件提供，从不提供给已配对的远程设备（[方法](../contracts/session-boundary.md)）；RemoteGateway 从不提供它们。
- 经认证的 loopback Web 入口只被提供 `modality.capabilities` 与 `modality.configure`；任务、实时与结果方法对浏览器客户端保持不可用。回复包含模型标识、可用性原因与设置 revision，从不包含凭据、任务记录或结果。
- 凭据由 Provider 每次调用时解析；从不出现在记录、结果、诊断或错误中。
- Apple Vision 的 helper 是本构建自带的 `dimcode` 可执行文件，由 Modality 经 HostPlatform 的受限 spawn 启动：输入可读；任务的工作与临时目录以及 OCR 缓存可写；无网络；有超时与输出上限（A14）。其路径是正在运行的二进制，从不来自请求数据。
- 插件提供的 OCR helper 从其描述启动（A.2）：可执行文件、参数与可读路径来自插件进程服务的描述，从不来自请求数据。Modality 把任务输入加入这些可读路径，并让任务的工作目录成为 helper 唯一的可写路径；无网络；`SystemServices::None`；操作自身的超时与输出上限（A14）。
- 不提供隔离的平台——Windows，以及 `PATH` 上没有 `bubblewrap` 的 Linux——以与 agent 命令相同的方式无隔离运行 helper；任务的 executor 记录 `confined: false`（A.4、A14）。
- 输入经过大小检查并复制进任务目录后才受理提交；OCR helper 与提供方适配器读取的是这份自有副本。Modality 从不在其存储根目录之外写入；文件仅所有者可访问。
- 实时事件只发往发起连接。

## 8. 规则检查

规则：[principles §1 与 §4](../../../architecture/rust-agent/principles.md)，[ADR 002](../../adr/002-plugin-scope.md) D1–D5。

| 规则 | 本文如何符合 |
| --- | --- |
| §4.1 改别的模块拥有的状态时写指令事件 | Modality 只改自己的任务记录；操作默认值是 Modality 自己的业务配置，经 Settings 对其 `modality` 来源的类型化所有者写入（CAS）设置，不涉及 Timeline。 |
| §4.2 交接后不能撤回 | 不适用：Modality 不向其他模块交接 Timeline 对象；任务终态在其锁下只决定一次。 |
| §4.3 只用 before 回调在写入前干预 | 不适用：Modality 不注册 before 回调，也不在 Session 或 RPC 入口加检查；它只校验自己方法的参数。 |
| §4.4 核心机制不带业务含义 | Modality 不要求 Timeline、Dispatcher 或 Rpc 做任何改动；Provider 不持有任何按使用方划分的 key；Modality 显式传入模型。 |
| §4.5 决定前读完整个批次 | 不适用：Modality 不读任何 Timeline 事件。 |
| §4.6 模型上下文只含交接后被读取的事件 | Modality 不写任何模型可见内容；结果只作为其他插件拥有的普通输入进入模型。 |
| §4.7 插件之间只通过公开事件和服务交互 | Modality 只通过公开服务使用 Provider、Settings、`pluginFiles`、HostPlatform、先读被调模型的提供方专属副本再读家族名副本的 `modalityAdapter`（§1、A.2）以及插件提供的 `ocrHelper` 服务。 |
| §4.8 向机制所有者提通用需求 | Provider 的可选模型读取与 Provider 的非对话连接在 §9 中提出。适配器查找不需要机制改动（§9.1）。 |
| §4.9 只有后续决定要用的事实才进 Timeline | Modality 不写 Timeline 事件；任务记录留在 `pluginFiles`，操作默认值与其他设置在它的 Settings 业务来源中。 |
| §1 Capability 与 App Server 边界 | Modality 是进程插件，不是 Capability；业务代码在它自己的包中，App Server 只分发它注册到 `managementMethods` 的命名空间。 |
| ADR 002 D1 作用域跟随状态所有者 | 任务与提供方连接在各 Session 间共享，因此 Modality 是进程作用域。 |
| ADR 002 D2 不设接线模块 | 适配器查找先读被调模型的提供方专属副本、再读家族名副本（A.2）；本设计不设接线模块。 |
| ADR 002 D3 依赖跟随作用域 | 所有依赖都是进程服务。适配器按调用先读被调模型的提供方专属副本、再读家族名副本，因此缺少某个适配器只影响其操作。 |
| ADR 002 D4 结构性配置与业务配置分离 | 适配器插件是 loader 行；操作默认值与上限是 `modality` 来源中的业务配置，经 Settings 写入，使用时读取。 |
| ADR 002 D5 合同语言中立 | `modalityTasks` 与各方法以中立形式给出。`modalityAdapter` 在其调用携带 `ModalityConnection` 期间不是（§9.3，[#1613](https://github.com/arcships/dim/issues/1613)）：在 Provider 暴露执行操作之前该服务没有线上形态，因此附录 G 就是它今天的绑定。 |

## 9. 向机制所有者提出的需求

规则：[principles §4 第 8 条](../../../architecture/rust-agent/principles.md)。每项给出问题、考虑过的现有机制、通用能力、对顺序与重载的影响，以及所有者和 issue。

| 需求 | 所有者 | 五项内容 |
| --- | --- | --- |
| 从对端节点导入的服务在链路断开期间保持登记，调用以 `node_unavailable` 直接失败 | rutis，[#5](https://github.com/arcships/dim/issues/5) | 见 [ExternalAgent §9](ExternalAgent.md#9-向机制所有者提出的需求) |
| 运行时服务按名字暴露给非 Rust 插件 | 运行时，[#4](https://github.com/arcships/dim/issues/4) | 见 [session access §9](../contracts/session-access.md#9-向机制所有者提出的需求)；只有 Modality 的 TypeScript 实现需要它 |
| Provider 提供可选模型及其声明能力的只读契约 | Provider，[#790](https://github.com/arcships/dim/issues/790) | [§9.2](#92-provider-只读契约) |
| Provider 的非对话连接 | Provider，[#799](https://github.com/arcships/dim/issues/799) | [§9.3](#93-provider-非对话连接) |
| `modality.image.understand` 的 Session 图像理解使用方 | Modality 提供目标读取；Agent/Prompt 所有者拥有使用方，[#798](https://github.com/arcships/dim/issues/798) | [§9.4](#94-session-图像理解使用方) |

Settings 业务来源与 `pluginFiles` 补充是对其他插件的改动，列在 [overview 附录 B.2](../overview.md#b2-app-server-进程插件)。

### 9.1 按任务适配器查找

**已撤回：运行时已经提供。** 该需求是：对进程服务做按调用解析，既不门控使用方，也不产生重载关系。运行时的“在显式 key 上的可选读取”正是如此，且 Dim 已经把同一契约的多份副本放在动态 key 上——Session 的 `McpServer` 与 skill `Contribution`（[rutis 用法 §3.5](../rutis-usage.md#35-各运行时如何解析名字)）。按提供方命名每份副本还去掉了该需求唯一额外的东西：枚举当前可用的提供方——Modality 总是知道它在路由的模型的提供方，从不需要名单。§1 与 A.2 陈述由此形成的契约；不向运行时或 rutis 提任何改动。

适配器 capability 的推导使用所选副本的 `available` 和 `operations`（A.2）。独立的 `ocrHelper` 也按调用可选读取：helper 缺失、Pending、Failed 或正在重载时只隐藏其目标，不门控或重载 Modality（A.2.1）。

### 9.2 Provider 只读契约

- **问题。** `modality.capabilities` 必须从 Provider 能选择的模型中计算 `options` 与自动解析。Provider 的模型选择端口只解析单个模型，而目录读取是客户端管理方法，因此进程所有者无法枚举可选集合及其声明能力。
- **现有机制。** 单模型选择端口无法按操作能力过滤。新增客户端方法会把管理面暴露给所有者并重复目录。Provider 侧的只读契约由 [#790](https://github.com/arcships/dim/issues/790) 单独跟踪。已交付：`dim-agent-capabilities` 中的进程 host 端口 `SelectableModelsHost`，由 Provider 与配置式模型配置提供，其 `selectableModels` 读取枚举执行时接受的模型及其声明能力。
- **需要的能力。** 该读取是按执行形态定制的：未声明 `text` modality 的模型、非 chat 模型以及未声明文本上限的模型都不会出现，因此 Modality 路由到的图像、视频、语音、音乐、音频、资产、动作与实时模型全部缺失。Provider 在同一端口上新增一次读取 `selectableForModality`，返回它为非对话用途会选择的每个模型、该模型目录条目声明的 `<category>.<operation>` id，以及目录把它解析到的那条路由的 `ModelProtocol`——按协议家族的解析据此分派（A.2）。它应用与 `selectableModels` 相同的 provider、账号、模型、路由、凭据与状态规则，但去掉上述三项对话要求。
- **顺序影响。** 每次 `capabilities` 调用和任务提交时读取；不重载，不涉及 Timeline。
- **所有者/issue。** Provider，[#790](https://github.com/arcships/dim/issues/790) 与本次改动。

### 9.3 Provider 非对话连接

- **问题。** 图像生成与编辑适配器需要按调用取得模型的端点、协议与凭据材料。Provider 只为 `ModelRequest` 解析连接。
- **现有机制。** `ProviderConnectionResolver` 绑定 `ModelRequest`；适配器不能拥有 Provider 凭据，Modality 也不能存储它们。
- **需要的能力。** 由 Provider 拥有的、按调用解析模型非对话连接的能力，只用于该次调用，从不持久化，也不返回给客户端。Provider 在其自己的页面上定义该合同（[provider management §3.6](../appserver/provider-management.md#36-供进程-owner-读取的可选模型)）：输入、回复、可选性与凭据规则以及生命周期。端口是 `dim-agent-capabilities` 中的 `ResolveModalityConnection` 与 `ModalityConnectionHost`，`ModalityTarget` 携带模型标识与操作；Modality 按适配器调用（`submit`、`wait`、`cancel_remote`）解析它并把连接传给适配器。适配器调用它，不持有凭据。
- **顺序影响。** 提交时解析；不重载；凭据从不进入任务记录、结果、诊断或错误。
- **所有者/issue。** Provider，[#799](https://github.com/arcships/dim/issues/799)。

### 9.4 Session 图像理解使用方

- **问题。** Session 图像理解使用方需要 Modality 当前的操作目标，独立于对话模型。
- **现有机制。** `session.model.update` 与 Prompt 采纳的配置选择对话模型，而非图像理解目标。在浏览器里选择正是该需求要排除的仅浏览器默认值。
- **需要的能力。** Session 图像理解路径经 Modality 的 `modality.image.understand` 默认值（显式 → 默认值 → 自动）解析其模型，或等价的类型化交接。该交接是一次类型化读取：进程服务 `modalityTargets` 回答某个操作当前解析到的目标，或它不可用的原因，采用与 `modality.capabilities` 相同的优先级与原因措辞，按调用读取，既不门控也不重载 Modality，也不返回凭据。Modality 拥有并提供这次读取（它是 Modality 作用域的进程服务）；使用方是 [ImageUnderstanding](../../../design/plugins/ImageUnderstanding.md)，它拥有工具及其请求。
- **顺序影响。** 每次工具调用；不新增事件类型（普通工具调用与结果事实）；不重载。
- **所有者/issue。** Modality 提供 `modalityTargets`；Agent/Prompt 所有者拥有使用方，[#798](https://github.com/arcships/dim/issues/798)。

## 附录 A. 接口细节

### A.1 类别与操作

| 类别 | CLI | 操作 | 输入 | 结果 | 执行方 | 默认值 key |
| --- | --- | --- | --- | --- | --- | --- |
| `image` | `image` | `generate`、`edit`（图像，可选 mask）、`enhance`（`upscale`、`restore`、`denoise`、`sharpen`、`remove_background`、`colorize`）、`understand`（图像；只做选择，使用方是 Session 图像理解路径） | 提示词、文件；`understand` 为图像 | 图像文件；`understand` 为文本 | Provider | `modality.image.generate`、`modality.image.edit`、`modality.image.enhance`、`modality.image.understand` |
| `video` | `video` | `generate`、`edit`、`enhance` | 提示词、文件 | 视频文件 | Provider | `modality.video` |
| `speech` | `speech` | `synthesize`、`transcribe` | 文本或音频 | 音频文件；或 `data: { text, segments: [{ start_ms, end_ms, text }] }` 加 `transcript.txt` | Provider | `modality.speech.synthesize`、`modality.speech.transcribe` |
| `music` | `music` | `generate` | 提示词 | 音频文件 | Provider | `modality.music` |
| `audio` | `audio` | `generate` | 提示词 | 音频文件 | Provider | `modality.audio` |
| `asset` | `asset` | `generate` | 提示词、可选图像 | 3D 文件 | Provider | `modality.asset` |
| `motion` | `motion` | `generate` | 提示词 | 动作数据文件 | Provider | `modality.motion` |
| `realtime` | `realtime` | `voice`、`transcribe`、`avatar` | — | 会话 | Provider | `modality.realtime` |
| `ocr` | `ocr` | `recognize` | 图像或 PDF | `data: { pages: [{ page, text? }], textTruncated? }`，页文本合计不超过 1 MiB，超出的页面只带 `page`；`result.json`；`text.txt`；`layout` 模式下每个栅格化页面一个 `page-NNNN.png` | 宿主 helper（`local/apple-vision`，或插件提供的目标） | `modality.ocr` |

图像理解是图像类别中的一个操作，其默认值由 Modality 解析（`modality.image.understand`）。它的使用方是 [ImageUnderstanding](../../../design/plugins/ImageUnderstanding.md)，通过 §9.4 的类型化交接读取。图像操作使用按操作的 key，本设计中不设类别回退；其他类别先解析按操作的 key，再解析类别 key（A3）。输入之外的操作参数由各适配器声明，并在提交时校验（A4）；宿主操作自行声明其参数：`ocr.recognize` 接受 `params.outputMode`，取值为 `"text"`（默认）或 `"layout"`（A.2）。CLI 只为 A.1 声明的输入提供具名参数——提示词或文本、输入文件、`image edit --mask`（一个输入文件，其名称写入 `params.mask`）以及 `image enhance MODE`（`params.mode`）——其余参数一律走 `--param KEY=VALUE`。

操作的规范能力 id 是 `<category>.<operation>`，例如 `image.generate` 与 `realtime.voice`；Provider 的 `modalityCapabilities` 声明使用同一组字符串，快照携带这两个字段而不再重复 id。不存在别名（`image.read` 不是别名），实时子调用也没有 id：`open`、`send`、`close` 与 `event` 是方法，`realtime.voice`、`realtime.transcribe` 与 `realtime.avatar` 是实时能力。本构建通过内置适配器服务 `realtime.voice`；另外两个以 `adapter` 维度上报，其 detail 指名该操作，例如 “No available adapter serves realtime.transcribe”。

### A.2 适配器与 OCR

服务 `modalityAdapter` 的作用域为进程，分两级副本：以提供方 id 为 key 的专属副本，以及专属副本不可读时使用的家族名兜底副本。Modality 先读被调模型的提供方专属副本、再读家族名副本，不声明适配器依赖。提供方副本缺失、Pending、Failed 或正在重载时可以兜底；两级读取都未取得副本时，受影响的操作不可用，Modality 保持 Active。每个 key 只有一个绑定。重复的提供方 key 使尝试绑定它的适配器行失败；必需行失败使装配失败，可选行失败只影响该行。内置适配器只提供家族名副本，把提供方 key 留给专用适配器。

携带连接的调用传入的是一次调用的凭据材料，而非可序列化数据，因此媒体适配器是进程内 Rust 绑定。在 Provider 暴露执行操作之前，外部语言适配器不提供任何媒体操作（[Provider 管理 §3.8](../appserver/provider-management.md#38-适配器的媒体执行)，[#1613](https://github.com/arcships/dim/issues/1613)）。所选副本的 `operations` 回答它是否服务某个操作；已存在的提供方副本缺少该操作时，不触发家族名兜底。`categories` 是可用性读取的、与模型无关的声明：它区分本构建实现了某个类别与没有实现，而 `operations` 仍是按模型的回答。取消通过丢弃调用（或发送绑定的取消请求）停止适配器的本地工作。错误是数据 `{ code, message }`，`code` 为 `invalid_input`、`unavailable`、`provider_error` 之一。

| 方法 | 类型 | 请求 | 回复 |
| --- | --- | --- | --- |
| `available` | 同步 | `{}` | `{ available: bool, reason? }`；每次使用时读取，变化时不重载 |
| `categories` | 同步 | `{}` | `[category]`：本适配器实现了哪些 A.1 类别，与具体模型无关；可用性分类读取它（§3.4） |
| `operations` | 同步 | `{ model: {providerId, modelId}, protocol }`；`protocol` 是调用方知道路由时连接解析出的 `ModelProtocol`，启动恢复时缺省 | `[{ category, operation, params_schema }]` |
| `submit` | 异步 | `{ job: Job, connection: ModalityConnection }` | `{ remote_handle? }` |
| `wait` | 异步 | `{ task_id, remote_handle?, connection }`；进度以该调用上的 `{ fraction?, message? }` 通知送达 | `{ files: [{ name, media_type, path }], data? }`；`path` 位于作业的工作目录内 |
| `cancelRemote` | 异步 | `{ remote_handle, connection }` | `{ outcome: "cancelled" \| "unsupported" \| "already_finished" }` |
| `realtimeOpen` | 异步 | `{ connection, params }`；提供方事件以该调用上的 `{ channel_id, event }` 通知送达，直到关闭 | `{ channel_id, transport, connection? }`；`transport` 为 `relay` 或 `direct`，`connection` 是 `direct` 会话的短期提供方材料 `{ kind, url?, token?, offer?, ice_servers?, expires_at? }` |
| `realtimeSend` | 异步 | `{ channel_id, frame: { kind: "text" \| "audio" \| "control", data } }` | `{}` |
| `realtimeClose` | 异步 | `{ channel_id }` | `{}` |

`Job` 为 `{ task_id, category, operation, model: {providerId, modelId}, params, files: [{ name, media_type, path }], work_dir }`。每个输入的 `path` 都是 Modality 存放在 `modality/tasks/<task_id>/input/<name>` 的文件的绝对路径。`node_path` 来源不跟随最后一个链接地打开一次，按提交预算限长，经 `pluginFiles` 复制并边复制边哈希；提交后源文件被删除或替换不会改变已接受的输入。`work_dir` 是任务的 `modality/tasks/<task_id>/work` 目录，调用前创建；每个结果文件解析为其中的普通文件。调用携带的 `connection` 是 `ModalityConnection`，即 Provider 非对话连接解析返回的 Rust 形态（`kind`、`provider_id`、`model`、端点与凭据材料，以及 `realtime.*` 用途下目录条目的 `realtime: { protocol, path }` 声明）。它不是数据：仅为一次调用按值传入，从不存储、记录日志、返回或序列化，这也是适配器服务目前只在进程内的原因（A.2，[#1613](https://github.com/arcships/dim/issues/1613)）。该声明是 Provider 对条目 `metadata.raw.realtime` 的读取；条目未声明的模型，以及从不携带它的配置模型 profile，会在适配器被调用之前以 `unavailable` 拒绝，消息为 “The model declares no realtime transport”。中继从连接的 base URL、声明的 `path` 与模型 id 组合出套接字地址，因此路径由目录条目声明，从不推导。

产品内置适配器是 `dim-modality-aimux` crate：aimux 的词汇留在适配器内部。它服务 `image.generate`、`image.edit`、`video.generate`、`speech.synthesize` 与 `speech.transcribe`，按目录提供方 id 绑定；并对任何条目声明了 openai-realtime 传输的模型服务 `realtime.voice`，因为实时会话由连接构建，而不是由厂商行决定。中继以连接的 base URL 加声明的路径和作为查询的模型 id 连接，`http` 与 `https` 变为 `ws` 与 `wss`；它发送连接的头部与 bearer、经连接的代理连接、把文本帧写成 JSON 并把音频帧写成解码后的字节，并在提供方关闭、套接字失败或十秒内写不出一帧时结束会话。它不承载控制帧——控制帧属于 `direct` 传输。凡是其媒体模型由某个 aimux 厂商包执行的内建目录提供方都有一行（openai、google、xai、grok-build、elevenlabs、fal、deepgram、assemblyai、cartesia、gladia、groq、replicate、stability-ai、recraft、black-forest-labs、luma-ai、runway、kling、hume-ai、mistral-ai、rev-ai、minimax、minimax-cn、minimax-coding-plan、minimax-cn-coding-plan、bytedance）；其余内建专有厂商没有行、不服务任何媒体操作。每行只服务其包实际实现的操作，行不服务所问操作时直接拒绝，不会从行回落。四个 MiniMax 行按模型收窄：其 aimux 提供方只把原生 H3 媒体 id——视频为 `MiniMax-H3`、`MiniMax-H3-Highspeed`、`MiniMax-H3-Lite` 与 `MiniMax-H3-Max`，图像为 `MiniMax-H3-Image` 与 `MiniMax-H3-Image-Highspeed`——路由进包，其余 id 一律落回 OpenAI 兼容基座预设（会带真实凭据执行），因此这些行只对原生 id 答可用、对其余每个 id 拒绝，包括 legacy 的 `image-01` 与 `video-01`（#1928）。这些行的目录认证把凭据放在 `x-api-key` 头部，而包发送 Bearer 令牌，因此提供方构造时把该值桥接过去——同一来源、同一请求，该头部不再与之同上线路。bytedance 行的包接受任意模型 id，中转别名已表明它不需要收窄。id 不匹配任何行的提供方仅在白名单放行时回落到家族：自建提供方的规范小写 UUID、Dim 账号中转（`dimcode-api-oauth`），或本构建带有契约测试的两个聚合网关（`aihubmix`、`zenmux`）。其余无行的内建 id，其媒体模型无论声明什么都报 `adapter` 原因：这些 id 背后的厂商既没有文档化端点，也没有文档化兼容包能消费的响应形状，在那里列为可用的模型会发出读不回结果的计费请求。被放行的提供方改为按模型的协议族解析：协议族由可选模态模型快照逐模型携带，每次适配器调用也从连接的解析携带；路由到 OpenAI 兼容族的模型被服务——视频生成与图像操作经 openai-compatible 包，语音合成与转录经 openai 包（这是这个族唯一服务它们的 aimux 包）——路由到兼容族之外的模型没有媒体绑定，报 `adapter` 原因。回落按模型、也按族作答：模型 id 以提供方识别的切词命中 Ark 词族（`seedance` 或 `doubao-seedance`）的视频生成模型，只在 Dim 账号中换上绑定 bytedance 包（#1927）——Ark 视频 API 是与兼容族 `/videos` 不同的路由（`/contents/generations/tasks`，包创建并轮询的异步任务，中转的 id 正是该包接受的别名）；在 aihubmix、zenmux 与自建提供方上，同样的 id 由 operations 与 submit 一致拒绝，因为那里没有任何文档化 Ark 线路形状的依据。模型 id 以同样切词命中 Seedream 词族（`seedream` 或 `doubao-seedream`）的图像模型，在每个无行提供方上由 operations、submit 与 wait 一致拒绝——Seedream 端点默认返回图像 URL，而兼容包只读取内联 `b64_json`；bytedance 厂商行是它的逐模型路由，中转则保留其 OpenAI 图像包（#1927）。在自建提供方的 UUID 上，厂商前缀之后以 `gpt-image-` 或 `chatgpt-image-` 开头的图像模型 id 按整个图像操作拒绝——operations、submit 与 wait 一致——因为裸 UUID 没有已验证的响应合同：绑定对这些 id 会剥掉 `response_format`，默认回答图像 URL 的网关会发出读不回回答的计费生成，而没有东西能把它与回答字节的透传区分开。两个白名单网关还多答一层检查：目录中的图像条目，除非其端点文档证明了内联形状——厂商前缀之后以 `gpt-image-` 或 `chatgpt-image-` 开头的 id（这些模型按两家网关都透传的 OpenAI Image API 返回 base64），或 aihubmix 已发布端点模式（`/call/schema/models/{id}/endpoints`）在 `/v1/images/generations` 上列出带内联值的 `response_format` 的条目——否则被拒绝；网关自己的模式服务对其回答 `model_not_found` 的条目，无论其家族文档如何一律拒绝。两者都核不到的条目——模式只列 `url`、没有 `/v1/images/generations` 端点、根本没有文档化的模式，或 zenmux 无公共模式描述的非前缀行——列为不可用并报 `adapter` 原因：在那里列为可用的模型会发出读不回回答的计费生成。中转的图像生成是唯一例外：它的网关回答的就是 OpenAI Image API，因此它的图像操作留在 openai 包；收到失败响应时付费作业可能已经启动，因此适配器不会自动重试该中转的图像请求。兼容图像绑定默认向自己的网关要求同样的内联字节——调用经 provider options 发送 `response_format: "b64_json"`，厂商前缀之后以 `gpt-image-` 或 `chatgpt-image-` 开头的模型 id 不发该字段，因为这些模型不带字段也返回内联字节。内联格式是调用方在这个绑定上可以传的唯一 `response_format`，无论用哪种拼写携带：任何其他值都是包无法读取的回答形状，因此 submit 在发出任何请求之前以 invalid input 拒绝——调用方不能要求 `url` 的原因，与上述词族被排除的原因是同一个。在这些前缀 id 上，调用方显式给出的同一个内联值也随默认一起不发：严格的 GPT Image 端点拒绝该字段的存在，而不带字段的回答是同样的字节。被放行的网关违背其文档化合同、忽略该字段而只回答 `data[].url` 时，仍然读不出来，在 HTTP 200 后报告没有图像；这是记录在案的已知限制，直到上游包学会下载图像 URL。`openai-codex` 没有行：aimux 的 codex 包对图像模型回答 `NoSuchModel`，因此它声明的图像模型报 `adapter` 原因。`image.edit` 只由读取编辑输入字节的包服务：openai（因此包括 Dim 账号中转）、google、fal、replicate、black-forest-labs 会读取；stability-ai、recraft、luma-ai 只服务 `image.generate`；包对某个模型报告不接受文件输入时，该模型也不提供 edit。xAI 的图像模型因该包回答 `NoSuchModel` 而报 `adapter`，其转录与合成模型则被服务。自建提供方声明的媒体模型按上述回落、由模型的协议族决定服务或拒绝。其他 A.1 类别（音乐、音频、3D 资产、动作）没有对应行，保持 `build` 原因。内建目录没有为 Amazon Bedrock 声明任何媒体模型，因此 Bedrock 连接不服务媒体操作。安装后 `available` 即为 true；服务范围按模型由 `operations` 回答，端点不可达是某次调用的失败，而不是能力。视频是唯一可恢复的操作：`submit` 把提供方的操作引用存为句柄，`wait` 轮询它并把结果流式写入文件，因此重启恢复同一作业而不会重新发起；开始后一小时仍未结束的作业以 `provider_error` 失败，避免永不结束的作业一直占用调度槽位。该上限同样约束在途的状态请求与两次轮询之间的等待，因此挂起的请求会在截止时失败，而不是跑满连接更长的超时。aimux 对已启动的视频作业不提供取消，因此 `cancelRemote` 回答 `unsupported`，提供方作业会在其一侧跑完并计费。输出文件的媒体类型从返回字节读取，提供方返回与请求不同的格式时，按实际返回记录。

`available` 在不重载的情况下报告运行时可用性（例如提供方端点不可达）。若某个操作的可用适配器都不服务已配置或显式指定的模型，则报告为“no adapter for the configured model”，其提交以 `unavailable` 失败。`image.understand` 不是适配器操作：它由一个可选的视觉模型服务，且只做选择。OCR 不是适配器：它是宿主任务，其目标是本构建提供的宿主目标之一 `local/apple-vision` 或 `local/pp-ocr`，两者都从目标发布的描述启动（A.2.1）；当 `local/pp-ocr` 未提供时，它不是选项，`modality.ocr` 仍解析 `local/apple-vision`。指明控制节点以外节点的任务以 `node_unavailable` 失败。`wait` 以 `task_id` 指名它等待的作业；当 `submit` 返回了 `remote_handle` 时，适配器可以改用它。带已存储 `remote_handle` 的 `wait` 必须能在新一代中工作；不返回句柄的适配器以 `task_id` 记录自己进行中的工作，且仅限同一代内，因此无法恢复。

helper 以目标的描述调用（A.2.1）：描述中的 `executable` 与 `args`，后接 `--input <path> --artifacts <dir> --output-mode <text|layout>`。它打印一行 JSON：成功时打印 `{"ok": true, "pageCount": N}` 并以 0 退出，类型化拒绝时打印 `{"ok": false, "error": {"code", "message"}}` 并以 2 退出；其他退出码表示失败。其产物是 `result.json`、`text.txt`（即文档的 `text`），以及仅 `layout` 模式下每个栅格化页面一个 `page-NNNN.png`。所有名字都是单个组件，`settle_output` 因此无需例外。`result.json` 为 `{ text, pageCount, pages: [{ page, text, width, height, imagePath?, regions: [{ text, confidence, polygon }] }] }`：`page` 从 1 开始，与 `data.pages` 是同一字段、同一编号；`imagePath` 指出该页的图片文件，`text` 模式下缺席（栅格化页面的图片被丢弃）；`regions` 两种模式都有，`confidence` 在 [0, 1] 内，每个多边形都在页面边界内。错误码为 `invalid_input`、`encrypted_pdf`、`resource_limit_exceeded`、`local_runtime_unavailable` 与 `local_runtime_failed`。输入类型从字节嗅探，从不取自声明的媒体类型。上限为 500 页、每页 25,000,000 像素、每任务 1 GiB 产物、输入 100 MiB；产物上限在写入每个文件时计入，因此目录持有量从不超过该上限。Modality 通过对 `result.json` 的一次流式解析构建 `data.pages`，从不解码文档的 `text` 成员，页文本合计至多 `MAX_DATA_TEXT_BYTES`（1 MiB）；文本会越过该预算的页面只保留编号而不带 `text`，`data.textTruncated: true` 告知客户端到 `text.txt` 读取全文。守护进程通过插件文件存储打开每个产物：其遍历从不跟随链接且只接受普通文件，因此产物名上的 FIFO 或链接会被拒绝而不会被读取；它在打开每个产物时计入其长度，并在复制会越过 1 GiB 上限的那个产物之前拒绝该任务、丢弃已发布的产物；每个任务至多同时打开一个产物，且每次读取都不超过打开时固定的文件长度。

#### A.2.1 OCR 目标

两个目标共享一个契约。`local/apple-vision` 是本构建自带的：它的描述给出产品自身的可执行文件与 `ocr-helper` 参数，因此可执行文件从不来自请求数据。`local/pp-ocr` 由插件提供：插件的进程行提供进程级服务 `ocrHelper`（无 key），Modality 每次调用时读取（§9.1），不声明依赖。服务缺席时——插件未安装，或它的行关闭、Pending、Failed、正在重载——该目标不被列出，Modality 的其余部分不变；已开始的任务保留启动时读到的描述。该描述所指名的目录由 PluginManager 保留在磁盘上直到进程退出，因此更新、重新获取或移除只影响之后的调用（[PluginManager §7](PluginManager.md#7-安全)）。若副本在 helper 启动时不可读——例如用户手工删除了它——spawn 会拒绝该已消失的路径，任务结算为 `executor_error`，其工作目录被删除。

| 方法 | 类型 | 请求 | 回复 |
| --- | --- | --- | --- |
| `describe` | 异步 | `{}` | `{ contract: 1, target: {providerId: "local", modelId}, executable, args, read }` 或 `null` |

`describe` 返回描述或 null。它是 `async`，以 future 应答，因此发起调用从不阻塞调用线程。调用前，Modality 读取服务声明的方法类型：只调用声明为 `async` 的 `describe`；声明为其他类型的服务从不被调用，并读作需要更新，因为该包没有实现契约中的 `async` 方法；不声明 `describe`、或不声明任何方法的服务按缺席读取。Modality 至多等待 500 ms——该值行本就持有——超过上界的回复、失败的调用，或随调用方一起被取消的调用都按缺席读取：目标不被列出，显式提交以 `unavailable` 失败并带唯一的 `runtime` 原因“The PP-OCR plugin is not running”。放弃等待会取消该调用，迟到的回复被丢弃，因此停滞的行不留下任何东西。Modality 只在 OCR 目标相关的路径上读取它：构建快照或 `configure` 回复时（两者都包含所有分类，OCR 在内）、提交解析为宿主 OCR 操作时，以及 OCR 任务开始时。其他分类的请求、realtime 会话和非 OCR 提交从不调用它。它从不在调用间缓存描述，也从不把它存入任务记录。`contract` 是插件实现的 helper 契约版本：仅当它为 `1`（Modality 自己的版本）时 Modality 才提供该目标，否则把目标标记为不可用并带 `runtime` 原因“the PP-OCR plugin needs an update”。`target` 给出服务提供的模型 id（`pp-ocr`），因此目标是 `local/pp-ocr`；`executable` 是绝对路径；`args` 是位于 `--input` 之前的参数，每项一个参数；`read` 列出 helper 必须可读的绝对路径——经真实路径解析的 Node 安装根目录与插件目录——Modality 把任务输入加入其中。

由插件提供目标的任务以 `executable args… --input <path> --artifacts <dir> --output-mode <text|layout>` 启动，经 `HostPlatform::spawn_confined`，`Confinement { read: 描述的 read 路径加上输入, write: [任务的工作目录], timeout: 30 分钟, stdout_limit: 64 KiB, stderr_limit: 64 KiB, services: SystemServices::None }`。helper 在产物目录内写临时文件，因为工作目录之外的任何位置都不可写。其产物、JSON 行、错误码与上限同下文；不可信输入只在该 helper 中解析，从不在 Modality 或 daemon 中解析，Modality 也从不点名引擎——它读取描述并发布 helper 写出的内容。

各平台的目标：

| 平台 | `local/apple-vision` | `local/pp-ocr` |
| --- | --- | --- |
| macOS arm64 12+ | 是 | 是 |
| macOS x64（Intel） | 缺席，`platform` | 是 |
| Linux x64/arm64（glibc） | 缺席，`platform` | 是 |
| Linux x64/arm64（musl） | 缺席，`platform` | 是 |
| Windows x64/arm64 | 缺席，`platform` | 是 |

`local/pp-ocr` 在插件的引擎发布了平台包且 Node 可用的平台上提供；插件未安装或其行未在服务的平台上只列出 `local/apple-vision`。`local/apple-vision` 仍只在 Apple Silicon 上提供，因为其识别路径需要 Apple Silicon 的 I/O 客户端，其他平台如今天一样以 `platform` 原因缺席。Modality 只读取 `ocrHelper` 服务，因此无法也不去区分“插件未安装”与“它的行未在服务”：当目标未提供时，已持久化的 `local/pp-ocr` 默认值仍留在快照的选项中并标记为不可用，只带一个 `runtime` 原因“the PP-OCR plugin is not running”。`configure` 接受快照当前提供的目标，从不回答 `modality_unavailable`；既非这两个宿主目标之一的显式模型以 `model_unavailable` 失败。

文本模式在两个目标间不同：`local/apple-vision` 经 PDFKit 优先使用 PDF 内嵌文本层，只识别必须识别的页面；`local/pp-ocr` 没有原生文本路径，会栅格化每一页，因此同一 PDF 可能得到不同的文本。`text` 以换行连接各页文本；`local/apple-vision` 以空行连接。两者遵守相同上限并产出相同形状的 `result.json`。

### A.3 方法

命名空间 `modality`，注册到进程的 `managementMethods`（声明与 `call` 遵循[方法](../contracts/session-boundary.md)契约），每个方法都是管理方法。`modalityTasks`（进程，无 key）是数据面：`submit`、`status`、`list`、`wait`、`cancel`、`export` 与 `result` 沿用下方 `modality.task.*` 方法的请求与回复，`capabilities` 在使用时回答 `modality.capabilities` 的同一快照（A.3.2）。任务方法取调用行的上下文：Session 调用方只看到自己提交的任务，进程调用方看到全部任务（A.3.2）。经路由的 `wait` 不带进度接收器；管理方法每次调用的接收器仍归它自己。实时使用绑定连接的通知（[方法](../contracts/session-boundary.md)）。

#### A.3.1 Session 侧

Session 部分注册一个工具 `modality`，使用 `toolRegistry`，`source: extension`，`risk: network`。它的声明列出五个动作，`params` 是开放对象；声明中从不列类别、适配器 schema 或候选模型，因为可用性由 owner 在调用时回答（`capabilities`）。它每次调用都重新解析 `modalityTasks`，因此进程 owner 重载后由活的一代服务，owner 缺席时回答 `service_reloading`；进程 owner 是可选的，启动时没有它的 Session 不声明该工具。

调用以所属 Session 的身份生效。`submit` 把该 Session 记入任务（A.4）；`status`、`wait`、`cancel` 与 `export` 对别的 Session 提交的任务回答 `not_found`，除非本 Session 对任务目录持有文件授权：read 授权放行 `status` 与 `wait`，write 授权还放行 `cancel`（附录 D）。进程调用方——管理方法与 Web 入口——看到全部任务。

`submit` 把每个本地路径按 Session 工作目录解析，并询问 Session 的 `fileAccessFacts` 读边界，因此工作区、系统根、Session 自有文件与授权之外的路径会被拒绝，什么也不发出。随后它从根开始逐级打开已授权的文件（每一级都不跟随链接），把打开句柄的身份与询问边界时的文件身份比较，再把该句柄交给 owner：读边界与打开之间被替换的文件会被拒绝，owner 导入的正是被授权的字节，而不再按路径重开。进程 `node_path` 通道导入的本地输入从其父目录起做同样的不跟随链接打开；作为文件本身给出的符号链接会被拒绝。在 Windows 上，由于无法把打开句柄的身份与读取边界受理的文件比较，Session 文件输入在边界答复之后、任何打开或发送之前以 `invalid_input` 拒绝；`dimcode` CLI 经 `node_path` 提交同样的文件。

回复是文本：任务 id、状态、操作、执行器、`remote_handle`、`remote_cancel`、`export` 给出的每个结果文件真实路径，以及转写或 OCR 文本（超出部分以文件路径指明）；`structuredContent` 携带同一身份与文件名。Session 收不到图像内容块，也不发生文件复制。非 `full-access` 下读取结果路径属于工作区外读取，需要审批，因此无 shell 客户端经 Web 入口按任务 id 与文件名取回结果（附录 D）；配对的远端客户端没有结果下载路由。

分支部分向 `permission` 注册一个 `AdviseTool`。只有当调用是 `modality`、风险为 `network` 且 Permission 自己已经要询问时，它才以计费与视频不可取消的理由回答 `Ask`；其他档位不变，因此 `full-access` 直接放行、`read-only` 拒绝，`allowedTools: ["modality"]` 则放行。

#### A.3.2 `modalityTasks` 方法

数据面以 `capabilities(cancelled)`（无请求）以及 `submit`、`status`、`list`、`wait`、`cancel`、`export` 与 `result` 提供下方 `modality.task.*` 行的请求与回复；`export` 取 `{ task_id, name }`，回答结果文件的真实路径而不复制。`list` 可省略请求，即列出默认的一页。`capabilities`、`submit`、`wait`、`cancel` 与 `result` 把调用方的取消函数作为最后一个参数（声明要求它），`status`、`list` 与 `export` 没有。取消后的 `capabilities`、`wait`，以及尚未写出记录的 `submit`，以 `operation_interrupted` 结束；被取消的 `wait` 只释放等待、不改记录，owner 已受理的提交继续存在。被取消的 `result` 停止分页读取；每次读取都是一次 `pluginFiles.read` 请求，不持有打开的读取。`cancel` 不同：owner 受理请求后，即使调用方不再等待，任务也会落定，因为终态写入不依赖回复送达调用方，调用方可能收不到回复。任务方法取调用行的上下文并应用上面的访问规则：Session 只看到自己提交的任务，进程调用方看到全部任务，未获授权的任务一律 `not_found`；正在卸载的一代收到调用时回答 `service_reloading`，不读写旧槽位。错误是内部标记的 `ModalityTasksError`，其变体名就是 owner 的码；数据面方法回答它们能产生的子集，类型本身列出 owner 产生的全部码（`invalid_input`、`invalid_params`、`not_found`、`unavailable`、`modality_unavailable`、`modality_unknown_operation`、`modality_invalid_selection`、`modality_conflict`、`model_unavailable`、`default_unavailable`、`no_default_model`、`provider_error`、`realtime_limit`、`storage_error`、`operation_interrupted`、`service_reloading`、`modality_failed`），集合之外的码回退为 `modality_failed`；Rust 读取方与 wire 收到相同的码与消息。

`modalityTargets` 数据面（进程，无 key）提供一个异步方法
`resolve({ category, operation, model? })`。回复为
`{ status: "resolved", target: { providerId, modelId } }`，或
`{ status: "unavailable", reasons: [{ dimension, detail }] }`。它使用快照的选项和
有效目标：显式模型优先于持久化默认值，仅在没有默认值时自动选择。不可用的显式模型
或默认值返回它自己的原因；否则，不可用的操作返回快照的操作原因，即使它声明的模型
仍可配置。`image.understand` 不需要媒体适配器。
每次调用读取当前业务设置和 Provider 状态，不创建任务、不解析连接、不写 Timeline
事实，也不增加适配器门控或重载边。回复不含凭据。错误为 `{ code, message }`：
wire 参数形状错误为 `invalid_params`，未知类别或操作为 `modality_unknown_operation`，
所有者读取失败为 `modality_failed`，调用方取消为 `operation_interrupted`，所有者代际已结束为
`service_reloading`。丢弃调用只取消该次调用自己的待完成读取，不影响其他调用。

| 方法 | 参数 | 结果 |
| --- | --- | --- |
| `modality.capabilities` | `{}` | 下方默认快照；每个类别都出现 |
| `modality.configure` | `{ expectedRevision, category, operation?, model: {providerId, modelId} \| null }`（`model` 必填；`null` 表示清除） | 写入后的同一快照；失败时为 `modality_conflict`、`modality_invalid_selection`、`modality_unknown_operation` 或 `modality_failed` |
| `modality.task.submit` | `{ category, operation, params, files?: [{ name, media_type, data_base64 } \| { node_path }], model?, node?, client_task_id? }` | `{ task }`；已存在的 `client_task_id` 返回已有任务。`image.understand` 只做选择，没有任务；其使用方是 Session 图像理解路径（§9.4） |
| `modality.task.status` | `{ task_id }` | `{ task }` |
| `modality.task.list` | `{ state?, category?, limit? (≤100), after? }` | `{ tasks, next? }`，最新在前 |
| `modality.task.wait` | `{ task_id, timeout_ms? (≤600000, default 600000) }` | 终态时或超时时返回 `{ task }`（超时不是错误）；进度通过该调用的进度接收器 |
| `modality.task.cancel` | `{ task_id }` | `{ task }`；幂等 |
| `modality.task.result` | `{ task_id, name, offset, length (≤4 MiB) }` | `{ data_base64, eof }` |
| `modality.realtime.open` | `{ operation, model?, params }`；`params` 按适配器的 schema 校验，中继的 schema 不接受任何字段 | `{ connectionId, transport, connection? }`；仅 `direct` 带 `connection` |
| `modality.realtime.send` | `{ connectionId, frame: { kind: "text" \| "audio" \| "control", data } }` | `{}` |
| `modality.realtime.close` | `{ connectionId }` | `{}` |
| `modality.realtime.event` | 通知 `{ connectionId, event }` | 仅发往发起连接 |
| `modality.realtime.ended` | 通知 `{ connectionId, reason: "closed" \| "provider" \| "expired" \| "idle" \| "unloaded" \| "error" }` | 仅发往发起连接 |

`open` 像任务一样解析模型（显式 → `modality.realtime` 默认值 → 自动），要求有可用适配器为该模型服务该操作，计入进程的会话数，解析连接并拒绝没有 `realtime` 声明的模型，之后才调用适配器。会话属于发起它的连接：来自其他连接的 `send` 与 `close`，以及二者对未知 id 的调用，都以 `not_found` 答复。对已结束会话的 `close` 同样以 `not_found` 答复。每个 `realtime.*` 操作都不是任务：`modality.task.submit` 以 `modality_unknown_operation` 答复，因为会话没有可存储的记录。

默认快照是两个方法共同返回的唯一形态。模型引用是 `{providerId, modelId}`；原因是 `{dimension: "build" | "platform" | "runtime" | "adapter" | "configuration" | "provider", detail}`，`detail` 是所有者提供的英文展示文本，客户端从不解析、也不翻译。

```json
{
  "revision": "native:user/modality:7",
  "categories": [{
    "category": "image",
    "available": true,
    "reasons": [],
    "operations": [{
      "operation": "generate",
      "key": "modality.image.generate",
      "available": true,
      "reasons": [],
      "default": {"providerId": "p", "modelId": "m", "available": true},
      "effective": {"providerId": "p", "modelId": "m", "source": "default"},
      "options": [{"providerId": "p", "modelId": "m", "available": true}]
    }]
  }, {
    "category": "ocr",
    "available": true,
    "reasons": [],
    "operations": [{
      "operation": "recognize",
      "key": "modality.ocr",
      "available": true,
      "reasons": [],
      "default": null,
      "effective": {"providerId": "local", "modelId": "apple-vision", "source": "automatic"},
      "options": [{"providerId": "local", "modelId": "apple-vision", "available": true}]
    }]
  }]
}
```

- `revision` 是 `modality` 设置文档的 revision；一次 CAS 覆盖该文档中的全部操作 key，因此对某个操作的 `configure` 也会让持有其他操作草稿的客户端失效。只有 `configure` 使用它。
- `default` 是已持久化的选择或 `null`。默认值不可用时，`available` 为 `false`，`reason` 可以是模型不再可选时的 `provider`、已知模型不在操作选项中时的 `configuration`、为该模型服务此操作的适配器当前不可用时的 `runtime`、本构建没有该类别适配器时的 `build`，或没有适配器为该模型服务此操作时的 `adapter`。例如，按类别保存的默认模型只声明了 `video.generate` 时，`video.edit` 行会报告 `configuration`。
- `effective` 是任务或使用方现在会使用的模型：它只从可用的选项解析，因此没有选项能运行时为 `null`，客户端从不会拿到一个操作会拒绝的模型。默认值可用时就是默认值。`default` 为 `null` 时按 §3.4 自动解析。选中模型时，`source` 为 `"automatic"`。不可用的默认值给出 `effective: null`，从不替换成别的模型。
- `options` 列出服务该操作的模型。候选来自 Provider 的非会话读取（`selectableForModality`，§9.2），因此被执行拒绝的媒体模型——非 chat 模型，或未声明文本上限的模型——只要其目录条目声明了该操作就是候选。对其他操作，选项是其 Provider 目录条目声明了该 `<category>.<operation>` id 的模型，按 Provider 的顺序，没有任何声明的操作选项为空；只有可用适配器的 `operations` 为该操作服务它时才 `available`，否则列为 `available: false` 并带上没有适配器运行它的原因。对于适配器执行的任务，只要有一个选项可用，操作就可用。若所有选项均不可用且有声明的选项报告 `runtime`，操作也报告该原因。对 `image.understand`，改由可选的视觉模型服务，取自 Provider 的 `vision` 能力。对实时操作，选项是其条目声明了该 `<category>.<operation>` id 的模型，按 Provider 的顺序：会话适配器收到的正是条目声明的传输，而每个模型只有在其自己的绑定可用并服务该操作时才 `available`；声明了操作但没有传输的模型仍留在列表中，由 `open` 以 `unavailable` 拒绝。所有者从 Provider 的已声明能力计算候选，客户端不自行推导。当前默认值不再是选项时也会列出，并标注原因。所有者读取时从 Provider 的只读契约（§9.2）与可用适配器计算它们。选项只带 `{providerId, modelId, available, reason?}`：读取返回 id 与能力，不返回展示名，因此客户端按 `{providerId, modelId}` 从它已有的 Provider 列表或目录读取中并入名字，取不到名字时显示 id。
- `configure` 按操作提供的选项校验模型，校验以快照附加已持久化的默认值之前的选项为准。对按类别划分的 key，省略 `operation` 时可选该类别内任一操作提供的模型。Provider 已声明的选项暂不可用时仍可配置。`image.understand` 提供可选的视觉模型，`ocr.recognize` 要求宿主目标能在本机运行（A.2.1）。随后经 Settings 的所有者写入以 CAS 写入或清除该默认值。它接受任何有默认 key 的 A.1 操作，且从不答复 `modality_unavailable`：配置是设置写入，不是运行时断言。未知类别或操作答复 `modality_unknown_operation`；操作有自己的 key 时（image、speech、OCR）`operation` 必填，只有按类别划分 key 的类别可以省略。`model: null` 清除该 key（对 OCR 即 `modality.ocr`）；清除即恢复自动解析；缺少 `model` 为 `invalid_params`。写入在回复发出之前完成，因此成功即表示默认值已持久化，且该回复与紧随其后的 `modality.capabilities` 读到的一致（除非 Provider 在此期间变化）。
- 可配置性与可用性是两个不同的属性：前者属于设置，后者属于运行时。已持久化的默认值可以指向本构建不能运行的操作的模型；快照通过保持该操作的 `available: false` 及其 `build` 或 `adapter` 原因保持诚实。客户端从 `effective` 读取解析后的模型。

边界校验：每次提交的全部输入共用一个 100 MiB 原始字节预算（A5）。内联输入在解码前按其 base64 长度与剩余预算比较，解码后的字节流式写入 `modality/tasks/<task_id>/input/<name>`；`node_path` 是控制节点上已存在普通文件的绝对路径，最后一个组件不得是链接（更早的链接会被解析），读取前先将其长度与剩余预算比较，复制拒绝增长或截断；两者都在复制时计算 SHA-256。准入时无法打开、不是合法 base64，或复制期间长度变化的输入以 `invalid_input` 失败；复制途中源读取错误或存储写入失败以 `storage_error` 失败，并在写出任何记录之前删除任务目录。媒体类型遵循 A.1 的输入列：图像操作接受 `image/*`，视频操作接受 `image/*` 与 `video/*`，`speech.transcribe` 接受 `audio/*`，`asset` 接受 `image/*`；输入不指名文件的操作拒绝文件。每个文件名是单个组件、合法的 pluginFiles 名称，且在提交内互不相同。`node` 对提供方类别以 `invalid_input` 拒绝，对宿主类别则指明执行节点，即控制节点（A15）。参数在提交时按适配器的 `params_schema` 校验；非法参数以 `invalid_input` 失败且不写入任何内容。可用性检查先于模型解析：本构建无法运行的操作会带着 `modality.capabilities` 中该操作的原因失败，见附录 C，因此缺失适配器不会被报成缺失模型。模型选择：显式 `model`；否则操作默认值；否则自动解析；否则 `no_default_model`。不可选的显式模型以 `model_unavailable` 失败，不可用的默认值以 `default_unavailable` 失败，解析出的模型没有可用适配器服务时以 `unavailable` 失败；都不回退到其他模型。解析出的模型固定在记录中。`image.understand` 与每个 `realtime.*` 操作都不是任务：为它们提交会以 `modality_unknown_operation` 失败。`ocr.recognize` 是宿主任务（§3.2）：只接受一个输入文件，`image/*` 或 `application/pdf`，接受 `params.outputMode` `"text"`（默认）或 `"layout"`，不校验适配器 schema。其选项是本宿主提供的宿主目标（A.2.1），其默认值是 `modality.ocr`；既非 `local/apple-vision` 也非 `local/pp-ocr` 的显式模型以 `model_unavailable` 失败，本宿主无法运行的宿主目标使 `submit` 以 `unavailable` 失败并带该操作的 `platform` 或 `runtime` 原因。指明控制节点以外节点的任务以 `node_unavailable` 失败。每个类别至多 4 个运行中任务；其余按提交顺序保持 `queued`（A6）。

### A.4 任务记录（`pluginFiles`（扩展），格式版本 1 与 2）

| 字段 | 类型 |
| --- | --- |
| `version` | `1`，Session 提交为 `2` |
| `task_id` | `mt_<uuid>` |
| `client_task_id` | 字符串或 null |
| `session_id` | 提交的 Session（仅格式 2；格式 1 省略） |
| `revision` | 整数，每次写入递增 |
| `category`、`operation` | A.1 中的标识符 |
| `executor` | `{ kind: "provider", provider, adapter }`，其中 `provider` 为 `{providerId, modelId}`；或 `{ kind: "host", node, target, confined }`，其中 `node` 为请求的节点或 null，`target` 为 `{providerId, modelId}`，`confined` 是 HostPlatform 为 helper 这次运行报告的隔离结果，`true` 或 `false`（A14）；没有记录结果时为 null：helper 没有启动，或者它的运行没有产生结果就结束了，例如在超时时被终止 |
| `params` | 已校验的对象；输入文件替换为 `{ name, media_type, bytes, sha256 }`；每个被接受的输入（内联字节或 `node_path`）都存在 `input/` 下（旧记录可能仍保留原外部来源的 `node_path`） |
| `state` | `queued`、`running`、`succeeded`、`failed`、`cancelled`、`interrupted` |
| `remote_handle` | 字符串或 null；在报告 `running` 进度之前写入 |
| `progress` | `{ fraction?, message? }` 或 null；每秒至多写入一次（A10） |
| `result` | `{ files: [{ name, media_type, bytes, sha256 }], data? }` 或 null |
| `error` | `{ code, message }` 或 null |
| `remote_cancel` | `"cancelled"`、`"unsupported"`、`"already_finished"` 或 null |
| `created_at`、`updated_at`、`finished_at` | RFC 3339 |

提供方执行方的 `adapter` 标识服务该任务的副本：提供方专属副本记录其提供方 id，家族名副本记录 `modalityAdapter`。既有家族名记录保持原含义。等待和远端取消使用已固定的签发句柄的副本，而非新近优先的副本。重启恢复读取记录的副本；该副本不可用时任务变为 `interrupted`，不把句柄交给兜底副本。

记录与结果文件使用 `pluginFiles`（扩展）：每插件根目录、UTF-8 与二进制原子替换、锁、格式版本。保留：每次 `apply` 时以及每次终态写入之后，早于 30 天或超出最新 200 个的终态任务连同文件删除，最旧的先删（A2）；非终态任务从不删除。

记录是 `modality/tasks/<task_id>/task.json`，采用宿主的版本 1 文本信封。记录本身是格式 1 或 2：管理面提交写格式 1，与以前逐字节一致；Session 提交写格式 2，多出 `session_id` 指明提交的 Session。读取方同时接受两者；格式 1 带 `session_id`、格式 2 不带 `session_id` 都是无效记录。每次写入都持有该文件的锁并比较 `revision`：第一个终态写入获胜，较晚的终态结果连同它写出的结果文件一起丢弃。`params` 以 `files` 数组携带输入文件的元数据；每个被接受的输入（内联字节或 `node_path`）都存在 `input/` 下，并记录保存的字节数与 SHA-256。`files` 键是保留的：调用方的 `params.files` 以 `invalid_input` 拒绝；记录总是携带已校验的元数据，提交没有文件时为空数组。`wait` 把适配器返回的文件从任务的工作目录流式写入 `result/<name>`，同时计算 `bytes` 与 `sha256`，随后删除工作目录。

### A.5 CLI

| 命令 | 行为 |
| --- | --- |
| `dimcode modality [--json]` | 全部类别与操作的表格：可用性、以 `dimension: detail` 行给出的原因、默认模型与实际生效模型；`--json` 原样打印 `modality.capabilities` 的应答。未提供该方法的守护进程回答说它不提供 Modality |
| `dimcode modality set-default <category>[.<operation>] <provider>/<model>` / `--clear` | 以紧接读取的 revision 调用 `modality.configure`；遇到 `modality_conflict` 时重新读取并重试一次；打印该操作的行，`--json` 时打印应答 |
| `dimcode modality task list [--state S] [--category C] [--limit N] [--after ID]`、`task status ID`、`task wait ID [--out DIR]`、`task cancel ID` | 任务方法（A.3）。`list` 按 `ID STATE OPERATION MODEL CREATED` 打印一页，最新在前，还有下一页时在 stderr 打印 `More: --after <id>`；`status` 打印该行、进度、错误，以及每个结果文件一行；`wait` 与提交时同一套等待，只有 `--out` 给出目录时才写结果；`cancel` 报告所有者返回的状态，已是终态的任务据此说明未改变。`--json` 原样打印应答 |
| `dimcode image generate\|edit PROMPT [FILE...]`、`image edit --mask PATH`、`image enhance MODE [FILE...]`、`video generate\|edit\|enhance PROMPT [FILE...]`、`speech synthesize TEXT`、`speech transcribe FILE`、`music\|audio\|motion generate PROMPT`、`asset generate PROMPT [FILE...]` | 提交 `modality.task.submit`：`--model PROVIDER/MODEL` 指定模型，其余适配器参数一律用 `--param KEY=VALUE`（值能解析为 JSON 时按 JSON，否则按字符串，因此本会解析为 JSON 的字符串要写成带引号的形式）；输入（含 mask）一律以绝对 `node_path` 发送。默认等待并把结果文件写到 `--out`（目录，默认 `.`）；绝不覆盖已有文件：一个都不写，点名这些文件，并给出 `dimcode modality task wait <id> --out <dir>` 到别处取回。`--no-wait` 打印 id；`--json` 打印记录。退出码：0 成功，1 传输、RPC、不可用、被中断或目标已存在，2 任务失败，130 Ctrl+C 或任务被取消 |
| `dimcode ocr FILE [--output-mode text\|layout] [--out DIR]` | 提交 `ocr.recognize`。text 模式下，`text.txt` 不超过 64 KiB 且不超过 30,000 个 UTF-16 单元时打印，不写任何文件；打印的文本已去除终端控制符，写出的 `text.txt` 与 `--json` 记录保留原始字节。更长的文本会被写出（写到 `--out` 或当前目录），命令打印 2,000 字符的预览和 `Full text: <path>`。给出 `--out` 时在打印文本之外还写出结果集；`--output-mode layout` 写出页面图片并打印每个写出的路径。写入遵循上面的目标已存在规则。`--json` 打印记录，`--no-wait` 打印 id |
| `dimcode realtime [--operation <operation>] [--model <provider>/<model>]` | `realtime.open`，`params` 为 `{}`；将 stdin 行作为 text 帧转发，事件与 `ended` 打印为 JSON 行，EOF 或 Ctrl+C 时关闭；`direct` 回复打印其 connection 并保持（[CLI 命令](../cli-commands.md#realtime-会话)） |

视频提交的适配器参数随模型解析到的路由而定（#1927、#1928）：兼容族的像素分辨率（`--param resolution 1280x720`）在 seedance 与 MiniMax 路由上是校验拒绝，因为它们的分辨率是端点自身的档位枚举——bytedance 路由为 `480p`/`720p`/`1080p`，`MiniMax-H3` 为 `768P`/`2K`，其余三档为 `480P`/`768P`；`aspectRatio` 增加 `adaptive` 取值，是包读取的带帧比例。`durationSeconds` 按所选 Seedance 模型自身的文档范围校验——Seedance 1.0 pro 与 1.0 pro fast 为 2–12 秒，2.0 系列为 4–15 秒，2.5 系列为 4–30 秒；Dim 账号中转的别名（`seedance-2.0`、`seedance-2.0-fast`、`seedance-2.5`）各按其命名家族的范围，因为中转没有自己的时长契约；这些家族之外的 id 没有模型自身的时长上下限，只受适配器能够表示并送出的范围约束（1 至 4,294,967,295 秒，即包的 32 位无符号时长）；超出该范围的取值在提交时以 invalid_input 拒绝，不发送任何请求。`lastFrame` 指名双帧生成的末帧：一个输入文件名（`dimcode video generate PROMPT FIRST.png LAST.png --param lastFrame LAST.png`）或按原样透传的 `http(s)` URL、data URI。原生路由的视频在指名末帧之外至多接受一个未指名输入，再有一个则在任何计费之前拒绝。

图像提交的适配器参数同样随路由而定（#1927、#1928）：bytedance Seedream 路由每次只生成一张图，生成与参考图编辑都要求 prompt，接受 `size`、`seed` 与 provider options，不宣告 mask 与 aspectRatio，因为包拒绝 mask、对比例只警告；MiniMax H3 图像路由每次只生成一张图，prompt 至多 32,000 个字符，接受 `size`、`aspectRatio`（`X:Y`；`auto` 经 `providerOptions.minimax.aspectRatio`）与其自己的 provider options，不宣告 seed，因为包只警告并丢弃它。这些路由上的 `outputFormat` 不决定提供方的编码：它只在返回字节认不出图像格式时用于命名结果文件。中继的 OpenAI 图像 schema 与其他厂商的图像 schema 保持通用参数。

调用不可用的类别时打印与列表相同的原因。前台等待期间第一次 Ctrl+C 停止等待并打印任务 id；任务继续（A8）。结果传输期间的 Ctrl+C 停止传输：移除在写的临时文件，目标名一个都不写，打印 `Stopped; the task keeps its results. Fetch them with: dimcode modality task wait <id> --out <dir>`，并以 130 退出。

### A.6 任务机制

| 步骤 | 机制 |
| --- | --- |
| 提交 | 在边界校验；写入 `queued`（revision 1）与输入文件；返回。通过 `ctx.effect`（Cordis 的 effect 机制，[rutis 生命周期](../rutis-usage.md#4-rutis-提供的生命周期)）注册的调度器在有空闲槽位时启动它；调度器与每个运行中的任务都是 effect 工作，插件卸载时由它清理 |
| 启动 | 写入 `running` 及已解析的执行方；先在被调模型的提供方 key、再在家族名解析该操作的适配器（A.2）；调用 `submit`；一旦得知即写入 `remote_handle` |
| 终态 | 在每任务锁下一次写入并比较 `revision`；第一个终态写入胜出；之后的结果被丢弃，其文件被删除。保留在写入之后、状态对 `wait`/`status` 可见之前执行 |
| 保留 | 每次 `apply` 时以及每次终态写入之后：早于 30 天或超出最新 200 个的终态任务连同其文件删除，最旧的先删（A.4，A2） |
| 取消 | 标记已请求；取消本地令牌（中止 HTTP，或经 HostPlatform 杀死 OCR helper 的进程树）。取消后 drive 继续等待 `submit`，使执行方已接受的作业交出句柄；取消等待提交阶段结束（两者都以 3 秒为界，低于 rutis 的 10 秒卸载上限）。然后重读记录；有句柄时调用 `cancel_remote`（与调用令牌和本代 stop 竞速，挂起的提供方既拖不住客户端也拖不住卸载）；释放资源；写入 `cancelled`，带执行方的答复或 `null`。执行方回答 `unsupported` 时，提供方作业继续运行并计费；记录保留 `unsupported`，Modality 不再等待它 |
| 卸载（自身重载或 Provider 重载） | disposer 取消本地工作，经 HostPlatform 杀死 OCR helper 的进程树，关闭实时连接，为宿主任务和无句柄的提供方任务写入 `interrupted`；有句柄的任务保持 `running` |
| 启动（每次 `apply`） | `queued` → `interrupted`（之后从不启动，A11）；`running` 宿主任务 → `interrupted`；有句柄且其适配器可用的 `running` 提供方任务 → 继续 `wait`（仅观察，A12）；否则 `interrupted`“did not survive recovery” |
| 配置变更 | `modality` 设置变更（含默认值）：数据更新与通知，下次使用时读取；重新计算可用性；已有任务保留其已解析的执行方；不重载 |

## 附录 B. 完整冲突表

适配器那一行对每份适配器副本都成立；其余各行今天即成立。

| 场景 | 顺序 | 结果 | 负责方 |
| --- | --- | --- | --- |
| 任一 Session 中的轮次 `stop/interrupt` 或分支关闭 | — | 无影响；任务不是分支工作 | — |
| Session 卸载、恢复、关闭；压缩；子分支；Steer/Queue/Append；`input/withdraw`、`input/deleted` | — | 无影响；无模型可见输出 | — |
| 启动前取消 | `queued` < 取消 | `cancelled`，不联系执行方 | Modality |
| 取消与完成竞争 | 锁顺序 | 第一个终态写入胜出 | Modality（revision） |
| 对终态任务取消 | 终态 < 取消 | 返回未改变的记录 | Modality |
| 以相同 `client_task_id` 重复 `submit` | 第二次在第一次之后 | 返回已有任务 | Modality |
| 重复 `cancel` | — | 幂等 | Modality |
| Modality 重载期间的 `wait` | wait 挂起 | 按方法契约中断；客户端重连后再次调用 `wait` | Rpc、客户端 |
| 适配器插件重载或被移除 | Modality 从不随适配器重载 | 卸载中断的运行中调用使其任务 `interrupted`，从不重新提交；尚未开始的任务在适配器缺失时以 `unavailable` 失败。适配器在每次调用时先于被调模型的提供方 key、再于家族名解析，因此重载或移除只影响该适配器服务的操作 | Modality |
| 适配器在运行时报告不可用 | 标志为 false | 对它的新提交 `unavailable`；运行中任务继续 | Modality |
| 任务中途进程重启 | `running` 记录 | 启动规则；从不重新提交 | Modality |
| 保留策略删除了客户端仍在引用的任务 | — | 仅限终态任务；`result` 以 `not_found` 失败 | Modality |
| OCR 任务指明控制节点以外的节点 | — | 任务 `failed` `node_unavailable` | Modality |
| OCR helper 启动失败或不可用 | — | 任务 `failed`，代码为映射后的 `unavailable` 或 `executor_error`（附录 C） | Modality |
| 等待期间客户端脱离 | — | 任务继续；该客户端的实时连接关闭 | Modality |
| 任务中途 Provider 凭据被移除 | — | 适配器调用失败；`failed` `provider_error` | Modality |
| 提交后默认模型变更 | — | 任务保留其记录的模型 | Modality |
| 所属连接关闭后的实时 send | 关闭 < send | `not_found` | Modality |

## 附录 C. 错误与恢复

| 代码 | 含义 |
| --- | --- |
| `invalid_input` | 未知类别或操作、参数或文件违规 |
| `unavailable` | 类别或操作不可用；消息点名该操作，并逐行给出 `modality.capabilities` 中每个原因，形如 `dimension: detail`；客户端只显示、从不解析 |
| `no_default_model` | 无显式模型、无操作默认值，且自动解析没有找到可服务的模型 |
| `default_unavailable` | 已持久化的操作默认值不再可选；清除或替换它 |
| `model_unavailable` | 显式模型不可选 |
| `realtime_limit` | 每个进程至多四个实时会话；关闭一个后重试 |
| `modality_conflict` | 设置 revision 已过期；重新读取后重试 |
| `modality_invalid_selection` | 模型不在指定操作或类别提供的选项中，或 OCR 宿主目标无法在本机运行。回复带原因。 |
| `modality_unknown_operation` | 未知操作或默认值 key |
| `modality_unavailable` | 由 `modality.task.submit` 对已知但本构建未实现的类别或操作答复：其 `modality.capabilities` 原因中有一个是 `build` 维度，消息点名该操作并逐行给出每个原因，形如 `dimension: detail`（A.3） |
| `modality_failed` | 读写所有者配置时 Settings 或 Provider 的意外失败 |
| `node_unavailable` | 请求的节点不是控制节点，其 HostPlatform 是唯一可达的 |
| `provider_error` | 适配器或提供方失败；消息已去除秘密 |
| `executor_error` | OCR helper 失败或产生无效输出 |
| `not_found` | 未知或已删除的任务、结果文件或连接 |
| `storage_error` | 记录或文件写入失败，或复制输入期间源读取失败；尽可能将任务标为 `failed`，否则在下次启动时结算；记录写出前失败的导入会删除任务目录 |
| `unknown_method`、`service_reloading` | Modality 缺失或正在重载（[方法](../contracts/session-boundary.md)） |

已提交后又被中断的提供方作业的计费副作用不会撤销；记录注明 `interrupted`，以及已知的 `remote_handle`。

## 附录 D. 验收

通过 `modality.*` 方法进行流程测试，使用一个假适配器插件（可控的句柄、延迟、取消支持）和一个 fixture OCR helper：

1. `modality.capabilities` 列出全部九个类别，并按维度给出原因；每个图像操作都带其默认值、生效模型、选项与设置 revision；CLI 显示每个类别，不可用项附原因；没有 `--all`。
2. `configure` 经 Settings 所有者写入写入 `modality` 设置文档并返回新快照；不带 `model` 的提交使用该默认值；默认值变更后任务保留其模型；`model: null` 清除它，之后的任务使用自动解析。
3. 提交、状态、列表、等待（终态与超时，收到进度）、分块二进制结果且 `sha256` 匹配。
4. 并发上限使某类别的第五个任务排队。
5. 启动前、运行中（本地中止、远端取消、不支持）以及对终态任务的取消；取消与完成竞争只产生一个终态。
6. 重复 `client_task_id` 返回同一任务。
7. 重启：宿主任务 `interrupted`；有句柄的提供方任务恢复且不发生第二次 `submit`；无句柄的 `interrupted`；`queued` 的 `interrupted`。
8. 适配器重载与移除：Modality 从不随适配器重载。适配器在每次调用时先于被调模型的提供方 key、再于家族名解析，因此重载或移除适配器插件只影响该适配器服务的操作；卸载中断的运行中调用使其任务 `interrupted`。该模型已无任何适配器副本且已配置的默认值指向它时，`modality.capabilities` 报告“no adapter for the configured model”，其他操作保持可用。
9. 在控制节点上运行 OCR。`local/apple-vision` 在 Apple Silicon 上出现，其他平台以 `platform` 原因缺席，其提交以 `unavailable` 失败；任务经受限 spawn 运行 fixture Apple Vision helper 并发布其产物，取消会杀死它，指明其他节点的任务以 `node_unavailable` 失败。`local/pp-ocr` 用一个 fixture 插件演练，其进程行提供 `ocrHelper`，helper 是桩——从不加载引擎或任何下载文件：(a) 在场：目标与 `local/apple-vision` 并列列出，任务带着描述的 read 路径经受限 spawn 运行桩，其产物与 `data.pages` 被发布；(b) 缺席：fixture 插件未安装时目标不被列出，Apple Vision 仍可用，指名 `local/pp-ocr` 的提交以 `unavailable` 失败并带其 `runtime` 原因；(b2) 旧契约：`describe` 报告其他 `contract` 的 fixture 插件使目标不可用并带“the PP-OCR plugin needs an update”，提交以 `unavailable` 失败；(c) 提供方在任务读到描述之后、桩 helper 启动之前被移除：移除后取得的快照只列出 Apple Vision，下一次指名 `local/pp-ocr` 的提交失败，而已接纳的任务仍从旧副本成功完成；fixture 的描述指名一个位于插件目录之外的测试自带 gate 可执行文件，它向工作目录写入就绪标记并等待 go 标记，然后才从插件目录 exec 桩 helper，流程测试在就绪标记处移除 fixture 插件，之后再写 go 标记，因此移除正落在这个窗口内；第二个变体在就绪标记处更新 fixture 插件，任务仍用旧副本完成；gate 与桩都是 `crates/dim-modality/tests/` 下的测试代码，不新增生产钩子；桩在启动时读取其插件目录中的一个文件，因此在该窗口内被删除的副本会使任务失败；(d) helper 失败：类型化拒绝变成任务的错误码，意外退出变成任务的 `executor_error`，工作目录被删除；(e) 描述指名的目录在 spawn 之前被测试删除：spawn 拒绝该已消失的路径，任务结算为 `executor_error`，其工作目录被删除；(f) 停滞的行：fixture 的 `describe` 永不回答，图像提交完成且不读取它，而快照仍在上界内应答，不列出插件目标，`local/apple-vision` 保持原样；(g) 取消：在启动时 `describe` 仍挂起时被取消的 `local/pp-ocr` 任务结算为 `cancelled`，该读取被丢弃。
10. 实时：会话以 `{ connectionId, transport }` 打开，把文本、音频与控制帧转发给适配器，并且只向发起连接发送提供方事件；它在 `close`、发起连接结束、提供方结束、`direct` 连接的 `expires_at` 到期、空闲上限与卸载时结束，各有自己的 `ended` 原因；超过上限的帧以 `invalid_input` 拒绝且会话保持打开；第五个会话以 `realtime_limit` 失败；其他连接的 `send` 与 `close` 为 `not_found`；没有声明的模型在适配器被调用之前使 `open` 失败；每个 `realtime.*` 提交都是 `modality_unknown_operation`。
11. `modality` 工具的结果携带任务 id、状态、执行器、每个结果文件的名称、媒体类型、大小与真实路径，以及有上限的转写或 OCR 文本，`structuredContent` 为 `{ taskId, state, files: [{ name, mediaType, bytes }] }`；Session 收不到图像块，也不发生文件复制；未装载 `dim-modality` 的 Session 不声明该工具。
12. 修改 `modality` 设置文档（操作默认值、上限）在下次使用时生效，无需重载 Modality。
13. 禁用或删除默认模型、其 Provider 或其适配器会使 `default.available` 为 false 并带原因；对任务操作，提交以 `default_unavailable` 失败；清除默认值恢复自动解析；没有其他操作被禁用。
14. 两次使用同一 revision 的 `configure`：第二次以 `modality_conflict` 失败且不写入；重新读取看到第一个写入者的值。
15. 没有显式模型和已持久化的默认值时，按 §3.4 自动解析。选中可用选项后，`effective` 给出该模型，`source` 为 `"automatic"`。
16. Web 入口准入：经认证的 loopback Web 入口可调用 `modality.capabilities`、`modality.configure` 与 `modality.task.status/list/wait/cancel/result`；`modality.task.submit`、`modality.task.export` 与实时方法不作为 RPC 准入；裸与未认证的 WebSocket 都不能调用；声明与分发一致。经认证的客户端以 `{ task_id, name }` 经 `POST /api/sessions/{id}/modality-results` 把结果导入 Session，并从 `GET /api/sessions/{id}/files/{attachmentId}` 读回同一批字节。
17. Web 渲染：宽与紧凑布局显示所有者选项、自动生效模型与不可用原因；理解行说明该设置用于 `image_understand`，而非对话模型。冲突保留已输入的草稿并提供重新加载；在 Web 会话中所做的 Provider 或模型变更会刷新页面；回复不带凭据。
18. `image.understand` 经 `modality.capabilities`/`modality.configure` 解析并显示默认值。fixture [图像理解流程](../../../design/plugins/ImageUnderstanding.md#9-acceptance)使用已配置的默认值，清除它即恢复自动解析，不可用的默认值从不回退。
19. 经 Session 工具的任务访问：两个 Session（含受限的一个）只读取、等待与取消自己提交的任务（否则 `not_found`，重连后也一样）；同一 Session 的子线共享其任务；管理方法与 Web 入口可访问全部任务；对 `modality/tasks/<task_id>` 的 `session.grants.add` read 授权放行 `status` 与 `wait`，write 授权还放行 `cancel`；按 `client_task_id` 的去重不跨 Session；Session 提交写记录格式 2 并带 `session_id`，管理面提交保持格式 1 且不含该键。
20. Session 工具跟随其 owner：`Modality` 重载后，开着的 Session 从活的一代读取已恢复的任务与每个已确认的提交；在读边界检查与打开之间被替换的输入文件会被拒绝，什么也不提交。随包分发的 Skill 批处理循环等待自己提交的 id 及其目标目录，而不是共享的排队列表。

## 附录 E. 假设

| # | 假设 | 依据 | 若被否决的影响 |
| --- | --- | --- | --- |
| A2 | 保留 30 天或 200 个终态任务 | 判断 | 磁盘占用不同 |
| A3 | 操作默认值：image 与 speech 使用按操作的 key，其他类别使用类别 key。本设计中图像不设类别回退 | Overview §4；判断 | 图像操作共用一个默认值，或回退掩盖被清除的操作 key |
| A4 | 操作参数由适配器声明，在提交时校验 | 判断 | 每个操作固定 schema |
| A5 | 每次提交的全部输入合计 100 MiB 原始字节；内联输入在解码前按长度准入并流式写入任务目录 | 判断 | 上限改变 |
| A6 | 每个类别至多 4 个运行中任务 | 判断 | 采用其他并发度 |
| A7 | CLI 以绝对 `node_path` 发送本地输入并写出输出；Modality 只写其存储根目录 | Overview §4；判断 | Modality 需要对调用方路径的写权限 |
| A8 | CLI 等待期间的 Ctrl+C 是脱离而非取消 | 判断 | Ctrl+C 会取消高成本任务 |
| A9 | 实时空闲超时 10 分钟 | 判断 | 连接比客户端存活更久 |
| A10 | 进度每秒至多写入一次 | 判断 | 存储写入更多 |
| A11 | `queued` 任务在重启或重载后不再启动 | Overview §6.2 约束 4，扩展 | 排队任务在重启后启动 |
| A12 | 存有句柄的运行中提供方任务通过轮询恢复（观察，而非重新执行） | 决策 E16 | 重启时所有运行中任务 `interrupted` |
| A13 | 主入口是 CLI 与 Skill；一个 `modality` 工具覆盖没有 shell 的 Session | 决策 E16，[#2242](https://github.com/arcships/dim/issues/2242) | 这类 Session 无法生成媒体 |
| A14 | OCR helper 受限运行：输入可读，产物与临时目录可写，无网络。在 HostPlatform 不提供任何隔离的平台上（Windows；没有 bubblewrap 的 Linux），helper 如那里的 agent 命令一样无隔离运行，任务记录 `confined: false`；其他平台记录 `true`。在 macOS arm64 与 CPU 提供方上已测量：读集合 {Node 安装根目录、插件目录、输入}、以任务工作目录为唯一可写路径、`SystemServices::None` 已足够；helper 不在工作目录之外写任何东西，也不创建 Core ML 缓存 | 判断；overview 隔离补充；HostPlatform 隔离表；已测量的受限运行 | 隔离更弱，且任务记录无法说明实际状态 |
| A15 | OCR 在控制节点上运行；指明其他节点的任务以 `node_unavailable` 失败 | 任务 owner 与其 HostPlatform 都是进程状态；没有别的节点的 HostPlatform 可达 | 远程节点需要导入的 HostPlatform，如 ExternalAgent 的桥接 |
| A16 | Modality 设置（操作默认值、并发与保留上限）是 Settings 业务来源 `modality` 中的业务配置 | ADR 002 D4；变更在下次使用时读取，不改变已装载的行 | 设置变更会作为结构性 loader 字段重载 Modality |

## 附录 G. Rust 绑定

A.2 中的方法名、请求与结果是规范性的；调用携带的 `connection` 是 Rust 的 `ModalityConnection`，因此在 Provider 暴露执行操作之前，本绑定是媒体适配器唯一可用的形态。以下类型位于 `dim-modality`；连接是 Provider 的非对话式解析每次调用返回的那个，传给适配器后不存储、不记录、不返回、不序列化。

```rust
/// In-process adapter binding: provider copies at their ids, built-in family fallback.
pub type AdapterFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, AdapterError>> + Send + 'a>>;
pub struct AdapterOperation { pub category: String, pub operation: String, pub params_schema: Value }
pub struct JobFile { pub name: String, pub media_type: String, pub path: PathBuf }
pub struct Job {
    pub task_id: String,
    pub category: String,
    pub operation: String,
    pub model: ModelId,
    pub params: Value,
    pub files: Vec<JobFile>,
    pub work_dir: PathBuf,
}
pub struct Submitted { pub remote_handle: Option<String> }
pub struct AdapterOutput { pub files: Vec<JobFile>, pub data: Option<Value> }
pub struct AdapterError { pub code: AdapterErrorCode, pub message: String }
pub enum AdapterErrorCode { InvalidInput, Unavailable, ProviderError }
pub enum RemoteCancel { Cancelled, Unsupported, AlreadyFinished }
pub struct AdapterProgress { pub fraction: Option<f64>, pub message: Option<String> }
pub struct ProgressSink(Arc<dyn Fn(AdapterProgress) + Send + Sync>);

pub struct RealtimeFrame { pub kind: RealtimeFrameKind, pub data: Value }
pub enum RealtimeFrameKind { Text, Audio, Control }
pub enum RealtimeTransport { Relay, Direct }
pub struct RealtimeConnection {
    pub kind: String,
    pub url: Option<String>,
    pub token: Option<String>,
    pub offer: Option<Value>,
    pub ice_servers: Option<Value>,
    pub expires_at: Option<String>,
}
pub struct RealtimeOpened {
    pub channel_id: String,
    pub transport: RealtimeTransport,
    pub connection: Option<RealtimeConnection>,
}
pub enum RealtimeEvent { Event(Value), Ended(RealtimeEnd) }
pub enum RealtimeEnd { Provider, Error(String) }

pub trait ModalityAdapter: Send + Sync + 'static {
    fn available(&self) -> bool;
    fn categories(&self) -> Vec<String>;
    fn operations(&self, model: &ModelId) -> Vec<AdapterOperation>;
    fn submit(&self, job: Job, connection: ModalityConnection, cancel: CancellationToken)
        -> AdapterFuture<'_, Submitted>;
    fn wait(&self, task_id: &str, handle: Option<&str>, connection: ModalityConnection,
        progress: ProgressSink, cancel: CancellationToken) -> AdapterFuture<'_, AdapterOutput>;
    fn cancel_remote(&self, handle: &str, connection: ModalityConnection)
        -> AdapterFuture<'_, RemoteCancel>;
    fn realtime_open(&self, connection: ModalityConnection, params: Value,
        events: mpsc::Sender<RealtimeEvent>, cancel: CancellationToken)
        -> AdapterFuture<'_, RealtimeOpened>;
    fn realtime_send(&self, channel_id: &str, frame: RealtimeFrame, cancel: CancellationToken)
        -> AdapterFuture<'_, ()>;
    fn realtime_close(&self, channel_id: &str) -> AdapterFuture<'_, ()>;
}
```

A.2 中的实时操作映射到实时方法，随它们一起绑定：适配器通过 `events` 上报事件，提供方关闭会话时上报 `Ended(Provider)`，协议失败时上报 `Ended(Error(message))`；该消息只记录日志，从不写入连接。对 Modality 结束的每个会话，Modality 都会调用 `realtime_close`，上限五秒；适配器无法完成时丢弃该会话。

内置适配器在 `Key::<ModalityAdapterService>::of()` 提供家族名副本。专用适配器在 `adapter_key(provider_id)` 提供提供方副本，即 `Key::<ModalityAdapterService>::dynamic(provider_id.to_owned())`。Rust 目录注册 `names::register::<ModalityAdapterService>` 推导出的名字是 `modalityAdapterService`；`modalityAdapter` 是契约及持久化的家族执行方名字，不是传给 `Key::named` 的字符串 key。这是进程内绑定，不是 wire face。副本如何选择由 A.2 定义。

Modality 自身的 `managementMethods` 使用[方法](../contracts/session-boundary.md)契约的绑定。`modalityTasks` 服务由同一实现以 `TypeKey::named("modalityTasks")` 提供，每个 `modality.task.*` 声明对应一个方法，请求与回复类型相同：

```rust
impl ModalityTasks {
    pub async fn submit(&self, params: TaskSubmit, cancel: &CancellationToken)
        -> Result<TaskReply, RpcError>;
    pub async fn status(&self, params: TaskStatus) -> Result<TaskReply, RpcError>;
    pub async fn list(&self, params: TaskList) -> Result<TaskListReply, RpcError>;
    pub async fn wait(&self, params: TaskWait, cancel: &CancellationToken,
        progress: Option<&Progress>) -> Result<TaskReply, RpcError>;
    pub async fn cancel(&self, params: TaskCancel, cancel: &CancellationToken)
        -> Result<TaskReply, RpcError>;
    pub async fn result(&self, params: TaskResultQuery, cancel: &CancellationToken)
        -> Result<TaskResultReply, RpcError>;
}
```

这些类型就是各方法使用的 serde 类型。该绑定仅限 Rust：没有外部形式，因为非 Rust 使用方只能经按名暴露运行时服务的要求（[#4](https://github.com/arcships/dim/issues/4)，§9）访问命名服务。
