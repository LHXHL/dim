# ExternalAgent

作用域为 App Server 的可选进程插件。本文为 [#1898](https://github.com/arcships/dim/issues/1898) 的设计提案。[English](../../../design/plugins/ExternalAgent.md)

## 1. 用途和边界

Dim 主会话把编码任务委派给当前工作区上一款已启用的本机 agent。例如，主会话让 Codex 修复一个失败的测试，自己继续处理其他工作。Codex 完成后，主会话收到报告，还可以找同一场 Codex 对话追问。外部 agent 自己管理账号、模型、工具和对话历史。主会话切换模型不影响它。

插件向 [Collaboration](Collaboration.md) 贡献一种成员类型 `external-agent`。桌面产品可以提供安装和设置入口，基础 CLI 无需捆绑插件或增加命令。客户端共用 daemon 时，成员是否可见取决于服务端配置以及该 Session 对现有 `agent` 工具的准入。窗口断开不结束已委派的工作。

```text
leader branch -> agent request -> Collaboration -> ExternalAgent -> hostPlatform -> agent CLI
                                    |                  ^                            |
                                    |                  +---- native protocol -------+
                                    +---- delivery, approval, result -> leader branch
```

| 所有者 | 职责 |
| --- | --- |
| Collaboration | 拥有委派请求、团队寻址、主会话保活、投递、审批决定和取消意图。每个已投递请求只结算一次，通过已有报告唤醒发起分支。 |
| ExternalAgent | 拥有启用目录、主会话与外部对话的绑定、进行中的协议交互及其清理。厂商差异留在包内的协议适配器。 |
| 执行宿主 | 拥有进程任务、标准流、工作区隔离及进程树终止。插件保留操作自己启动的进程所需的宿主任务 ID。 |
| 外部 agent | 拥有原生对话，在指定 cwd 执行自己的操作。Dim 只按原样保存其对话 ID。 |
| 客户端 | 读取可用性、委派事实和可用的进度视图，经受保护的管理接口修改设置。 |

## 2. 注册、身份和存储

本机工作区只需一行进程插件。在 apply 阶段注册清理、Settings 来源、管理方法以及提交给 Collaboration 的成员处理函数。登记随调用方所在的行撤销，重复成员类型登记失败。Collaboration 可以单独工作。撤销时停止接收新调用，退出的那一代负责结算或释放自己受理的工作。无须增加 Session/分支部件、模型工具、模型 Provider、调度器或驱动加载器。可选 TypeScript 包可以独立分发，使用与原生实现相同的数据面。

| 使用的进程服务 | 对所有者的操作 |
| --- | --- |
| `collaborationMembers.register(kind, dispatch)`（提案） | Collaboration 提供注册操作。插件登记一个受行生命周期约束的处理函数，按 §6 的数据协议受理调用。成员类型仅用于路由。[rutis 贡献注册](../rutis-usage.md#r6-贡献向所有者登记) |
| `hostPlatform` | 使用工作区所在执行宿主提供的程序名与 argv、宿主隔离、标准输入输出管道和独立的有界 stderr。复用 write、readOutput、wait、kill、settle。[进程任务服务](../../../design/resource-faces.md#3-process-and-task-services) |
| `settings`、`managementMethods` | 登记用户作用域的配置源和附录 A.1 的本机管理方法。revision 检查归 Settings。[Settings](../appserver/settings-service.md) · [管理方法](../../../typescript-plugin-authoring.md#process-owners-and-management-methods) |
| `pluginFiles` | 使用当前行的文件租约，原子读改写成员绑定。[进程插件存储](../../../typescript-plugin-authoring.md#process-storage) |

插件通过上述所有者的登记提供能力。唯一提议新增的具名服务是 Collaboration 的成员注册面。Rust 和包插件按[服务数据面契约](../../../design/service-faces.md)使用同名、同操作的服务。成员协议只在登记处理函数和单次 run 的事件接收器处使用可调用引用。其余参数、结果、错误均为数据。持有文件租约或 Timeline 提交锁时不得发起回调。

外部 agent 地址为 `external-agent:<node>:<agent>`，与厂商原生 `extSessionId` 一起标识成员。每次成员操作都按发起的 leader 校验这对地址。其他 leader，包括原 leader 的 fork，只能得到成员不存在。不同 leader 即使遇到相同原生 ID 也不能接管绑定。请求关联原 leader Session 和发起分支。续聊只能回到记录里的节点和 cwd，换工作区或节点应在启动前拒绝。不能用外部 ID 调 Dim Session 的 attach、stop 或 history。

`external-agent/members.json` 的格式为 `{format: 1, members: [{leaderSessionId, agentId, extSessionId, cwd}]}`。通过存储所有者准备目录。在租约内，文件缺失表示没有成员。文件损坏、版本未知或读取失败须保留原字节并拒绝新任务。并发增删成员时原子更新。PID、宿主任务 ID、在途请求、待审批项、厂商对话全文和凭据都不写入此文件。委派结果在 Collaboration 的 Timeline，原生对话由厂商保存。

## 3. 生命周期

### 3.1 委派

1. Collaboration 准入现有 `agent` 工具调用、记录请求，在自己的任务中调 `run`。ExternalAgent 在异步 I/O 前登记在途请求并占用成员。向忙碌成员再派任务时，在发送第二份 prompt 前返回 `busy`。不同成员可能修改同一工作区；需要分配独立 worktree 时由调用方决定。
2. 检查启用状态、节点、cwd 和存储，创建或恢复原生对话，持久化绑定并投递 prompt。Codex 以返回已受理的 turn ID 为交接点。ACP 没有提前确认 prompt 的回复，以完整请求帧写入已初始化的会话为交接点，此处只确认本地已投递。若只能在提交时取得原生 ID，先暂存首批事件，等绑定落盘。到交接点后插件发出 `started`，Collaboration 提交投递事实、应答回调，在工具结果正文返回成员地址。首次审批询问和终态都排在交接之后，即使程序刚启动就询问或完成。若协议在建立这样的交接点前就必须批准动作，驱动应拒绝此次启动。
3. 任务投递后，leader 当前回合可以结束。进度仅保留该请求的有界内存视图。结果取最后一轮的最终助手答复，优先读协议的最终答案字段。增量和完整消息同时出现时，同一段只组装一次。工具输出、stderr、思考内容、历史回放不拼入最终答案。空答复保留为空。
4. `started` 前的拒绝是投递错误，投递后的异常是失败报告。Collaboration 写入结果并发送已有报告输入。若 prompt 可能已经送达却丢失了连接、处理函数或回执，结果须说明副作用未知，不自动重发。能联系到的进程须清理，已建立的绑定保留，后续显式请求可以续聊。

### 3.2 权限询问

把每个原生询问的动作及可供审查的参数，经[成员审批通道](../../../design/subagent-tool-approval.md)送到**发起委派的分支**。leader 的决定工具遵守该分支自己的 Permission 和 Approval。ExternalAgent 按 leader、请求和原生询问 ID，将决定送回仍在等待的那一次询问。只映射单次允许或拒绝。协议无法表达该决定时拒绝或取消，过期和重复回答返回 `not_pending`。任务取消、结束或断连时撤销未答询问。厂商的自由输入问题有独立语义，不能当作权限询问代答。

启用只使该集成可供委派。驱动使用可询问模式，或者使用在无法询问时会拒绝相应动作的非交互模式。不得自动同意、记住授权、关闭隔离或让自定义参数及环境覆盖这些选项。对于外部 agent 不发询问便执行的动作，实际限制来自执行宿主的隔离。Dim 的审批界面只能决定外部协议真正提交的询问。[批准范围](../../adr/003-approval-scope.md)

### 3.3 取消与关闭

| 操作或竞争 | 可观察结果 |
| --- | --- |
| 投递前打断 leader 回合 | Collaboration 抑制尚未完成的投递。如果 prompt 尚未发送，就不再发。与取消竞争的原生受理需清理，不重发任务。 |
| 已投递后打断回合、桌面断开 | 任务继续。停止分支、显式取消成员请求或关闭 leader，走 Collaboration 对已委派工作的规则。 |
| 取消在途请求 | 即使还没有外部 ID，也能按该请求精确取消。发送原生 interrupt，结束询问，并等待原生终态。仅收到取消命令的 ACK 不算终态。已先完成的结果保留。对忽略取消的进程，可显式 close 强制结束。 |
| 关闭成员 | 停止工作，回收并结算其独占进程资源，再原子移除绑定。记录移除后，重复关闭返回成员不存在，不产生第二次副作用。复用厂商进程时只释放该成员，最后一个使用者退出才回收共享进程。厂商自身可能继续保留对话历史。 |
| 插件卸载、协议断开、进程退出 | 停止接收新调用和询问，结束退出代拥有的子进程并结算。在 Collaboration 已提交的投递和终态事实下收尾，迟到回复不能生成第二份报告或覆盖新请求。 |
| leader 关闭、空闲卸载、删除、服务重启 | Collaboration 结算自己的委派。已建立的外部对话绑定保留到显式 close。leader 删除后，其他 leader 仍不能访问它的记录。 |

### 3.4 执行位置

本机插件使用工作区所在执行端的 `hostPlatform`，cwd、workspace 和可访问根由宿主传入。驱动解释厂商协议，无权换主机、扩大根范围或把模型文字作为 shell 命令。客户端断开后，执行宿主仍可工作；真正的执行端断开时，只有该端的请求失败。即使插件运行时退出而宿主仍在，已启动进程树也要有宿主侧回收路径（§9）。

独立部署的执行端由[执行端契约](../../../design/execution-environments.md)决定放置和生命周期。未来若确需远端 bridge，由 PluginManager 管理其结构行。本机进程无需经过回环 bridge，也无需节点注册表。委派给另一台 Dim App Server 是[另一种成员](https://github.com/arcships/dim/issues/2382)。

### 3.5 重载或重启后的恢复

加载成员记录时不启动进程。下一次显式委派在原 cwd 按精确的原生 ID 执行 ACP `session/load` 或厂商的 resume。抑制恢复期间回放的旧输出和旧询问，成功后才投递新 prompt。会话缺失、账号变更或可执行文件不兼容导致恢复失败时，返回带简短原因的 `restore_failed` 并保留记录，不能改开新对话。重启不重放在途任务。如果第一次投递的回执丢失，可能留下一条空闲绑定。原 leader 可列出、显式再用或关闭它。

## 4. 协议适配

每种线协议在包内保留一个适配器。它负责创建或恢复原生对话、投递任务、识别最终答复、结束对应的回合。协议帧、启动参数和厂商认证细节留在适配器内部。如果两个程序只有可执行文件和 argv 不同，就共用同一个适配器。

| 候选集成 | 公开调用方式 | 适配器必须验证的行为 |
| --- | --- | --- |
| Codex | 启动 `codex app-server --listen stdio://` 并初始化 JSON-RPC 连接。thread 标识对话，turn 标识一次执行。[Codex App Server](https://developers.openai.com/codex/app-server) | 用 `thread/start` 新建或 `thread/resume` 恢复，再调 `turn/start`。收集最终助手消息，在对应的 `turn/completed` 结算。发出 `turn/interrupt` 后仍须等待真实终态。命令和文件改动的审批回到发起分支。 |
| OpenCode、Kimi Code（ACP） | 分别通过 `opencode acp` 和 `kimi acp` 在标准输入输出上提供 JSON-RPC。[OpenCode ACP](https://opencode.ai/docs/cli/acp/) · [Kimi Code ACP](https://moonshotai.github.io/kimi-code/en/reference/kimi-acp.html) | 共用初始化、创建及恢复会话、prompt、update 与权限询问处理。只声明已实现的客户端能力。以 prompt 回复为回合终点，显式取消在途 prompt。请求之外的更新不能结算或唤醒另一项委派。每款程序分别验收原生恢复与权限行为。[ACP 会话建立](https://agentclientprotocol.com/protocol/session-setup) · [ACP 请求与取消](https://agentclientprotocol.com/protocol/prompt-turn) |
| Claude Code | 使用 print 模式，启用 stream-json 输入输出及 verbose 输出。继续会话时给 `--resume` 传精确的原生 ID。[Claude Code CLI](https://code.claude.com/docs/en/cli-reference) | 分开处理输入回执、文本增量和终态结果。验证能把审批回传，或在无法询问时拒绝相应操作；确认终态并回收进程。多个成员可以共用一个 cwd，不能按目录选择最近一次对话。 |

首个接入目标是 Codex，用它验证完整委派。确有第二种协议的接入需求时再增加适配器。公开命令只表明候选程序有入口。按 §7 验证特定版本、在工作区执行端探测到该程序、用户启用该集成后，它才进入模型的委派目录。

## 5. 模型能看到什么

例如，本机执行端命名为 `local`。首个任务受理后，`agent` 工具结果正文给出 `{"status":"running","agentId":"external-agent:local:codex","extSessionId":"<native-id>"}`。模型继续当前工作。Codex 完成时，Collaboration 的 `dim-agent-report` 送达原分支，模型可用已有 `result` 查看完整结果，或通过同一成员地址发送下一项任务。需要查看进度时才用 `read`。父对话不会收到厂商原始 stdout 或历史回放，外部 agent 只收到任务文本与显式团队消息。

## 6. 接口摘要

以下是需要 Collaboration 接纳的成员调用面。leader 身份与执行范围来自宿主，模型提供目标与任务或消息。寻址成员的操作均带 agent 地址和原生 ID。沿用投递事实已有字段，`agentId` 标识成员提供方，`sessionId` 承载外部原生 ID。

| 操作 | 必要输入 → 结果 |
| --- | --- |
| `catalog`、`members` | leader 与执行端 → 可派给的 agent，或该 leader 的成员地址与状态。运行中为 `running`，对话进程仍在但无任务为 `idle`，只有持久记录为 `not_running`。 |
| `run` | leader 分支、请求 ID、目标、可选原生 ID、可信执行范围、任务文本及异步事件接收器 → `{outcome, text, reason?}` 或有类型的投递错误。终态为 `completed`、`failed` 或 `cancelled`。每次请求按序交付 `started(extSessionId)`、`ask(askId, action)`、`askEnded(askId, outcome)`。 |
| `cancel`、`close` | leader 与请求 ID → 停止该请求。leader 与成员地址 → 关闭该绑定。停用驱动后仍可清理。 |
| `answer` | leader 分支、请求、成员、询问 ID 和已通过准入的单次决定 → 已送达或 `not_pending`。 |
| `message` | leader、成员、可信发送者、append/steer 文本 → 已纳入活动请求或 `member_not_running`。append 在当前 prompt 结束后发送；steer 先中断该 prompt，等其真正终止后，在同一原生对话发送后续消息。最后一个已排队的 prompt 结束后才释放成员；显式取消丢弃待发消息。 |
| `read` | leader、成员、请求游标与数量限制 → 有界活动页和下一游标。新请求重置当前视图。重载后应明确进度已不可用，最终文本可从 Collaboration 查询。 |

错误区分 `not_enabled`、`not_installed`、`wrong_node`、`node_unavailable`、`auth_required`、`storage_unavailable`、`launch_failed`、`not_in_team`、`busy`、`restore_failed`、`not_pending` 及协议错误。陌生成员和其他团队的成员对调用方返回同一种拒绝。诊断带 agent 和操作，省略凭据与原始对话。投递后的厂商拒绝或异常退出产生带原因的失败报告。

## 7. 验收

- 未安装插件时，原生 Dim 成员照常工作。安装只登记一个成员类型，启用合格驱动后才可由既有 `agent` 工具列出。停用、缺程序、节点不符或存储损坏时，不向厂商发送任务。
- 在一次性工作区让固定版本的外部 agent 实际修改一个文件，核对文件改动、运行地址与发起分支收到的唯一报告。任务期间关窗口，再连接后读到同一结果。其他 leader 和 fork 均不能读取、续聊、答复审批或关闭该成员。
- 覆盖单次准许、拒绝、取消后的迟到答复，以及协议只提供永久授权的情况。检查厂商只收到获准的决定，被拒的编辑没有发生。
- 覆盖受理前取消、取消与完成竞争、成员忙时再次委派、厂商已收到任务后插件失联。检查结果归属、无重复 prompt/报告以及进程树回收。再检查插件运行时被杀、App Server 仍存活的情形。
- 重启后，用只在首个任务中提供的事实追问并检查原生 ID 相同。让恢复失败、修复后再次续聊，失败时没有新建对话。显式 close 后绑定消失。
- 用录制帧覆盖拆包、粘包、增量与最终内容重复、无关 turn ID、有界 stderr 和提前 EOF。产出一份最终答复或明确的失败。共享厂商宿主时，取消 A 后 B 仍可继续。

## 8. Rule check

| 规则 | 对应设计 |
| --- | --- |
| 原则 §1、§7.2，ADR 002 D1/D2 | 进程插件拥有外部对话绑定、协议 I/O 和生命周期。它贡献成员实现，无 Timeline 订阅，不增加 Timeline Capability。分支行为归 Collaboration。适配器留在包内。 |
| §4 规则 1–3 | 通过 Collaboration 委派和结算，任务移交后只能请求取消。无 before 回调、持提交锁同步调用或直接写 leader 分支。 |
| §4 规则 4–7 | 核心机制无厂商语义。插件不读 Timeline 批次。模型上下文走已采纳输入和工具结果。跨所有者访问只用已声明的公开操作。 |
| §4 规则 8–9 | §9 列出机制所有者所需操作。进度与增量文本仅作临时观察，无新增 Timeline 事实或上下文通道。 |
| ADR 002 D3–D5 | 可选贡献方向稳定 owner 声明依赖，安装归 PluginManager，启用配置归 Settings，绑定归 pluginFiles。不同语言共享数据协议与生命周期受约束的回调。 |

## 9. 向机制所有者提出的需求

### 9.1 Session 通知的 TypeScript 绑定

可选通知 `externalAgent.activity` 携带 `{agentId, extSessionId, requestId, entry}`，通过 [Session 通知所有者](../appserver/session-notices.md) 到达已附着客户端。单条管理连接的回调不能向 leader 的订阅者广播。外来行须有受支持的发送接口后才能提供此视图。无需回放或增加 Timeline 事件。委派、审批、最终报告与按需读取进度可以独立交付。

### 9.2 Collaboration 成员提供方

[#1898](https://github.com/arcships/dim/issues/1898)，所有者 Collaboration。原生成员寻址 Dim Session，现有只读成员目录无法登记行为。需要 §2、§6 的 owner 注册与调用契约，按已有贡献的生命周期实现类型化绑定与线上调用等价。另建工具或扫描 loader 行会引入第二套准入与结算路径。保持现有 Timeline 批次，由同一个所有者处理 §3 的投递、取消及换代竞争。

### 9.3 成员审批通道接受提供方询问

[#1898](https://github.com/arcships/dim/issues/1898)，所有者 Collaboration。原生审批路径寻址成员 Session，所需补充是把已登记提供方的请求级询问、审查详情、决定和撤销接入同一通道。复用[成员审批](../../../design/subagent-tool-approval.md)和 leader 的 input/withdraw 语义。提供方丢失后询问失效，无须新决定工具或客户端二次弹窗。

### 执行宿主的清理边界

[#1898](https://github.com/arcships/dim/issues/1898)，ExternalAgent 与 HostPlatform 核对。argv 管道执行、显式 kill、wait、settle 已有公开面。取消 wait 只结束等待。需要证明外来运行时死亡时宿主仍能回收它启动的进程，包括启动回执丢失的情形。若不能由已有机制组合完成，须先向 HostPlatform 提出按调用行生命周期清理进程的确切需求，再开放这类绑定。连接断开不足以证明进程终止。这只影响资源回收，leader 事实的顺序沿用现有契约。

## 附录 A. 管理接口

### A.1 管理方法

通过 managementMethods 注册受保护的本机方法 `external_agents.list`（可请求刷新）、`external_agents.set_enabled`、`external_agents.configure`。list 返回用户配置 revision、可用状态、节点、探测到的 agent、协议、版本和启用状态。修改传节点、agent 及可选 `expectedRevision`，configure 接受可执行路径及驱动支持的选项。给定旧 revision 时明确报告冲突；省略时 owner 先读再 CAS。启用状态在下次准入生效，停用阻止新任务但保留绑定与清理操作。仅可信用户来源可配置程序。探测优先使用显式路径，否则查可信安装位置，不能从项目目录选择程序。机密配置遵守 [Settings 所有者契约](../appserver/settings-service.md#12-决定密钥归其所有者)，列表不返回值。客户端通过[公共契约](../clients.md)发现上述方法。
