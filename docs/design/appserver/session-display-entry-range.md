# Session 显示读取：按条目边界范围分页协议

Scope: App Server 连接显示读取与 CLI / Web / ACP 客户端消费（进程级读取路由与客户端窗口协议，不引入新插件或 Capability）。
Issue: [#2422](https://github.com/arcships/dim/issues/2422)（Part 1）。

相关既有合同（本设计复用其承诺，不修改其职责边界）：
- [Session 显示读取](session-display-read.md)（`session.history.display`、`tail`、`transcript`、`detail`、回复帧预算与压缩摘要）
- [Session 历史窗口](session-history-window.md)（`through`、`before` 游标与有界窗口）
- [客户端窗口](../clients.md#opening-a-conversation-with-a-bounded-window)（CLI / Web / ACP 客户端首开与加载更早约定）
- [Timeline 读取归属](../timeline-read-ownership.md) 与 [属性查询](../timeline-property-query.md)（通用位置/字段索引查询，不把 UI 逻辑塞入存储层）
- [服务面](../service-faces.md)（不改变现有服务面或新增跨语言方法）

---

## 1. Use and scope

### 1.1 背景与实际调用方

现有 `session.history.display.transcript`（见 [Session 显示读取](session-display-read.md#2-公开方法与类型)）按 26 类显示事件的逻辑事件数 `limit` 向后分页（CLI / Web 首开首批 32、续页 64，最多 4 页 224 事件；加载更早 256 事件）。

在工具密集或流式输出较长的会话中，单个用户可见条目（一次包含多段思考/正文/工具调用的回复，或连续多条非用户 `input/message` 及其 `input/applied`/`input/consumed`）会跨越数十个逻辑事件，导致：
1. 首开首批 `limit=32` 常常落入单个长回复或纯控制输入区间，无法产生完整首屏，迫使客户端串行发起 2–4 次 RPC；
2. 页面边界频繁落在回复或工具批次中间，需要额外一页才补齐同一条目的起点。

本设计面向以下调用方：
- **App Server 显示读取路径**（在既有 `session.history.display` RPC 上增加可选的按条目边界范围选窗模式）；
- **CLI（TUI 全屏/回滚、行模式、分支与成员视图）**、**Web**、**ACP** 的历史窗口加载器（首开与“加载更早”）。

### 1.2 职责边界与非目标

- **本设计拥有什么**：
  - `hello` 能力协商键 `session.history.display.entries` 与 `session.history.display` 请求扩展参数 `entries` 的语义、参数校验与错误契约；
  - 将既有 26 类显示事件划分为锚点/正文/输入状态三类，定义“向后定位有界序号区间 `[low, top]`”的确定性算法（覆盖未终结、中断、控制类与纯非用户事件场景）；
  - 在事件数硬上限 `limit` 与字节预算（`HISTORY_TURN_BYTES` / `REPLY_FRAME_BYTES`）触发截断时的 `nextBefore` / `done` 游标不变量；
  - 新旧客户端/服务端兼容回退矩阵，以及三端客户端投影对齐边界。
- **本设计不拥有什么（显式非目标）**：
  - **不做服务端 UI 投影**：服务端不拼装 `ViewRow` / `TimelineRow`、不执行标签扫描或思考摘录、不按正文内容（如 `data.user` 非空）筛选锚点；服务端仅负责确定有界序号区间并返回原有 `DisplayPage` 事件列表，投影完全留在各客户端。
  - **不改存储格式、索引或缓存**：不新增 SQLite / PostgreSQL 表、索引、服务端分页缓存或新 Timeline 事件；仅复用既有 `(branch_id, kind, sequence)` 索引查询与既有压缩摘要投影。
  - **不引入新 Capability**：不触及 `AgentLoop`、模型上下文投影、`session.history`（完整导出/旧协议）、`latestTurn`、`session.history.detail` 或 `owner inventories`。

---

## 2. Own contract and dependencies

### 2.1 能力协商与公开 RPC 契约

在既有协议 v3 的 `hello.features` 中新增可选能力标识：

- `session.history.display.entries`

服务端仅在已同时支持 `session.history.display`、`session.history.detail`、`session.history.display.tail` 与 `session.history.display.transcript` 时才公布 `session.history.display.entries`。

`session.history.display` 请求扩展：

| 字段 | 类型 | 约束与默认值 | 说明 |
| --- | --- | --- | --- |
| 原有字段 | 同 [Session 显示读取](session-display-read.md#2-公开方法与类型) | 不变 | `sessionId`、`branchId`、`before`、`after`、`through`、`limit`、`latestTurn`、`tail`、`transcript`。 |
| `entries` | 可选正整数（`u32`） | 省略时关闭；提供时须满足 `1 <= entries <= 64` | 目标回溯的条目边界锚点数。 |

参数组合校验（违反时返回标准 JSON-RPC `invalid_params` / `-32602`，不读取存储）：
1. 提供 `entries` 时必须同时满足 `tail == true` 且 `transcript == true`；
2. `entries` 与 `latestTurn == true`、`after` 互斥；
3. `entries == 0` 或 `entries > 64` 拒绝；
4. `limit` 在 `entries` 模式下作为**单次 RPC 逻辑事件硬上限**（`1 <= limit <= 256`；省略时默认 `256`；`0` 或 `> 256` 拒绝）。

回复体完全复用既有 `DisplayPage`（`items`、`through`、`nextBefore`、`nextAfter`、`done`、`turnStart: None`），不新增回复字段或新 RPC 方法。单条事件超过 `REPLY_FRAME_BYTES`（16 MiB - 64 KiB）沿用既有 `history_too_large`（`-32000`）错误码。

### 2.2 兼容与降级矩阵

| 客户端 | 服务端 | 实际行为 |
| --- | --- | --- |
| 新客户端（支持 `entries`） | 新服务端（公布 `entries`） | 传 `tail=true, transcript=true, entries=N, limit=M`；按本设计选窗，返回原有 `DisplayPage`。 |
| 新客户端 | 旧服务端（仅公布 `transcript`） | 省略 `entries`，回退到既有 `session.history.display.transcript`（`limit=32/64/256`）。 |
| 新客户端 | 更旧服务端（仅 `tail` 或无 `display`） | 沿用 [Session 显示读取](session-display-read.md#1-决定与兼容) 既有有界回退，不全量读取。 |
| 旧客户端 | 新服务端 | 不传 `entries`，服务端完全走原有 `display_transcript` / `tail` / `latestTurn` 路径。 |

### 2.3 26 类显示事件的边界分类（修复原 6 类终态事件缺口）

既有 `display_transcript` 共覆盖 26 类显示事件。仅按 6 类终态事件计数会漏算未终结/中断输出、进行中工具/后台执行、分支控制与撤回/删除事件。本设计将全部 26 类无遗漏划分为三类：

| 分类 | 包含事件（合计 26 类） | 在选窗中的角色 |
| --- | --- | --- |
| **A. 边界锚点（13 类）** | `input/message`、`input/withdraw`、`input/deleted`、`step/model-output-end`、`step/tool-result`、`turn/end`、`exec/ended`、`collaboration/result`、`branch/create`、`branch/create-failed`、`branch/end`、`branch/ended`、`context/compaction` | 向后扫描定位条目边界的计数对象；每出现 1 次计为 1 个锚点。其中 `turn/end` 兜底覆盖无 `step/model-output-end` 的中断/失败轮次；`branch/*` 与 `input/withdraw`、`input/deleted` 保证独立控制条目不被跳过。 |
| **B. 条目正文与未终结尾部（11 类）** | `step/text`、`step/thinking`、`step/tool-use-start`、`step/tool-use`、`step/tool-call`、`step/tool-start`、`step/tool-completed`、`exec/started`、`collaboration/request`、`collaboration/delivered`、`context/compaction-start` | 归属于其后锚点或窗口顶部的活跃尾部；不单独作为锚点计数，但落入 `[low, top]` 区间内时完整返回。 |
| **C. 输入状态标记（2 类）** | `input/applied`、`input/consumed` | 随所在区间 `[low, top]` 一并返回；若对应 `input/message` 落在更早页，继续由客户端既有 `input_continuations` 跨页衔接，服务端不额外前溯。 |

关键约束：
- **全部 13 类锚点均不是合并输出行**（合并输出仅含 `step/text` / `step/thinking`），因此锚点扫描可直接走 `(branch_id, kind, sequence)` 标量索引，**零正文 JSON 解析**。
- **`input/message` 整类作为锚点**，沿用 [Session 显示读取](session-display-read.md#2-公开方法与类型) 约定，不在服务端解析正文区分 `data.user` 与 Hook/系统 raw blocks；若区间全是非用户 `input/message`，客户端沿用现有有界首开循环（出现可展示条目即停，最多 4 页）避免空屏。

### 2.4 有界两阶段选窗与截断算法

设本次请求的已发布固定上界为 `through`，本页排他上界为 `before`（未提供时视为 `through + 1`），则本页闭区间顶界为 `top = min(before - 1, through)`。若 `top == 0`，直接返回空页且 `done = true, nextBefore = None`。

```text
Timeline (sequence ascending ->)
                                                                       top = min(before - 1, through)
... [anchor k+1]  body...  [anchor k]  ...  [anchor 1]  in-flight tail...  |
     seq = a      seq = a+1                              (B/C events)      |
                  |<============== Step 1 candidate [low, top] ==========>|
                  low = a + 1 (or 1 if <= entries anchors found)

Step 2 (within [low, top], descending):
  - Collect up to `limit` newest display positions across all 26 kinds
    (ordinary 25 kinds + context/compaction, index-only, no payload decode).
  - If > `limit` display events exist in [low, top]:
      keep newest `limit` positions [cut_seq..=top], set more = true.
  - Decode in batches of 8 (newest -> oldest), enforcing:
      * single item > REPLY_FRAME_BYTES (16 MiB - 64 KiB) -> error `history_too_large`
      * bytes > 0 && bytes + item.bytes > HISTORY_TURN_BYTES (4 MiB) -> stop, set more = true

Reply cursor:
  kept (sorted ascending) -> nextBefore = kept.first().sequence (oldest returned)
  done = !more            -> next page uses before = nextBefore (strictly < previous before)
```

#### Step 1：锚点定位（决定下界 `low`）

- 发起 1 次索引位置查询：`scope = Branch`，`through = top`，`include_publishing = false`，`filter = kind IN (13 类锚点)`，`select = ["position.sequence"]`，`order_by = position DESC`，`limit = entries + 1`。
- 为什么查 **`entries + 1`** 个锚点而不是 `entries` 个：
  - 若恰好查到 `entries + 1` 个锚点，记第 `entries + 1` 个（最旧）锚点序号为 `a`：
    - 令 `low = a + 1`，`anchor_more = true`。
    - 这样第 `entries` 个锚点之前紧邻的全部 B 类正文事件（落在 `(a, anchor_entries]` 之间）会与第 `entries` 个锚点一起完整包含在 `[low, top]` 内；而位于 `a` 的更早条目留给下一页（`before = a + 1`），边界整洁、无重复、不劈裂已完成回复。
  - 若查到 `<= entries` 个锚点（含 0 个锚点）：
    - 说明 `[1, top]` 内剩余锚点全部在预算内，令 `low = 1`，`anchor_more = false`。
- **未终结 / 流式 / 中断尾部处理**：
  - 窗口顶界始终固定为 `top` 而非 `anchor_1.sequence`。因此 `anchor_1` 之后所有仍在流式输出或未终结的 B 类事件（`step/text`、`step/thinking`、`step/tool-*`、`exec/started`、`collaboration/request`、`context/compaction-start`）自动包含在 `[low, top]` 中。
  - 即使分支尚无任何 A 类锚点（例如首轮流式进行中或全为 B 类事件），`low = 1`，仍按 Step 2 正常返回最新的有界事件窗口。

#### Step 2：区间内有界位置采集与正文解码

- 在 `[low, top]` 闭区间内，复用既有 `display_transcript` 的两路位置查询（25 类普通显示事件与 `context/compaction` 分开定位，各取最多 `limit` 条降序位置；不解析 `Row::Output` 或压缩正文），合并后取最新最多 `limit` 个位置：
  - 若两路查询任一存在 `next.is_some()` 或合并后总数 `> limit`，则令 `cap_more = true`，仅保留最新的 `limit` 个位置（从 `[low, top]` 顶部截断，保证永远不会为单个超长条目扫描或解码超过 `limit` 个事件）。
  - 否则 `cap_more = false`。
- 按每批最多 8 个位置从新到旧解码普通事件与完成压缩摘要（与既有 `display_transcript` 完全一致）：
  - 若单条编码后大小 `> REPLY_FRAME_BYTES`，返回 `history_too_large`；
  - 若 `bytes > 0 && bytes + item.bytes > HISTORY_TURN_BYTES`，停止解码更早批次，令 `byte_more = true`（`bytes > 0` 保证只要单条不超过 `REPLY_FRAME_BYTES`，每页至少返回 1 条事件，游标永不卡死）。
- 返回结果：
  - `kept` 按 `sequence` 升序排列后输出为 `items`；
  - `nextBefore = kept.first().map(|item| item.sequence)`；
  - `done = !(anchor_more || cap_more || byte_more)`。

#### 游标与完备性不变量

1. **严格单调前进**：当 `kept` 非空时，`1 <= nextBefore <= top < before`，后续 `before = nextBefore` 必然严格递减，不存在死循环。
2. **无遗漏、无重复**：
   - 当 `anchor_more == true` 时，`a = low - 1 >= 1` 处必然存在第 `entries + 1` 个锚点，且 `[low, top]` 至少包含前 `entries` 个锚点，故 `kept` 非空且 `nextBefore >= low`；下一页以 `before = nextBefore` 精确衔接 `[1, nextBefore - 1]`，涵盖可能被 `limit`/`HISTORY_TURN_BYTES` 截断的 `[low, nextBefore - 1]` 残余部分以及 `a` 及更早事件。
   - 当 `anchor_more == false` 时，`low = 1`；若 `cap_more == false && byte_more == false`，则 `[1, top]` 全部显示事件均已返回，`done = true` 精确成立；若发生截断，则 `done = false` 且下一页从 `nextBefore` 继续向 `1` 推进，直到全部无遗漏读完。
3. **固定 `through` 不漂移**：与既有窗口契约一致，续页始终沿用首页返回的 `through`，不被实时写入干扰。

### 2.5 客户端投影对齐（CLI / Web / ACP）

- **CLI（`dim-client` 窗口 + `dim-cli` 投影）**：
  - 仅在 `hello` 同时支持 `display`、`detail`、`tail`、`transcript`、`entries` 时传入 `entries`；
  - 推荐默认值：首开 `entries = 16, limit = 128`；加载更早 `entries = 32, limit = 256`（最终数值可在基准实测后调整）；
  - 保留客户端既有 `Window::push` / `Window::take_transcript`（`ThoughtBoundary`、`input_continuations`、单次最多 4 页 / 100 条目身份、保留上限 300 条目身份）与 `Projection` 的全部状态机：若本页因 `limit` 或 `HISTORY_TURN_BYTES` 发生条目内截断，客户端既有的跨页拼装与碎片标记（`candidates`/`fragments`）无缝接管。
- **Web（`HistoryWindow` + `Projection`）**：
  - 按同一协商条件发送 `entries` 与 `limit`；
  - 保留既有游标合法性校验（`nextBefore < before`、`event.sequence <= through`）与 `Projection` 行合并逻辑，不新增服务端专用行类型。
- **ACP**：
  - 因回复体与 `DisplayPage` 完全同构，ACP 的历史加载与单页扩展可按同样协商条件启用 `entries`，或继续使用 `transcript`，无 ACP 协议破坏。

### 2.6 所有者设计三问（[设计规则 §7.1](../../architecture/rust-agent/principles.md#71-设计三问)）

- **App Server（显示读取路由）**：
  - *资源*：单次 RPC 执行期间的临时位置集合与 8 条批解码缓冲，无跨请求持久状态或缓存。
  - *生命周期*：随单次 `session.history.display` 请求创建，回复或连接取消时立即释放。
  - *调用方操作*：`session.history.display`（附带可选 `entries`）与既有 `hello` 能力通告。
- **Store（SQLite / PostgreSQL `TimelineStore`）**：
  - *资源*：既有事件表与 `(branch_id, kind, sequence)` 索引，不新增表、列或索引。
  - *生命周期*：不变。
  - *调用方操作*：复用既有 `TimelineQuery`（`Branch` 范围、`kind IN (...)` 过滤、`position.sequence` 字段选择、降序分页、以及 `[low, top]` 区间查询）。
- **客户端窗口（CLI / Web / ACP）**：
  - *资源*：单次加载的临时原始页队列与客户端自身 `Projection` 视图状态，投影后释放原始页。
  - *生命周期*：沿用既有 attachment / 分支视图生命周期，切换或关闭时丢弃旧 generation 回复。
  - *调用方操作*：首开加载与用户触发“加载更早”。

---

## 3. Verification

实现落地时需由可观测流程测试覆盖以下场景（复用 App Server `transport_flow/history_window.rs`、CLI `session_host` 与 Web `chat-history` 既有套件）：

1. **参数校验与能力协商**：
   - 缺少 `tail=true` 或 `transcript=true`、与 `latestTurn`/`after` 并用、`entries=0`、`entries>64`、`limit=0`、`limit>256` 均返回 `invalid_params`；
   - 服务端未公布 `session.history.display.entries` 时，新客户端自动回退到 `transcript`；旧客户端连新服务端行为与现状完全一致。
2. **完整边界与未终结尾部**：
   - 多轮对话（含思考、正文、多工具调用、压缩摘要）中，单次 `entries=N` 返回完整条目正文而不从已完成回复中部截断；
   - 正在流式输出的未终结回复、未完成工具调用、`exec/started`、`collaboration/request`、`context/compaction-start` 在无最新终态锚点时完整返回；
   - 仅含 `branch/create`、`branch/create-failed`、`branch/end`、`branch/ended`、`input/withdraw`、`input/deleted`、或无模型输出的 `turn/end` 的区间均被正确计数和返回；
   - 0 锚点且超过 `limit` 条 B 类事件的分支仍按 `limit` 稳定分页并收敛到 `done=true`。
3. **截断与游标完备性**：
   - 单条目跨度超过 `limit`（事件上限截断）或超过 `HISTORY_TURN_BYTES`（4 MiB 字节截断）时，反复以 `before = nextBefore` 翻页直至 `done == true`，拼接结果与全量显示事件集合**严格无遗漏、无重复**，且每页满足 `nextBefore < before`；
   - 首条单事件介于 `HISTORY_TURN_BYTES` 与 `REPLY_FRAME_BYTES` 之间时，至少返回该 1 条并推进游标；超过 `REPLY_FRAME_BYTES` 时返回 `history_too_large`。
4. **成本与基准核验**：
   - 在真实多步工具会话上记录启用 `entries` 前后的首屏 RPC 往返次数、SQL 查询次数、解码事件数与耗时；保持压缩事件的 `replacement` 首屏零传输。

**主要不确定性**：本扩展优化的是首屏 RPC 往返次数（从最多 3–4 次降至 1 次）与条目起点完整性；实际延迟收益取决于真实长会话的条目事件密度与单次查询开销，需以大历史实测数据作为是否启用的依据。

---

## 4. Rule check

对照 [设计规则 §1 / §4 / §7.2](../../architecture/rust-agent/principles.md) 与 [ADR 002](../../adr/002-plugin-scope.md) D1–D5：

- **§1（Capability 与边界）**：本设计不新增 Capability、不新增进程/Session/分支插件，仅扩展 App Server 连接层显示读取参数与客户端消费策略。
- **§4 规则 1（作用域与生命周期）**：读取路由无持久状态，随单次 RPC 创建与释放，不持有跨请求缓存。
- **§4 规则 2（关键效果走 Timeline）**：不适用——纯只读显示查询，不产生业务副作用或影响模型执行。
- **§4 规则 3（事件处理器与取消）**：不适用——非 Dispatcher 处理器；查询复用既有 RPC 与 Store 取消边界。
- **§4 规则 4（状态归属与入口）**：不新增任何持久或内存业务状态；仅通过既有 `TimelineRead` / `TimelineQuery` 读取已发布事件。
- **§4 规则 5（依赖边界）**：不新增跨 crate 依赖；`dim-app-server` 与各客户端继续只通过既有协议 DTO 交互。
- **§4 规则 6（批写入）**：不适用——无写入。
- **§4 规则 7（复用既有机制）**：复用既有 `session.history.display`、`DisplayPage`、`(branch_id, kind, sequence)` 索引查询、8 条批解码、压缩摘要与客户端 `Window`/`Projection`。
- **§4 规则 8（向 owner 提需求）**：见第 5 节。
- **§4 规则 9（模型上下文边界）**：不适用——显示读取不进入模型上下文。
- **§7.2 所有者评审检查**：未跨边界替客户端做 UI 投影，未在存储层引入 UI 专用表/索引/语义分支，不破坏既有原子批次、导出或完整 `session.history` 合同。
- **ADR 002 D1–D5**：无新插件或 wiring 模块（D1/D2）；无配置进 loader 行（D3）；协议字段与能力名完全语言无关（D4）；不改动现有公开服务面（D5）。

---

## 5. Requirements raised to mechanism owners

| Owner / 跟踪 Issue | 问题与既有机制限制 | 通用能力需求 | 排序与兼容影响 | 依赖合同 |
| --- | --- | --- | --- | --- |
| TimelineStore（SQLite / PostgreSQL） / 无新增需求 | Step 1 仅需按 `kind IN (...)` 降序查 `position.sequence`（`limit = entries + 1`），Step 2 仅需在闭区间 `[low, top]` 内执行既有 26 类位置查询（`from = (branch, low), through = top`）。现有 `TimelineQuery` 与 `(branch_id, kind, sequence)` 索引已完全满足。 | **无新增 Store 能力需求**；沿用既有 `TimelineQuery` 范围与索引约定。 | 无格式、无索引、无迁移影响；双后端天然一致。 | [属性查询](../timeline-property-query.md)、[读取归属](../timeline-read-ownership.md) |
| App Server / #2422 | 既有 `display_transcript` 仅支持按逻辑事件数 `limit` 分页，长回复与非用户控制事件易触发多轮首开 RPC。 | 在 `session.history.display` 上增加可选 `entries` 参数与 `hello` 能力 `session.history.display.entries`，复用 `DisplayPage` 与既有字节预算。 | 完全向后兼容；未传 `entries` 时保持原行为。 | [Session 显示读取](session-display-read.md)、[Session 历史窗口](session-history-window.md) |
| CLI / Web / ACP 客户端 / #2422 | 客户端首开当前固定以 `limit=32` + 续页 `64` 补齐首屏。 | 协商 `session.history.display.entries` 时传入 `entries` 与 `limit`，保留原有 `Window`/`Projection` 跨页合并与回退逻辑。 | 未协商时自动回退到 `transcript` / `tail` / `latestTurn`。 | [客户端窗口](../clients.md#opening-a-conversation-with-a-bounded-window) |

---

## 6. Open questions

1. **默认分页参数调优**：首开 `entries = 16, limit = 128` 与加载更早 `entries = 32, limit = 256` 是初始建议值；实施前应结合大历史真实会话（含多工具批次与高密思考块）验证首屏单次 RPC 命中率与 P95 延迟。
2. **是否复用 Step 1 已发现的 `context/compaction` 位置**：Step 1 的 13 类锚点查询已包含 `context/compaction`；实施时可选择在 Step 2 保持与 `display_transcript` 完全一致的两路查询（代码最简、无额外分支），或复用 Step 1 区间内的压缩位置省去 1 次索引查询（需结合 ablate 评审决定）。
