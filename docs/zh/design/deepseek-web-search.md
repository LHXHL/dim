# 官方 DeepSeek Responses 路由上的 provider web search

范围：进程、Session 与 branch。Issue：#1835。交付状态只写在 issue 里。

## 1. 用途与边界

DeepChat 经 App Server 接入 Dim，需要一个只作用于单条消息、不改变 Session 的搜索开关。在官方 DeepSeek Responses 端点（`https://api.deepseek.com/responses`）与 `deepseek-flash` 上，由 provider 自己执行 `deepseek_web_search`，把搜索调用、结果和 URL 引用作为模型输出流式发出；Dim 不执行这些调用、不发起审批，只保存 provider 的回放记录，并在同一端点、同一模型的下一次请求里原样交回，重开 Session 后的追问因此发送同一记录而不再搜索；搜索片段是否进入后续模型上下文取决于上游端点，实际只保留回答正文。

路由刻意只此一种组合。内置 DeepSeek Chat 连接、其他 Responses 端点、代理 base URL 上同名模型、覆盖了 `Host` 头的连接都保持原样。`aimux-providers = "=0.7.0"` 已实现线上契约；本功能是它的 Dim 侧。

所有者：Provider（路由与目录能力）、aimux 适配层（请求与流转换）、Loop（回合开关）、ModelProvider/Output（模型输出事实）、App Server（客户端投影）、SQLite/PostgreSQL 存储（格式标记）。

## 2. 路由与能力

`dim-agent-types` 的 `deepseek_responses_base_url(protocol, base_url, model_id, has_host_header)` 是唯一判定：`OpenaiResponses`、规范化端点恰为 `https://api.deepseek.com/responses`（去掉尾部 `/` 与一个尾部 `/responses`，忽略 query）、`deepseek-flash`、无 `Host` 头；返回 Open Responses 模型追加 `/responses` 的 base URL。

- aimux 适配层据此构造 `create_open_responses("deepseek", base)`，其 `providerOptions` 命名空间因此是 `deepseek`；其他 `OpenaiResponses` 连接继续用 OpenAI 专用 Responses provider。
- Provider 目录在服务静态记录时由同一判定派生 `providerWebSearch`（`CatalogCapabilities` 与 `ModelCapabilities`，默认 false 省略）。它是路由事实，不是可编辑能力，也不写入 provider 记录，所以 base URL 改变时它随之变化。由 Provider 目录选中的模型，其采用的 `ModelCapabilitySnapshot` 经 `context/configured` 带给客户端；configured 模型文件（`--model-config`）的快照不带这个字段，`session.submit.webSearch` 照样可用。

## 3. 单轮开关

`session.submit` 新增可选 `webSearch`；daemon 在 `HelloResult.features` 宣告 `session.submit.webSearch`，客户端见到才发送。输入以 `InputMessageData.web_search` 持久化（与该结构其余字段一样用 snake_case）。

Loop 拥有一个回合的值：声明了值的输入替换回合值，供下一次请求使用；未声明则保留。`steerSequence` 替换携带排队原输入声明的 `web_search`；显式 `steer` 替换只携带内容，因此沿用回合当前值。于是回合的首次请求、每个本地工具续轮请求、替换被 steer 请求的下一次请求都带当前值；`turn/end` 结束它，下一回合从自己的输入重新开始（缺省即关闭）。该值写入 `ModelRequest.metadata.webSearch`，`context/prepare`/`model/call` 因而记录每次请求实际用了什么。

请求边界读取该字段。非官方路由上的 `true` 在发出任何请求前以 `invalid_request` 失败；官方路由上的 `true` 写入 `providerOptions.deepseek.deepseekWebSearch: true`，缺省或 `false` 不声明。与 legacy `web_search` provider tool 同传时由锁定的 provider 在发出前拒绝；Dim 从不发送 provider tool。

