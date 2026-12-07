# SQLite Timeline 存储格式演进设计（包 ⑥）

Scope: Process（App Server 原生 SQLite `TimelineStore` 存储所有者）。
Issue: [#2403](https://github.com/arcships/dim/issues/2403)、[#2402](https://github.com/arcships/dim/issues/2402)、[#2400](https://github.com/arcships/dim/issues/2400)。
相关合同：[Timeline 存储与读取](../../architecture/rust-agent/timeline-storage.md)、[原生存储格式](native-storage-format.md)、[属性查询](../timeline-property-query.md)、[未完成成员索引](timeline-member-index.md)、[状态字段索引](timeline-state-read-indexes.md)、[身份与恢复操作查询](timeline-identity-reads.md)、[Request delta storage](request-delta-storage.md)、[PostgreSQL Session storage](postgres-session-storage.md)。

---

## 1. 摘要与边界

本设计对应 `#2400` 复核裁剪后的 SQLite 持久化格式演进方案（包 ⑥），覆盖事件热列与紧凑标识（`#2403`）、顶层大对象内容寻址与统一可达性（`#2403`）、以及全文派生索引重组（`#2402`）。

- **双后端边界（已确认）**：SQLite 与 PostgreSQL 各自按引擎特性演进物理格式、表结构、索引与格式版本号，共享 `TimelineStore` 与 `QuerySpec` 的可观察行为合同（[#2400 确认](https://github.com/arcships/dim/issues/2400#issuecomment-7462046726)）。本设计只约束原生 SQLite 存储，不要求回改 PostgreSQL schema。
- **本设计包含**：
  1. 经读取成本证明的热列（含 `batch_end`）替换 JSON 表达式索引与 `coalesce(...)` 双路径；
  2. 规范 UUID 事件 ID 的 16 字节二进制存储（无损保留非规范拼写及历史/调用方 ID）与 32 字节二进制内容哈希；
  3. 顶层大对象（`capabilitySnapshot`、`response_output`）按 Session 内容寻址，配合**统一可达性入口**（关闭 F2）与**列头检查点锚点**（关闭 F3）；
  4. 保留现行合并输出行（`Row::Output`）、`timeline_output_ids` 与成员 AVL 树；
  5. FTS 按输出单元建 doc、水位驱动的延后/批量写入与崩溃补建，严格守住 `TextCandidate` 公开超集合同；
  6. 取代 D2 懒迁移的清晰升级与离线写新库迁移模型。
- **明确移出本设计**：操作表 `ops` 替代成员 AVL、D2 按 Session 懒迁移与混合编码备份、深层 JSON 子树字段级去重、逐 delta 拆回 `events` 头行与尾行搬移、独立 `tool_calls` 业务表，以及分块压缩（`#2404` 后置，见 §9）。
- **对外零变更**：不修改 `AgentEvent` 类型、冻结的 [事件格式 fixture](../../../crates/dim-agent-types/tests/fixtures)、`TimelineStore` 端口、`QuerySpec` 语义、`HistoryRenderer` 投影规则或任何跨语言服务面。

---

## 2. 问题与基线

`#2400` 在一份长期 alpha 存储（v53，4,211 MiB，1,839 个 Session，104 万物理行 / 158 万逻辑事件）上的统计与 `#2499` 在 v57 默认耐久设置下的 Rust 基准，共同指向 SQLite 存储层在轨道 A（A1 上下文部分索引、A2 同轮输出合写与 FTS 首插省空删、A4 清理无读者索引）完成后仍然残留的格式级开销：

| 类别 | v53 实测问题 | 现行 v58 代码中的结构成因 |
| --- | --- | --- |
| JSON 表达式索引 | 事件索引约 517 MiB；回放去表达式索引降 WAL 2.7 MB/s | `SqliteStorage::SCHEMA` 共定义 **9 个**求值 `json_extract`/`json_type` 的索引：`timeline_events_branch_interrupts`（`sqlite.rs:210`）、`timeline_events_requests`（`:214`）、`timeline_events_inputs`（`:218`）、`timeline_events_users`（`:222`）、`timeline_input_submissions`（`:226`）、`timeline_events_turns`（`:230`）、`timeline_events_scopes`（`:234`）、`timeline_events_source_positions`（`:238`）、`timeline_tool_use_starts`（`:250`）；其中 8 个有活跃读者，1 个（`timeline_tool_use_starts`）无活跃读者（详见 §4.1） |
| 文本标识重复 | 标识符文本合计约 1,114 MiB（占全库 32%） | 36 B 文本 UUID（`event_id`）与 64 B 十六进制内容哈希（`timeline_content.hash`）在表和索引中重复 |
| 顶层大对象重复 | `capabilitySnapshot` 占 78 MB（全库不同内容约 4 KB）；v58 新增 `response_output` 可同时出现在 `step/model-content` 与助手消息节点 | 目前仅对请求消息链表、`tools`、`system` 与大数组元素做内容寻址 |
| 边界读解析 `body` | `batch_end_at` 须解析物理行 JSON；`latest_snapshot` 须解析 `$.record.event.id/sequence` | `batch_end` 未独立成列；检查点锚点查询同时读列与 `body` JSON |
| 逐增量 FTS 文档 | 全文索引约 870 MiB，占 v53 并发回放 WAL 的 40%（8.2 MB/s） | 非排除保留域核心事件均写 `property='data'` 文档（`text.rs` `indexed`）；`step/thinking` 与 `step/text` 逐增量各写一条 `property='data'`，其中 `step/text` 还额外逐增量写 `property='data.delta'` 并同步维护 `timeline_text_tails`（199 字符重叠窗口仅覆盖 `step/text`，见 `text.rs` `index_event`，`:224-284`） |

> 口径说明：原始 v53 Python 回放（`synchronous=OFF`，20.4 MB/s WAL）与 `#2499` 的 v57 Rust 默认耐久基线（6.213 MB/s WAL，91.48 pages/round）分属不同驱动与负载。本设计实施阶段的每一项收益，均须以当前主干 v58+（含 `#2614` 后的代码）在一次性库、默认耐久设置下同口径对比前后。

---

## 3. 约束与不变量

| 约束 | 来源 | 本设计如何守住 |
| --- | --- | --- |
| 事件按原类型读写，编码仅存在于存储内部 | [timeline-storage §2](../../architecture/rust-agent/timeline-storage.md#2-存储编码) | 所有读取还原为完整 `StoredEvent`（含 `AgentEvent`、`trace`、`batch_end`），不泄漏存储列或引用到上层 |
| 历史与调用方事件 ID 原样往返，不重编号 | `#2400` 复核 · [timeline-identity-reads](timeline-identity-reads.md) | 仅规范小写带连字符 UUID 编为 16 B 二进制；非规范 UUID 拼写、冻结 fixture 的 `event-1` 及任意字符串按原 UTF-8 字节保留（§4.2） |
| 冻结的事件合同与 fixture 不变 | [principles §6](../../architecture/rust-agent/principles.md#6-验证) | `crates/dim-agent-types/tests/fixtures/` 与 `*_contract.rs` 零改动 |
| 覆盖 v58 新增事件、字段与 `before` trace | [native-storage-format v58](native-storage-format.md#1835-v58provider-web-search-的事件与字段) | `step/provider-tool`、`step/source`、`input/message.web_search`、`ModelContentData.response_output`、`Message.response_output` 与 `WireTrace` 内全部 `WireDraft` 逐字段无损往返 |
| 成员查询在固定历史 `through` 下不受已结束历史线性影响 | [timeline-member-index §6](timeline-member-index.md#6-成本和边界) | 保留成员 AVL 树与全部 13 个 Profile，不用普通区间表替代（§6.1） |
| `TextCandidate` 返回分区拼接属性的超集 | [timeline-property-query](../timeline-property-query.md) | 水位之后的未索引尾部（含崩溃后未刷入区间）自动放行；无证明覆盖的查询词自动放行（§6.2、§6.3） |
| 读连接分段释放，fork/delete 分块让锁，不长期占写锁 | [timeline-storage §4, §7](../../architecture/rust-agent/timeline-storage.md#有界读取与恢复扫描) | 读路径保持 256 序号/节点分块释放；大库重写走离线新库迁移，不在守护进程运行期单事务阻塞写锁（§8） |
| 全库单一格式门禁，备份/导出/PG 导入与回收语义一致 | [native-storage-format](native-storage-format.md#启动不兼容诊断) · [postgres-session-storage](postgres-session-storage.md) | 不引入混合编码库与混合编码备份；启动门禁、备份校验、只读导出与 PG 导入保持单一确定格式（§8） |
| 不可达内容回收不误删、不遗漏 | [reclaim](../../../crates/dim-app-server/src/storage/reclaim.rs) · `#2403` F2 | `fork`、回收、一致性校验与导出共用唯一可达性入口（§5.2） |
| 恢复快照命中不静默退化 | [timeline-storage §4](../../architecture/rust-agent/timeline-storage.md#压缩检查点) · `#2403` F3 | `latest_snapshot` 直接比对列头，验收显式断言恢复命中快照（§4.5） |

---

## 4. 热列、紧凑标识与检查点锚点（#2403）

### 4.1 经读取成本证明的热列

仅将现有索引已证明高频使用、或边界判定必需的字段提升为 `timeline_events` 的类型化列；长尾字段继续保留在正文并由既有查询求值路径在按列缩小候选后过滤（不引入任意 JSON 索引注册表）：

| 列 | SQLite 类型 | 来源与语义 | 替代的现有机制 |
| --- | --- | --- | --- |
| `batch_end` | `INTEGER NOT NULL CHECK (batch_end >= last_sequence)` | 该物理行末尾逻辑事件所属原子批次的终点（普通行 `batch_end >= sequence`，合并输出行内部各逻辑事件自身即批尾时 `batch_end = last_sequence`） | 替代 `batch_end_at` 回退取行再解析 JSON |
| `uuid_id` | `INTEGER NOT NULL CHECK (uuid_id IN (0, 1))` | 标识 `event_id` 是否为规范 16 字节二进制 UUID（`Row::Output` 物理行 `event_id IS NULL` 且 `uuid_id = 0`） | 配合 16 B 二进制 `event_id` 无损保留历史 ID |
| `event_id` | `BLOB`（可空，合并输出行为 `NULL`） | `uuid_id = 1` 时为 16 B 大端 UUID；`uuid_id = 0` 且非空时为原始 UTF-8 字节 | 替代 36 B `TEXT` 的 `timeline_events_by_id` |
| `request_id` | `BLOB`（可空） | 仅当 `data.request_id`（普通行）或合并输出行 `request_id` 为 JSON 字符串时写入（规范 UUID 同样可按标签压缩，或保留原始 UTF-8 字节，见 §4.2） | 替代 `timeline_events_requests` 的 `coalesce(json_extract(...))` 表达式索引 |
| `turn_id` | `BLOB`（可空） | 同上，来自 `data.turn_id` 或合并输出行 `turn_id` | 替代 `timeline_events_turns` 的 `coalesce(json_extract(...))` 表达式索引 |
| `input_id` | `BLOB`（可空） | 仅当 `data.input_id` 为 JSON 字符串时写入 | 替代 `timeline_events_inputs` 表达式索引 |
| `submission_id` | `BLOB`（可空） | 仅 `kind = 'input/message'` 且 `data.submission_id` 为 JSON 字符串时写入 | 替代 `timeline_input_submissions` 表达式索引 |
| `scope_kind`, `scope_timeline`, `scope_id`, `scope_status` | `TEXT`（可空） | 仅 `kind = 'context/scope'` 且对应路径为 JSON 字符串时写入 | 替代 `timeline_events_scopes` 表达式索引（[timeline-state-read-indexes](timeline-state-read-indexes.md)） |
| `epoch`, `source_branch`, `source_sequence` | `TEXT` / `INTEGER`（可空） | 仅 `kind = 'context-usage/recovered'` 且 `epoch` 为字符串、`current.at.branch/sequence` 为安全整数时写入 | 替代 `timeline_events_source_positions` 表达式索引（数值排序无需 JSON 解析） |
| `branch_interrupt` | `INTEGER NOT NULL DEFAULT 0 CHECK (branch_interrupt IN (0, 1))` | 仅 `kind = 'stop/interrupt'` 且 `data.scope == 'branch'` 时置 `1` | 替代 `timeline_events_branch_interrupts`（`sqlite.rs:210`），同步将 `members.rs:382` 改为读列条件 |
| `has_user` | `INTEGER NOT NULL DEFAULT 0 CHECK (has_user IN (0, 1))` | 仅普通事件 `data.user` 字段存在（非缺失，含扩展事件显式 JSON `null`，严格等价现行 `json_type(body,'$.record.event.data.user') IS NOT NULL` 与 `QueryFilter::Present` 语义）时置 `1` | 替代 `timeline_events_users`（`sqlite.rs:222`），同步将 `query.rs:1193, 1489, 1553` 的 `Present(data.user)` 改为读列条件 |

**全部 9 个现行 JSON 表达式索引的逐一处置清单**（对齐 `SqliteStorage::SCHEMA`）：

| # | 现行索引（`sqlite.rs`） | 活跃读者 | 处置方式 | 目标索引 / 备注 |
| --- | --- | --- | --- | --- |
| 1 | `timeline_events_branch_interrupts`（`:210`） | `members.rs:382` | **热列替换** | `(session_id, branch_id, sequence) WHERE branch_interrupt = 1` |
| 2 | `timeline_events_requests`（`:214`） | `query.rs` | **热列替换** | `(session_id, branch_id, kind, request_id, sequence) WHERE request_id IS NOT NULL` |
| 3 | `timeline_events_inputs`（`:218`） | `query.rs` | **热列替换** | `(session_id, branch_id, kind, input_id, sequence) WHERE input_id IS NOT NULL` |
| 4 | `timeline_events_users`（`:222`） | `query.rs:1193, 1489, 1553` | **热列替换** | `(session_id, branch_id, kind, sequence) WHERE has_user = 1` |
| 5 | `timeline_input_submissions`（`:226`） | `query.rs` | **热列替换** | `(session_id, branch_id, submission_id, sequence) WHERE kind = 'input/message' AND submission_id IS NOT NULL` |
| 6 | `timeline_events_turns`（`:230`） | `query.rs` | **热列替换** | `(session_id, branch_id, kind, turn_id, sequence) WHERE turn_id IS NOT NULL` |
| 7 | `timeline_events_scopes`（`:234`） | `query.rs` | **热列替换** | `(session_id, branch_id, kind, scope_kind, scope_timeline, scope_id, scope_status, sequence) WHERE kind = 'context/scope'` |
| 8 | `timeline_events_source_positions`（`:238`） | `query.rs` | **热列替换** | `(session_id, branch_id, kind, epoch, source_branch, source_sequence, sequence) WHERE kind = 'context-usage/recovered'` |
| 9 | `timeline_tool_use_starts`（`:250`） | **无活跃读者**（注：[native-storage-format.md](native-storage-format.md#分页查询) `:1165` 仍登记其历史跨页用途，但现行 `query.rs` 已无引用） | **A4 退役移除** | 退役前由 A4 的 `EXPLAIN QUERY PLAN` 核验确认无查询依赖；若 A4 尚未落地则随模型 2 一并删除，不迁为热列索引，并随实现 PR 清理 `native-storage-format.md` 对应条目 |

**标量类型与合并行边界规则**：
- 若某扩展事件或异常记录在对应路径存了非预期 JSON 类型（例如把数字写进 `data.request_id` 或把非整数浮点写进 `data.current.at.sequence`），对应热列保持 `NULL`，该行不进入对应部分索引；查询编译器对非预期类型的查询条件或 `IS NULL` 谓词仍沿用通用精确求值，不改变 `QueryValue` 标量相等与排序语义。
- 若某条合并输出行覆盖多条逻辑事件，且其内部存在跨物理行边界的原子批次（当前流式增量各自为独立批，若未来测试/导入构造多增量原子批），按物理行记录末尾 `batch_end` 之外，行内逻辑事件的精确 `batch_end` 仍以行内记录为准；当 `batch_end == last_sequence` 且行内无复合批时，`batch_end_at` 可直接由列返回而不解析 `body`。
- 所有新列索引均采用部分索引（`WHERE <col> IS NOT NULL` 或 `WHERE kind = '...'`），避免为不含该字段的事件写入空索引项。索引清单与 A4（清理无读者索引）及 `#2550` 协调落点，不重复创建已证明无读者的索引（如 `timeline_policy_turns`）；`timeline_events_by_kind` 与 `timeline_events_context` 按现有查询计划保留。

### 4.2 规范 UUID 16 字节二进制与非 UUID 无损往返

事件 ID 的编解码采用与 PostgreSQL 后端一致的无损规则（[postgres-session-storage](postgres-session-storage.md#persistence-and-access)）：

```text
encode_id(id: &str) -> (uuid_id, bytes):
  if parse_uuid(id) succeeds AND canonical_lowercase_hyphenated(uuid) == id:
      (1, uuid.to_be_bytes_16())
  else:
      (0, id.as_bytes())

decode_id(uuid_id, bytes) -> Result<String>:
  if uuid_id == 1:
      require bytes.len() == 16 -> canonical_lowercase_hyphenated(bytes)
  else:
      require valid_utf8(bytes) -> original string
```

- 规范小写带连字符 UUID（含存量 UUIDv4 与 `#2528` 之后新生成的 UUIDv7）均占 **16 字节**；
- 非规范拼写（大写、无连字符、花括号/URN）及历史/测试字符串（如 `event-1`、`event-{seq}`）均设 `uuid_id = 0` 并原样保存字节，往返、fork、导出和导入**永不改变原拼写**；
- 唯一索引与查询谓词均按 `(uuid_id, event_id)` 精确匹配，避免 16 字节原始字符串与 16 字节二进制 UUID 发生碰撞；
- `timeline_output_ids` 同步使用 `(uuid_id, event_id)` 替代 36 字节文本 `event_id`。
- 关联列（`request_id`、`turn_id`、`input_id`、`submission_id`）默认存紧凑字节：若希望在单列上同时支持 16 B UUID 压缩且不增加 4 个独立 `uuid_*` 标志列，可采用 **1 字节前缀标签**（`0x01 || 16B UUID`；`0x00 || raw UTF-8 bytes`），总宽 17 B，天然避免碰撞且无需额外标志列；在 §12 待评审问题中与“原样 UTF-8 BLOB”二选一确认。

### 4.3 32 字节二进制内容哈希

- `timeline_content.hash` 从 64 字节十六进制 `TEXT` 改为 32 字节原始 SHA-256 `BLOB`（`CHECK (length(hash) = 32)`），哈希计算仍为 `SHA-256(kind NUL body)`（校验语义不变，与 v16/v17 兼容导出时按小写十六进制格式化，读回时校验长度与摘要）；
- `timeline_array_elements.array_id` 与 `content_ref` 同样使用 32 字节 `BLOB`；
- 在 JSON `WireEvent` 内指向 `timeline_content` 的引用字段，在保留 JSON `body` 的前提下可保持 hex 文本或 base64url（43 字符）；若仅改动表与索引键为 32 字节 `BLOB`，`timeline_content` 主键树、`timeline_array_elements` 主键树和 `Node.parent` 之外的索引体积直接减半。

### 4.4 保留现行合并输出行与 `timeline_output_ids`

- 本轮**不**把合并输出行（`Row::Output`）拆回逐 delta 的 `events` 头行，也**不**移除 `timeline_output_ids`：
  - 现行 `Row::Output` 把 `step/thinking` 平均 8.5 个增量合并为 1 行，且 `timeline_events_by_id`（`WHERE event_id IS NOT NULL`）不含增量；拆行会让 `timeline_events`、`by_id`、`by_kind` 同时增加约 52% 行数，并在流式封口时造成尾行插入/删除/头行更新的二次 WAL 页写入；
  - 在 A2（同轮合并输出行延迟落行）落地后，合并输出行在单轮内仅写一次。只有当未来替代编码在 v58+ 默认耐久基线上实测同时优于“A2 后的合并输出行 + `timeline_output_ids`”时，再另立格式决定。

### 4.5 检查点锚点改读列头（关闭 F3）

- 现行 `latest_snapshot` 同时检查 `e.event_id = s.event_id` 与 `json_extract(e.body, '$.record.event.id') = s.event_id`、`json_extract(e.body, '$.record.event.sequence') = s.sequence`。一旦 payload 归一将冗余的 `id`/`sequence` 移出 `body`，该查询会返回空并**静默退化为全量重放**。
- 新格式中：
  - `timeline_snapshots` 同步携带 `(uuid_id, event_id BLOB)`（与 `timeline_events` 同编码）；
  - `save_snapshot` 校验目标事件行存在于 `timeline_events` 且 `(session_id, branch_id, sequence, uuid_id, event_id)` 匹配（外键约束仍成立，且要求非合并输出行）；
  - `latest_snapshot` 直接以列头条件 `e.session_id = s.session_id AND e.branch_id = s.branch_id AND e.sequence = s.sequence AND e.uuid_id = s.uuid_id AND e.event_id = s.event_id` 确认锚点，不再从 `e.body` 提取 `id` 或 `sequence`；
  - 验收必须显式断言“恢复确实命中了预期快照序号”，而不是只比对最终投影结果。

---

## 5. 顶层大对象内容寻址与统一可达性（#2403）

### 5.1 顶层内容种类（不做深层 JSON 子树拆解）

延续 `request-delta-storage` 的解耦边界：存储层只按**顶层字段**做内容寻址，不拆解 `ToolResult` 与 `MessagePart::ToolResult` 等异构内部子树，避免存储编码随 `EventKind` 内部字段演进产生强耦合。

| `timeline_content.kind` | 来源对象 | 去重范围与触发条件 | 回收策略（§5.2） |
| --- | --- | --- | --- |
| `'node'` | 请求消息前缀链表节点（既有 v17） | `context/prepare`、`model/call` 及其 `before` trace drafts | 可回收（不可达即删） |
| `'message'` | 历史 v16 单条请求消息（只读兼容） | 历史行 | 可回收（既有规则） |
| `'tools'` | `ModelRequest.tools`（既有 v16/v17） | 同上 | 可回收（见下） |
| `'system'` | `ModelRequest.system`（既有 v16/v17） | 同上 | 可回收（见下） |
| `'array-element'` | `data.changes` 大数组元素（既有 v39） | 超过 4096 B 的 `changes` 数组 | 随 `timeline_array_elements` 定位器维护，不进普通白名单 |
| **`'capability-snapshot'`**（新增） | `ModelRequest.capability_snapshot`（`context/prepare`、`model/call` 及 trace drafts） | 非空即按 Session 内容哈希去重（v53 实测 78 MB → ~4 KB 不同值）；沿用写入器 `Weak` 备忘指针相等跳过序列化 | 可回收（统一可达性覆盖） |
| **`'response-output'`**（新增） | v58 `ModelContentData.response_output` 与 `Message.response_output`（类型同为 `ProviderResponseOutput`） | 非空且序列化长度超过阈值（建议 1024 B）时按 Session 内容哈希去重，自然消除 `step/model-content` 与助手请求消息节点的双份存储，无需理解内部结构 | 可回收（统一可达性覆盖） |

- **校验规则**：读取每个内容行时，校验 `kind` 与 `SHA-256(kind NUL body) == hash`；缺失、摘要不符、种类不符或 JSON 损坏一律返回存储错误，绝不静默还原为空。
- **v58 与 `before` trace 闭环**：
  - `step/provider-tool`、`step/source`、`input/message.web_search` 随原事件无损往返；
  - `WireTrace` 的 `original` 与每个非空 `steps[].result` 沿用同一套顶层内容引用编码与可达性枚举，确保 `trace()`、fork 和导出对带 trace 的请求及 v58 `response_output` 均逐字段一致。

### 5.2 统一内容可达性入口（关闭 F2）

将现有分散在 `fork_references`、`reclaim::reachable`、`reclaim::assert_held` 的三处引用枚举收敛为**单一权威入口**，供 fork、离线回收、一致性校验与导出共同调用：

```text
session_content_roots(conn, session_id, branch_cut?)
  ├── 遍历范围内 timeline_events（按 rowid / sequence 分页，每页 256 行释放读连接）
  │     ├── WireEvent.refs (list/messages, tools, system, capability_snapshot)
  │     ├── WireEvent.response_output_ref（若有）
  │     ├── WireEvent.changes（array locators -> timeline_array_elements.content_ref）
  │     └── WireTrace.original / steps[].result 的同类全部引用
  └── content_closure(conn, session_id, roots)
        ├── 递归沿 kind = 'node' 的 parent 向上闭合
        └── 对闭合到的每个 'node'，收集其内部顶层 response_output_ref（若有）
```

- **回收安全不变式**：`dimcode daemon vacuum` 在删除任何行前，对全库每个 Session 通过上述唯一入口计算完整可达闭包并执行 `assert_held`；任一 Session 缺失被引用的内容行则整次回收拒绝执行且不改动数据库。
- **`CANDIDATE_KINDS` 扩展提案（待 §12.3 Q4 确认）**：在统一可达性覆盖全部顶层种类后，建议允许 `reclaim::obsolete_content` 回收不可达的 `'node'`、`'message'`、`'tools'`、`'system'`、`'capability-snapshot'`、`'response-output'`（不回收 `'array-element'`，其生命周期仍由数组定位器与两阶段 Session 删除负责），避免新增内容种类变成只增不回收的孤立垃圾。

---

## 6. 派生结构：保留成员 AVL，重设计 FTS（#2402）

### 6.1 保留成员 AVL

保留 `timeline_member_nodes`、`timeline_member_roots`、`timeline_member_origins`、`timeline_member_terminals` 与现有 **13 个** Profile（`members.rs:57`：`input/v1`、`tool/v1`、`exec/v1`、`collaboration/v1`、`input-handover/v1`、`prepare/v1`、`model-call/v1`、`model-start/v1`、`compaction-attempt/v1`、`compaction-command/v1`、`approval/v1`、`collaboration-delivery/v1`、`exec-wake/v1`；注：早期 `#2402` 笔记曾按旧版本记为 11 个，以现行代码 13 个为准）：

- 既有合同 [timeline-member-index §6](timeline-member-index.md#6-成本和边界) 明确禁止用普通 B-tree `(from, to)` 区间表替代版本化 AVL，因为固定历史 `through < head` 下的 2D 区间查询会随已结束历史线性退化；
- `tool/v1` 的多值数组分组、`exec-wake/v1` 的中断代资格与多 tag 闭合、`exec/v1` 已结束 origins（`pick:First`）及每分支序号 0 空根标记均依赖当前成员树结构。
- 若未来决定放松历史 `through` 复杂度合同，须先修订 `timeline-member-index.md` 并另立独立设计。

### 6.2 FTS 按输出单元建 doc 与水位驱动延后写入

针对 FTS 在 v53 实测中占 40% WAL（8.2 MB/s）和 ~870 MiB 体积的问题，将“每个增量一条 doc + `timeline_text_tails` 199 字符重叠”改为**按闭合输出建 doc + 显式水位表**：

1. **输出单元粒度**：
   - 流式 `step/text` 与 `step/thinking` 增量不再逐条写 FTS，也取消 `timeline_text_tails`；
   - 当某次请求的输出闭合（收到同 `request_id` 的 `step/model-output-end`，或分支/轮次终止结算）时，按 `(session_id, branch_id, request_id)` 将该次输出的完整 `step/text` 文本合并为**一条** `property = 'data.delta'` 的 FTS doc，以及对应输出的聚合 `data` doc（记录该输出覆盖的逻辑序号起止范围 `[first_seq, last_seq]`，命中后返回该范围物理行作为候选）。
   - 非增量核心事件仍按原覆盖范围每事件一条 doc。
2. **显式水位表保证延后写与崩溃恢复零漏召回**：
   - 新增持久化水位表（与 `timeline_text` / `timeline_text_tails` 一致，不建指向 `timeline_branches` 的外键，以兼容现行两阶段删除与 `PRAGMA foreign_key_check`）：
     ```sql
     CREATE TABLE timeline_text_watermarks (
         session_id TEXT NOT NULL,
         branch_id TEXT NOT NULL,
         indexed_through INTEGER NOT NULL CHECK (indexed_through >= 0),
         PRIMARY KEY (session_id, branch_id)
     );
     ```
   - **水位初始化与空行兜底（防止 `NULL` 漏召回）**：
     - 每次创建分支、fork 分支、或模型 2 离线迁移时，均显式初始化 `timeline_text_watermarks(session_id, branch_id, indexed_through)`：新建/fork 分支种子写入 `0`；模型 2 离线迁移后，每个迁移分支写入其**最新已闭合分区边界 `W_closed <= branch_head`**（保证不存在任何未闭合的 `request_id` 输出同时横跨 `W_closed` 两侧——若有未闭合流式输出，其全部事件均落在 `(W_closed, branch_head]`；若无任何未闭合输出则 `W_closed = branch_head`）；
     - 同时，查询 SQL 对水位读取**一律使用 `COALESCE(w.indexed_through, 0)`**（记为 `W_eff`）：即使极端情况下缺行，`W_eff = 0`，`[lo, min(hi, 0)]` 为空而 `(0, hi]` 覆盖全部 `[lo, hi]`，绝不会因为 `min(hi, NULL)` 为 `NULL` 或 `sequence > NULL` 为假而返回空候选集。
   - **写入侧水位推进不变式**：写入轮提交事件事实时，**不必同步写 FTS**（或在达到有界窗口 / 输出闭合后于独立轻量批次刷新）；每次刷新 FTS 时，在同一 SQLite 事务内写入截至某个**已闭合分区边界** `W` 的全部纳入索引范围（保留域且非排除，见 `text.rs` `indexed`）的 FTS doc，并将 `indexed_through` 推进到 `W`（绝不把水位推进到尚未闭合的流式输出内部）。
   - **查询侧无条件兜底与分区完备扩展（守住分区级 `TextCandidate` 超集合同）**：执行 `TextCandidate` 查询时，对每个可见分支段 `[lo, hi]`，令 `W_eff = COALESCE(indexed_through, 0)`，记未索引尾部为 `T = (max(lo - 1, W_eff), hi]`：
     1. **已索引前缀 `[lo, min(hi, W_eff)]`**：使用 FTS 索引收窄候选；
     2. **未索引尾部 `T`**：全部物理行直接放行（含新建/fork 分支首刷前、正在流式输出的增量、尚未刷入 FTS 的尾部、以及进程崩溃重启后遗留的未索引后缀）；
     3. **分区完备扩展（关键不变量）**：按 [properties.rs](../../../crates/dim-agent-runtime/src/timeline_query/properties.rs) 分区合同，只要分区拼接后的文本命中全部词项，**该分区的全部可见成员**（含序号 `<= W_eff` 的成员）都必须出现在候选集中。因此，只要本次查询带有非空 `partition_by` 且 `T` 非空（`hi > W_eff`）：
        - 若 `partition_by` 对应已建热列的 `data.request_id`（即 `step/text` `data.delta` 与按请求分区的 `data` 查询），查询同时将 `[lo, min(hi, W_eff)]` 内与 `T` 中任一事件共享同一 `request_id` 的**全部可见事件**一并放行（走 §4.1 `request_id` 热列索引，在仅 1 个活跃请求/短尾部的常见场景下开销为 `O(单请求事件数)`）；
        - 若 `partition_by` 包含未映射到 `request_id` 的其他字段，则保守放行整个可见分支段 `[lo, hi]`；
        - 稳态下 `W_eff >= hi` 时 `T` 为空，分区扩展零额外开销。
     - 由此保证：即便某分区（例如未闭合流式输出或后续追加同 `request_id` 事件）触及未索引尾部，在首次刷新与输出闭合之前发起的任意 `TextCandidate` 查询仍与 `MemoryTimelineStore` 保持完整分区级超集一致。
   - **崩溃恢复与有界追赶**：守护进程重启后，若某分支 `W_eff < branch_head`，无需在启动事务阻塞重建——任何查询都会通过尾部放行 + 分区完备扩展自动保持 100% 召回正确性，同时后台/空闲维护任务或该分支下一次闭合写入按每批不超过 256 个逻辑序号分块把 `indexed_through` 追平至最新闭合边界。
   - **fork 与两阶段删除**：
     - **fork**：因 `timeline_text_fts` 为无内容表（`content=''`），无法在不重分词正文的前提下直接拷贝倒排表；fork 默认将新分支的 `timeline_text_watermarks.indexed_through` 设为 `0`（立即可通过 `(0, hi]` 保证 100% 召回），并交由上述每批 ≤ 256 序号的有界追赶重建 FTS。
     - **两阶段删除**：现行删除在 Phase 1 `drop_visible_rows`（`timeline.rs:4575`）关外键删除 `timeline_branches`（`timeline.rs:4590`、`sqlite.rs:2453`），在 Phase 2 `drop_timeline_rows`（`timeline.rs:4607`）按 256 行分批可重试删除 `timeline_text` / `timeline_text_tails`（`timeline.rs:4618-4619`）。`timeline_text_watermarks` 纳入 Phase 2 `drop_timeline_rows` 同批可重试清理；因无指向 `timeline_branches` 的外键，Phase 1 中断中间态下水位表**不引入任何新增外键违规**（与 [native-storage-format.md](native-storage-format.md) v42 两阶段删除中断容忍口径一致），重试删除后可清净残余水位与 FTS 行。
   - **`timeline_text` / `timeline_text_partition` 紧凑键（对齐 `#2402`）**：
     - FTS 重组完整随**模型 2**（离线写新库全量重建 FTS）交付（见 §8.2）：统一将 `property` 收敛为整数枚举（`0 = data`，`1 = data.delta`），将 `partition_key` 改为紧凑二进制键（沿用 §4.2 编码规则，缩小 `timeline_text` 与 `timeline_text_partition` 索引宽度），并记录按输出文档的逻辑序号起止范围 `[first_seq, last_seq]`，彻底避免新旧文档粒度混存。

### 6.3 守住 `QueryFilter::TextCandidate` 公开超集合同（已确认）

`QueryFilter::TextCandidate` 的公开合同承诺：返回“分区拼接后的目标属性经 Unicode 小写化后包含全部词项的超集”（`properties.rs`），`MemoryTimelineStore` 对完整 `data` JSON 序列化文本做匹配。[#2400 维护者决定](https://github.com/arcships/dim/issues/2400#issuecomment-7462046726) 已确认 **FTS 保持公开超集合同不变（选项 K1）**，不收紧运行时合同：

- **不能静默丢失仅出现在 JSON 键名、UUID、十六进制哈希或短词中的命中**。
- **声音守卫（sound guard）**：若在非增量 `data` doc 中省略 JSON 键名或 UUID/十六进制以节省体积（v53 抽样 553 → 418 MiB，−25%），查询编译器必须在执行计划中做声音守卫：只有当所有词项均长度 ≥ 3、为纯 ASCII trigram 字符、不匹配被排除的 UUID/hex 形态，**且**确认不会只命中被省略的 JSON 键名时，才允许 FTS 剪枝；无法证明覆盖时，自动放行该段候选给精确求值器（保证永远不违反超集合同）。
- **非 narrative 调用点核验**：在实施前，用真实语料对仓内全部 **5 处**非 narrative 调用点（`timeline_tree.rs` 3 处、`collaboration.rs` 1 处、`dim-goal/src/branch.rs` 1 处）分别在长历史下测命中与未命中的读取字节，确认哪些调用点可改为热列/结构化条件。
- *（已否决替代方案）* 收紧 `TextCandidate` 公开合同为“仅覆盖标量值文本”（原备选 K2）会跨入 `dim-agent-runtime` 合同并改变内存后端语义，本次不采用。

---

## 7. 查询执行与边界

- **热列谓词下推**：查询编译器对 §4.1 中的全部热列直接生成列等值/范围/排序 SQL（`e.request_id = ?`、`e.turn_id = ?`、`e.input_id = ?`、`e.submission_id = ?`、`e.has_user = 1`、`e.scope_kind = ? ...`、`e.epoch = ? AND e.source_branch = ? ORDER BY e.source_sequence DESC, e.sequence DESC`），移除 `coalesce(json_extract(...))` 与针对 `body` 的冗余类型守卫；`members.rs:382` 同步改用 `e.branch_interrupt = 1`；保留对 `Row::Output` 合并行内逻辑事件的展开与精确定位。
- **跨页与关联可见性**：外层分页游标绝不截断 `EXISTS`/`NOT EXISTS` 内层可见历史与未落盘尾部（沿用既有 `input_identity_relations_keep_the_full_ancestor_range_across_pages_and_tails` 等验收场景）。
- **`batch_end_at` 与 `latest_snapshot`**：均直接读 `timeline_events` 列，不解析 `body` JSON。
- **上下文索引（A1 衔接）**：保持 A1 的 `= 1` 物理谓词以命中 `timeline_events_context`。

---

## 8. 格式版本、准入与迁移策略（取代 D2）

### 8.1 为什么否决 D2（按 Session 首次取用懒迁移 + 混合编码备份）

1. **击穿全库单一格式门禁**：现行启动门禁（`known_format`/`same_schema`）、备份校验（`validate_backup_schema` + `PRAGMA foreign_key_check`）、`reclaim::obsolete_content`、只读导出与 PG 导入指纹（`postgres/import.rs`）全部依赖全库单一确定格式。一旦允许混合编码库与混合编码备份，只读打开/只读导出/跨版本备份恢复就必须长期维护双解码路径，旧解码器无法在“一个发布周期后”安全退场。
2. **阻塞 SQLite 单写者**：真实库最大单 Session 为 59.4 MB（15.2 万事件）。在运行中守护进程内单事务转换并删除旧行会长时间独占 SQLite 写锁，卡死其他活跃 Session 的写入轮（违背 `timeline-storage.md` 分块让锁原则）。
3. **原地删除不缩容**：同库内转换+删除旧行只把旧页归入 freelist，迁移过程中库文件会先膨胀 1.5–2×，结束后仍须额外停机 `VACUUM`。

### 8.2 推荐的双层格式步与迁移模型

将本设计中的变化按**是否需要改写历史行**分为清晰的两类，绝不在同一个格式步里混入双编码并存：

| 类别 | 适用改动 | 升级方式 | 优点与约束 |
| --- | --- | --- | --- |
| **模型 1：纯增量、零旧行改写格式步**（同 v17/v52 模式） | 仅新增顶层内容种类（`'capability-snapshot'`、`'response-output'`）+ 统一可达性入口 + 列头检查点锚点准备；**不改 FTS 表结构与文档粒度** | 启动准入事务内仅改 schema/标记，**不扫描、不改写业务行**；旧行按既有编码永久可读，单向升版本，旧 daemon 启动即拒读 | 毫秒级启动、零锁阻塞、零双表与零新旧 FTS 粒度混存；但**不能**把存量 `TEXT` ID/哈希原地变紧凑，也**不能**把存量行回填进新热列 |
| **模型 2：离线写新库迁移**（`dimcode daemon migrate`） | 为全库引入 §4.1 全部热列 + 移除全部 9 个 JSON 表达式索引（8 个由热列索引替换，1 个 `timeline_tool_use_starts` 由 A4/本步退役）+ §4.2 16B 二进制 UUID + §4.3 32B 二进制哈希 + §6.2 完整 FTS 重组（按 output 建 doc、紧凑键、`timeline_text_watermarks` 与移除 `timeline_text_tails`） | 停机持有库租约，按 Session 分批流式写入临时新库文件（`<db>.migrate-staging`），对每个分支截至最新闭合分区边界 `W_closed` 重建完整按 output FTS 并写入 `indexed_through = W_closed`（未闭合流式尾部留在 `(W_closed, head]` 交由 §6.2 尾部与分区完备兜底）；写完执行全库校验（schema + 标记 + `integrity_check` + `foreign_key_check` + `assert_held` + 往返校验），通过后原子保留旧库备份并切换替换；中断可安全重试 | 保持 **100% 全库单一格式与单一 FTS 粒度门禁**、不锁活跃守护进程、迁移后起步即具备完整闭合前缀覆盖、输出即紧凑文件**无需再 `VACUUM`**、旧程序干净拒读；代价是迁移期间需停机与约 0.5–1× 临时磁盘余量 |

**实施建议**：
- 将 FTS 按 output 重组与 `timeline_text_watermarks` 统一归入**模型 2**（不与旧逐 delta FTS 在模型 1 中混存），即可彻底避免跨升级边界的旧/新文档混查复杂度；若希望尽快先收割最安全、无停机的去重收益，可先交付**模型 1（顶层 `'capability-snapshot'`/`'response-output'` 去重 + 统一可达性 + F3 检查点列校验准备）**，再交付**模型 2（热列去全部 9 个 JSON 表达式索引 + 16B ID / 32B 哈希 + 完整按 output FTS 重建）**；或若希望用户只经历一次格式升级，则全部收敛进一次**模型 2 离线新库迁移**。
- **格式版本号分配原则**：本文不预设具体整数版本号；实现 PR 在其实际父提交（协调 `#2550` 提议的 SQLite v59 与 A4 索引清理）上分配独立连续版本号，写入 [native-storage-format.md](native-storage-format.md)，绝不复用任何已提交版本号。
- **旧库与导入兼容**：
  - 旧 daemon 打开新格式库时，经既有启动门禁干净拒绝并写 `<database>.startup` 诊断文件，保留原库数据；
  - 备份（`backup_store`）与恢复（`restore_store`）仅接受当前精确单一格式；
  - `dimcode app-server --import-postgres` 的只读导入与指纹计算同步适配新格式，同时继续按现有门禁支持旧格式（v57/v58/v59）直读导入。

---

## 9. 已否决与后置方案（消融评审记录）

| 方案 | 结论 | 原因 |
| --- | --- | --- |
| 操作表 `ops(start_seq, end_seq)` 替代成员 AVL（原 `#2402`） | **否决** | 直接违背 `timeline-member-index.md §6`（固定历史 `through < head` 退化为 `O(H)` 区间扫描），且未覆盖 13 个 Profile 的多分组（`Groups::Elements`）、中断代资格（`exec-wake/v1`）、已结束 origins（`exec/v1`）与序号 0 空根契约 |
| D2 按 Session 懒迁移 + 混合编码备份（原 `#2403`） | **否决** | 击穿单一格式门禁、备份、只读导出与 PG 导入指纹，旧解码器无法退场，59.4 MB 大 Session 单事务阻塞 SQLite 单写者，原地删除只进 freelist（§8.1） |
| `Row::Output` 逐 delta 拆回 `events` 头行 + 尾行搬移（原 `#2403`） | **否决** | `events`、`by_id`、`by_kind` 三棵树行数膨胀 +52%（原估算漏算，F1），流式“写尾行 → 搬移删尾行 → 改头行”在 WAL 页模型下造成二次脏页与碎片（§4.4） |
| D1 深层字段级 JSON 子树去重（原 `#2403`） | **否决** | `ToolResult` 与 `MessagePart::ToolResult` 结构不同，拆解内部 JSON 子树把存储编码强耦合到各 `EventKind`/`MessagePart` 演进，并放大可达性误删风险（F2） |
| 独立 `tool_calls(step#, call_id, ...)` 业务表（原 `#2403`） | **否决** | 混淆按 `call_id` 跟踪的 `step/tool-use` 与按批次 `call_event_id` 跟踪的 `step/tool-call`/`step/tool-result`，且增加每轮提交触碰的 B-tree 数量 |
| 强制 SQLite 与 PostgreSQL 共用同一套物理表（原 `#2415`） | **否决** | `#2528`/`#2614` 已落地适配 PG 特性的物理 schema，双后端统一守 `TimelineStore`/`QuerySpec` 行为合同更清晰（§1） |
| 整数代理键 `sid/bid/kind#` 替换全部外键 | **待定（默认不并入首轮）** | 仅在模型 2 离线重写中可行，且改动涉及 15+ 张引用 `agent_sessions(session_id)` 的表；须先对比“仅二进制 UUID/哈希 + 热列”后的剩余标识体积再决定是否值得引入映射复杂度（见 §12 问题 2） |
| payload 按分支 64 KB 分块压缩（`#2404`） | **后置** | 压缩几乎不降 WAL，且按分支封块与跨分支/跨事件内容去重互相吃预算；等本设计在 v58+ 上跑出“仅去重”基线后，再对比“大内容行单行压缩”与“按分支封块”的净收益、WAL 写放大与点读 p99 |

---

## 10. 影响面与 Rule check

### 10.1 影响面

| 模块 | 变更 | 理由 |
| --- | --- | --- |
| `dim-app-server` 存储层（`sqlite.rs`、`timeline.rs`、`codec.rs`、`query.rs`、`members.rs`、`text.rs`、`identities.rs`、`reclaim.rs`、`backup.rs`、`export.rs`、`postgres/import.rs`） | 热列与索引（含 `branch_interrupt`/`has_user`）、二进制 UUID/哈希、新增顶层内容种类、统一可达性、列头快照锚点、FTS 输出单元与水位表、两阶段删除扩展、离线迁移命令与新格式步骤 | 全部属于原生存储所有者的内部格式与查询执行职责 |
| `dim-cli`（若采用模型 2） | 增加/接入离线迁移维护子命令 `daemon migrate`（与现有 `daemon vacuum` 同层） | 仅暴露存储维护入口，不新增业务语义 |
| `dim-agent-types`、冻结 fixtures、`Timeline`、`Dispatcher`、`TimelineStore` 端口、`QuerySpec`、`HistoryRenderer`、全部业务 Capability、客户端协议 | **无变更** | 存储编码对上层完全透明；`TextCandidate` 维持既有公开超集合同（§6.3） |

### 10.2 所有者设计三问（[principles §7.1](../../architecture/rust-agent/principles.md#71-设计三问)）

本设计不新增所有者、不新增 Capability，改动均落在现有进程作用域存储所有者（App Server 的 SQLite `SessionStore` / `TimelineStore`）内部：

| 问题 | 回答 |
| --- | --- |
| 资源 | 持有本地 SQLite 写连接、至多 4 个只读连接、数据库文件租约锁（`<db>.lock`）、写入轮队列与只读备忘；全部在所有者内部创建、排空、关闭与解锁，不交出连接或句柄 |
| 生命周期 | 进程启动准入时打开/校验格式；离线迁移命令在守护进程停止、取得同一文件租约后运行并自成收尾，失败保留原库与清理/复用暂存文件；关闭时先停准入再排空写入轮、关读连接、关写连接、释放租约 |
| 对外业务 | 继续通过现有 `store` 数据面与 `TimelineStore` 端口提供操作，不新增插件可见方法或错误种类；仅在模型 2 下复用运维入口提供离线迁移命令，取消或中断不破坏原库 |

### 10.3 Rule check（[principles §1, §4, §7.2](../../architecture/rust-agent/principles.md) 与 [ADR 002](../../adr/002-plugin-scope.md) D1–D5）

| 规则 | 回答 |
| --- | --- |
| §1 插件、部件与 Capability 边界 | 不新增插件或 Capability；改动收敛在现有进程级原生存储所有者内，App Server 不增加任何新业务规则 |
| §4 规则 1（指令与结果事件） | 不适用：不修改其他模块拥有的业务状态，不新增事件 |
| §4 规则 2（交接不可撤回） | 不适用：不涉及业务对象交接 |
| §4 规则 3（`before` 回调） | 不新增、不改动；存储编码在 `before` 链执行完毕后运行，并将 `trace` 内的草稿以相同顶层引用规则持久化 |
| §4 规则 4（核心机制无业务含义） | 存储层只按显式字段路径提取热列与顶层内容哈希，不解释模型消息组装、工具执行或业务状态机 |
| §4 规则 5（原子批次） | 不变：事件行、热列、顶层内容行、成员索引与快照锚点在同一 SQLite 事务内原子提交；FTS 延后刷入经水位表与查询尾部放行保持对外一致 |
| §4 规则 6（模型上下文入口） | 不变：读取还原出逐字段相等的原始事件，模型上下文路径不受影响 |
| §4 规则 7（只经公开事件与服务交互） | 存储层不读取任何插件的内部状态 |
| §4 规则 8（基础设施不变） | 基础设施（Timeline、Dispatcher、事件信封、装配、Session/分支门面、`TimelineStore` 端口、`QuerySpec`）零改动；需求完全源于存储自身的体积/读写成本并在存储层内闭环 |
| §4 规则 9（只存决策事实） | 不新增任何 Timeline 事件 |
| §7.2 所有者评审检查 | 跨插件调用仍落于既有操作；不交出连接/资源句柄；无转发门面或仅 Rust 公开面；无调用方业务概念渗入存储接口；一次格式步只对应一套确定 schema |
| ADR 002 D1（作用域随状态） | 进程作用域（存储连接池、文件锁与持久化库属进程级资源） |
| ADR 002 D2（无接线模块） | 不新增模块或插件 |
| ADR 002 D3（依赖随作用域） | 不新增跨作用域依赖 |
| ADR 002 D4（配置分离） | 不引入业务配置或 loader 行配置 |
| ADR 002 D5（合同语言中立） | 对外公开合同与服务面无变化；存储布局与迁移规则用语言中立数据结构描述 |

---

## 11. Requirements raised to mechanism owners

**无（None）。** 在已确认保留 `TextCandidate` 公开超集合同的前提下（§6.3），全部热列、二进制标识、顶层大对象内容寻址、统一可达性、列头检查点锚点与水位驱动 FTS 均在 App Server 原生 SQLite 存储所有者内闭环，无需向 `dim-agent-runtime` 或其他业务 Capability 所有者提出机制需求。

---

## 12. 验收、文档变更与待评审问题

### 12.1 验收清单（全部在一次性 v58+ 库、默认 SQLite 耐久设置下执行）

行为校验归入既有流程测试（`storage_flow*`、`storage_session_flow`、`transport_flow/*`、`dim-agent-capabilities/tests/context_flow/*`、`recall_flow`、`postgres_import`、`timeline_acceptance`）；体积与耗时实测随实现 PR 报告，不写成 CI 硬阈值：

1. **逐字段无损往返**：基于 `#2499` 适配到 `main` 的语料，覆盖普通事件、合并输出行跨轮追加、原子批次、v58 新增事件与字段（`step/provider-tool`、`step/source`、`input/message.web_search`、`ModelContentData.response_output`、`Message.response_output`）、`before` trace drafts、规范 UUID（v4/v7）、非规范 UUID 拼写以及历史非 UUID ID（`event-1`、`event-{seq}`）与引用。
2. **统一可达性与空间回收闭环**：执行“迁移/写入 → `vacuum` → `fork` → 删源 Session → 按任意 `through` 回读目标 Session”逐字段一致；同时验证先删目标 Session 后源 Session 完整可读，且 `assert_held` 与全量解码通过；验证损坏或缺失内容行（含 `'capability-snapshot'`、`'response-output'`）被 `read` 与 `vacuum` 明确拒绝。
3. **检查点真实命中（F3）**：保存恢复快照后验证 `latest_snapshot` 通过列头命中，并显式断言恢复路径实际采用了目标快照序号（例如篡改 `resume` 之前的旧事件正文确认未被读取），没有静默退化为全量重放。
4. **查询语料跨后端一致性与 9 索引核验**：同一份查询语料在 SQLite 新格式、`MemoryTimelineStore` 与 PostgreSQL（本地 Docker）上结果、排序、分组、分页游标与相关 `EXISTS`/`NOT EXISTS`（含跨页与未落盘尾部、`members.rs:382` 分支中断查询与 `Present(data.user)` 查询）完全一致；验证全部 8 个替换后的热列查询 `EXPLAIN QUERY PLAN` 均走目标列索引且 `FULLSCAN_STEP = 0`，并验证模型 2 库 `sqlite_master` 中不再存在任何旧的 9 个 JSON 表达式索引（含退役的 `timeline_tool_use_starts`）。
5. **FTS 召回、水位边界、分区完备性与崩溃恢复**：
   - 验证按 output 建 doc、水位驱动延后写与 `COALESCE(indexed_through, 0)` 兜底：覆盖**新建分支首次刷新前**、**模型 2 迁移含未闭合流式尾部的分支（`W_closed < head`）首次刷新前**、**fork 分支首次刷新前**、缺水位行容错、跨 delta/输出词、FTS 尚未刷新前崩溃重启后的查询召回与后台补建、UUID/哈希/短词与 JSON 键名查询；
   - **分区完备性对照 `MemoryTimelineStore`**：构造同一 `request_id` 的多条可见 `step/text`（含一条位于 `<= W_eff`、另一条位于未索引尾部 `> W_eff`，且查询词仅出现在后一条或横跨两条的场景），分别在**首次刷新/输出闭合前**与**闭合刷新后**将 SQLite 返回的完整 `TextCandidate` 候选集与 `MemoryTimelineStore` 逐条比对，验证所有合格分区成员无一遗漏；
   - 验证两阶段删除（Phase 1 `drop_visible_rows` 删 `timeline_branches` 后中断 → 重入 Phase 2 `drop_timeline_rows`）可清净 `timeline_text_watermarks` / `timeline_text` / `timeline_text_fts`，且水位表在中断中间态下不引入任何新增 `PRAGMA foreign_key_check` 违规；
   - 对 5 处非 narrative 调用点（`timeline_tree` ×3、`collaboration` ×1、`dim-goal` ×1）在长历史下分别报告命中与未命中的读取字节。
6. **迁移、准入、备份与导入**：
   - 模型 2 离线迁移：从一次性 v58+ 真实形态样本库迁移，覆盖中途中断重试、校验失败回滚保留原库、迁移后旧 daemon 拒读并写 `.startup` 诊断、备份与在隔离 home 恢复、只读导出，以及 `--import-postgres` 指纹与双向 `EXCEPT ALL` 一致性。
7. **同口径性能与体积对比**：在相同一次性 v58+ 负载与默认耐久设置下，对比实现前后的 `dbstat`（表/索引/内容/全文分项）、`timeline_acceptance rounds`（WAL 字节、每轮脏页、提交延迟）、`read-load`、`property_query_cost` 与 `restore_cost`，为后续评估 `#2404` 提供干净的“仅去重”基线。

### 12.2 随本文与随实现更新的文档

- **随本设计 PR**：在 [文档索引](../../INDEX.md) 增加本页导航链接；不修改任何已接受的 ADR。
- **随实现 PR**：
  - [native-storage-format.md](native-storage-format.md)：登记在实际父提交上分配的新格式版本号、精确 DDL、准入步骤、迁移契约，并清理已退役的 `timeline_tool_use_starts` 条目；
  - [timeline-storage.md](../../architecture/rust-agent/timeline-storage.md) §2、§4：更新新增顶层内容种类、列头检查点锚点与水位驱动 FTS 的实现说明；
  - [timeline-property-query.md](../timeline-property-query.md) §6C：同步按输出单元建 doc、水位表与分区完备兜底的 FTS 说明；
  - [session-deletion-and-fork.md](session-deletion-and-fork.md)：同步统一内容可达性闭包覆盖的新增顶层内容种类；
  - [timeline-state-read-indexes.md](timeline-state-read-indexes.md) / [timeline-identity-reads.md](timeline-identity-reads.md)：同步 JSON 表达式索引转为热列索引后的读取路径。

### 12.3 待维护者确认的问题

（注：双后端物理格式独立演进与 `TextCandidate` 维持公开超集合同已在 [#2400 评论](https://github.com/arcships/dim/issues/2400#issuecomment-7462046726) 确认，不再重复列为待决项。）

1. **格式步拆分（§8.2）**：是否拆为两步——先交付**模型 1（纯增量零重写：`'capability-snapshot'`/`'response-output'` 去重 + 统一可达性 + F3 检查点列校验准备，不改 FTS）**，再交付**模型 2（离线写新库迁移：全部 8 个热列替换 + 移除全部 9 个 JSON 表达式索引 + 16B UUID / 32B 哈希 + 完整按 output 与紧凑键的 FTS 重组）**；还是合并为一次模型 2 离线迁移以减少用户升级次数？
2. **整数代理键（§9）**：若采用模型 2 离线重写，是否仍不引入 `sessions(sid)` / `branches(bid)` / `kinds(kind#)` 整数代理键（保持 15+ 张业务表的 `TEXT` 外键简洁），待二进制 UUID/哈希 + 热列落地后视剩余体积再定？
3. **关联列紧凑编码（§4.2）**：`request_id`/`turn_id`/`input_id`/`submission_id` 列采用 1 字节标签编码（`0x01 || 16B UUID` / `0x00 || raw UTF-8`）还是直接存原样 UTF-8 `BLOB`（更简单，但索引宽约 20 B）？
4. **`CANDIDATE_KINDS` 扩展（§5.2）**：确认统一可达性落地后，是否允许 `reclaim::obsolete_content` 回收不可达的 `'tools'`、`'system'`、`'capability-snapshot'`、`'response-output'`。