官方路由的请求在回合没有 function 工具时省略 `tool_choice`，使 provider 声明的 `deepseek_web_search` 保持可选；带 function 工具的请求维持 `auto`。DeepSeek 的 Responses API 在 `tool_choice: none` 下关闭全部工具，且不允许在 `tool_choice` 里点名 web 工具。

## 4. 模型输出

两个 v3+ 产品事件，都不进上下文读取开关，也不属于 open tool 状态：

| 事件 | 数据 | 含义 |
| --- | --- | --- |
| `step/provider-tool` | `turn_id`、`request_id`、`call: {callId, name, input, output, isError}` | 一次 provider 执行的调用及 provider 报告的结果 |
| `step/source` | `turn_id`、`request_id`、`source: {id, url, title?, providerMetadata?}` | 一条引用；`providerMetadata` 保留 provider 的位置数据（DeepSeek 给 Unicode 码点偏移） |

aimux 适配层只在官方路由接受 provider 执行的调用、结果与 URL 引用，把调用与结果配对后产出 `ModelChunk::ProviderTool` / `ModelChunk::Source`；其他协议保持原有拒绝。`Output` 按流顺序写入事件；provider 执行的调用永远不会成为 `MessagePart::ToolUse`，本地执行器和审批因此从不被调用。只带 URL 引用的回复正常结束并带出该引用；只有引用或只有搜索的回复不算空回复。

## 5. 回放记录

终态 `Finish.provider_metadata.deepseek.responseOutput` 的值 `{modelId, endpoint, items}` 即 `ProviderResponseOutput`。适配层按紧凑 UTF-8 JSON（`serde_json::to_vec`）计量，超过 4 × 1024 × 1024 字节时以 `RequestTooLarge` 使请求失败，记录绝不截断。每个完成的官方路由回合都把它写入 `step/model-content.response_output` 与折叠后的助手 `Message.response_output`，包括关闭搜索的回合（其终态 `items` 可以是 `[]`）。

后续请求只有在官方路由上、且记录端点与模型 id 都命中时才把它作为助手消息的 `providerOptions.deepseek.responseOutput` 交回：请求要到达官方 DeepSeek Responses 端点，记录要写该端点与请求的模型 id。其他协议、端点、代理或覆盖 `Host` 的连接都静默省略，回退普通内容块。`fork` 复制事件；压缩只回放 `retain_from` 及之后保留的消息，记录跟随所属消息。

路由事实就是连接已经写到的那一份。带临时连接的请求（startup 直连或 scoped route）读这份来源——它的协议、base URL 与头名，也正是连接解析器重建发送连接所用的同一份；Provider 目录请求读采用的快照里的 `providerWebSearch`，它由记录的路由、base URL 与生效的连接头（包括名为 `Host` 的凭据头）派生；configured 模型文件读其条目的协议、base URL 与头，适配层正是据此解析连接。因此计量与发送对同一连接给出同一结论，名为 `Host` 的凭据头对两边都不算官方路由。Provider 目录选择在内部元数据（`providerWebSearch`）里记录它采用时的路由事实：采用之后有编辑改动了记录的路由事实（base URL、头或凭据头），该会话的请求在解析时以既有的路由变更错误拒绝，直到重新选择模型；上下文模型在构造窗口事实之前对同一请求应用同一采纳校验，因此漂移的记录在计量上下文预算或启动 auto-compaction 之前就被拒绝。不改变路由事实的编辑照常解析。这个事实出现之前保存的选择没有 `providerWebSearch`，按记录当前的路由放行：路由未变的普通回合照常解析，上下文模型与发送连接读同一份当前路由；重新选择模型时写入这个事实，之后改路由仍被拒绝。

消息带记录时，只有该请求确实会交回记录（与上面的投影同一资格）才按普通内容字节与记录紧凑 JSON 字节中较大的一个计量；不回放记录的请求只计普通内容。官方路由上记录接近 4 MiB 上限，或声明的上下文窗口很小时，输入预算可能被耗尽；auto-compaction 无法缩减承载记录的保留消息（它不会把记录降级成普通正文），回合会失败。换模型或端点不会回放该记录，也不会为它计量；关搜索不会省略它。

会话报告的用量与下一轮请求的预算读同一份累计。普通正文与回放字节分开累计：累计值保存消息正文，另一个数保存这段历史在官方路由上会交回的记录字节。每次读取只在当前解析出的路由确实交回记录时才把后者计入，因此报告的用量与下一轮预算是当前路由的计数，不重读历史、不替换已保存的 epoch。换模型或连接离开官方路由时记录字节不再计入；重新选择官方路由后重新计入。

## 6. 客户端兼容

唯一的投影成员变化在 `input/message`。连接在协议 v3 及以上、且 `Hello.features` 声明了 `session.submit.webSearch` 时才收到 `web_search`；`session.submit` 与 `session.input_lookup` 的收据与订阅、历史使用同一视图，因此同一门控也适用于收据。老客户端严格解码器因而能接受每个输入事件，包括对新客户端写入的输入按同一 `submissionId` 重提或 lookup。v1 保持冻结的 `{text, mode}` 形状，v1 的 `context/prepare`/`model/call` 投影像其他 provider 续接数据一样去掉 `response_output`。

两个新 step 事件进入 `V3_EVENT_KINDS`；v2 及更早收不到，仓内客户端把它们解成 `EventContent::Other`。v1 事件集合排除它们。

## 7. 存储

SQLite `57→58`、PostgreSQL `1→2`，只升标记：不改表、不改列、不搬数据。v57 的 daemon 解不出两个新事件种类和可选字段，而启动不解码已存事件，所以标记让它在打开时干净拒绝。PostgreSQL 准入事务重写标记并保留 `store_id` 与每一行。导出信封仍为 v1，头部报告 `store_format: 58`。

## 8. 不改的部分

`aimux-providers` 及其锁、导出版本、其他 provider 的请求、流与拒绝行为。

## 9. 验证

仅用 fixture（不用 key、不调真实模型）：

- aimux 适配层 fixture 用脚本化 fetch 打官方 URL：首轮声明 `{"type":"deepseek_web_search"}` 并产出 provider tool、引用（非 ASCII 偏移完整）与回放记录；重开后关搜索追问不声明工具、按原序回放 items（含 `kind`、`signature`）。另有 fixture 钉住非官方路由的发出前拒绝、与锁定 crate 的 legacy tool 冲突、以及 4 MiB 拒绝。
- App Server 流程：四种邻接路由的能力发现；声明与未声明连接在 submit 重提、lookup、实时订阅与历史各入口的表现；v3+ 事件可见性；开关经过首次请求、本地工具续轮、steer 与下一回合；`step/model-content` 落点与空终态数组；本地工具执行与审批均为 0。
- 压缩投影测试只在保留消息上保留记录；存储测试原地升级 v57、fork 并导出记录；PostgreSQL 测试在一次性数据库上升级 v1 库。

## 10. 规则核对

- Capability 与所有者：Provider 拥有路由事实与目录能力；aimux 适配层是模型边界；Loop 拥有回合开关；ModelProvider/Output 拥有两个输出事实与模型内容；SessionBroadcast 与 App Server 拥有投影；存储拥有格式标记。每个部件都在拥有其状态的范围内（目录与 provider 适配层在进程、Loop 与历史在 Session、事件在 branch）。
- Timeline：开关与 provider 输出事实写在被使用的地方（`model/call`、`step/provider-tool`、`step/source`、`step/model-content`）；消费者读取 Timeline。回放记录是从 `step/model-content` 折叠出的消息属性，不是旁路。
- 重建：回合开关由持久化输入与请求推导；记录由持久化事件推导。Timeline 之外没有新的持久状态。
- 兼容：唯一协商是 hello feature；唯一不兼容的持久化变化是存储标记，按格式决定规则处理。
- §4 规则 8：没有新的机制需求；线上语义是锁定的 `aimux-providers` 0.7.0 契约。
