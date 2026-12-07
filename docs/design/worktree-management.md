# 托管 Worktree

Scope: Process 作用域的 worktree 根、创建、列出与清理，以及创建时写入的 Session 使用关联。
Related issue: [#1451](https://github.com/arcships/dim/issues/1451)。
Rules: [设计规则](../architecture/rust-agent/principles.md)、[ADR 002](../adr/002-plugin-scope.md)、
[Management methods](appserver/management-methods.md)。
外部 worktree 的识别与权限继承见 [Worktree access](worktree-access.md)。

## 数据面

`managedWorktrees` 提供四个操作：`create`、`list`、`pruneSelection`、`remove`。`create` 接收请求和
回调 `start(worktree)`：ManagedWorktrees 登记路径、建 worktree，再调用 `start`；`start` 创建 Session
并读取后续检查，返回 `{result, discard?}`。Session 归回调：回调失败时必须先删除自己建的 Session；调用方离开时，
owner 先等待回调的 `discard`，再经 `removeWorktree` 撤回目录和分支。ManagedWorktrees 不删除 Session。
插件断线时 `discard` 调不通，owner 记日志后继续撤回；撤回遇到 worktree 仍被 Session 使用就停下、释放路径登记，
Session、checkout 和分支都留下。`create` 的等待属于调用方：等待方离开会取消创建；回调返回后其结果被丢弃，
owner 仍按上述规则撤回 Git。目录删除失败保留记录供重试；分支删除失败只记日志，不记录也不重试。
`remove` 运行到终态，不因等待方离开而中途取消。

## 1. 范围与非目标

Dim 自己创建的 worktree 只落在一个根下：

```text
$DIMCODE_HOME/worktrees/<task-id>/<repo-name>
```

创建、列出、删除和清理归 Process 作用域的 ManagedWorktrees 部件；Session 与目录的使用关联仍归
SessionStore，仓储操作通过其 [`store` 数据接口](resource-faces.md#52-session-rows) 调用。`$DIMCODE_HOME` 是 daemon 服务的产品 home，客户端不拼 `~/.dimcode`，也不按仓库位置猜路径。

非目标：识别或接管外部 `git worktree add` 创建的目录（见 worktree-access.md）；自动删除、后台清理或
保留周期；在新 worktree 里安装依赖；会话进行中切换工作区；跨机器共享 home。第一版一次创建只建一个
仓库（一个 Session 一个 worktree）；同一任务的其他仓库是新的 Session 与新的 `<task-id>`，布局已按仓库
分层，将来放开不需要迁移。

## 2. 命名与路径

| 项 | 规则 |
| --- | --- |
| `<task-id>` | ManagedWorktrees 创建时分配的 6 位小写 base32，在根下唯一。不是 Session id，不由标题或分支名派生：创建先于 Session，标题也尚不存在。 |
| `<repo-name>` | 源仓库工作树根目录的 basename，让 `git worktree list` 和目录浏览可读；同一 `<task-id>` 下只有一个仓库。 |
| 路径 | 规范绝对路径、UTF-8、无相对组件；管理根必须落在 `$DIMCODE_HOME/worktrees` 内，否则拒绝。 |
| base | 默认是源工作区的 `HEAD`；请求可指定其他 commit 或引用。 |
| branch | 默认 `dim/<task-id>`；`branch` 指定时按“新建”处理，已存在即报 `worktree_branch_exists`，不附着到既有分支。本部件不推送分支。 |

`list` 用关联到的 Session id 说明归属，不从目录名推断任务内容；路径本身不需要 slug。

## 3. 创建

入口是 `session.create` 与非交互创建 `sessions.launch`：`cwd` 仍是源工作区，两者接受可选
`worktree: { base?: string, branch?: string }`。该成员存在时必须是对象（包括空对象）；`null`、数组、
非字符串的 base/branch 与未知字段在输入边界拒绝，不开始 Git 创建。回复在可选 `worktree` 对象内给出 `taskId`、`root`
（管理根）、`cwd`（Session 工作区）、`repository`、`base`、`branch` 与 `sourceCwd`（源工作区的规范目录，§4.1）；
未请求时不返回该对象。
成员分别由 `hello.features` 的 `session.create.worktree` 与 `sessions.launch.worktree` 宣告，
两者都要求产品 home 与原生存储。客户端只在 daemon 宣告时发送；旧 daemon 不会收到该成员。
两个入口共用下列创建、关联与失败清除路径。`sessions.launch` 在已接管的自持创建任务内才开始
Git 创建；调用方停止等待不会撤回该任务，Session 与 worktree 一起完成或清除。

1. 校验源工作区是 Git 工作树且不是 bare 仓库，解析仓库根、base 和源工作区相对仓库根的映射前缀；
   映射路径必须留在新根内。
2. ManagedWorktrees 分配 `<task-id>` 并执行 `git worktree add -b <branch> <root> <base>`。`base` 先经
   `git rev-parse --verify` 解析为 commit，`branch` 由 `-b` 消费且只新建，因此以 `-` 开头的值不会变成
   Git 选项；默认分支或目标路径已存在、或目标路径与 ManagedWorktrees 已登记的其他创建/删除路径重叠时
   换一个 `<task-id>` 重试（最多三次）。选中的目录在 ManagedWorktrees 自己的路径表里登记为“正在创建”，
   由创建任务持有，直到回调成功或失败清除结束（见 §5）。显式 `branch` 冲突直接返回
   `worktree_branch_exists`，不重试。add 失败只删除本次创建的空任务目录：路径与分支可能是并发赢家创建的，
   本调用不碰它们。
3. ManagedWorktrees 以根下的映射子树调用回调 `start` 的 worktree 回复；回调创建 Session，并以这个子树作为
   `cwd`（源工作区就是仓库根时即根本身），使 [worktree-access §2.2](worktree-access.md#22-仓库身份与目录范围)
   的范围映射成为实际工作区。映射前缀逐组件拒绝符号链接，解析后的路径必须仍在根内。目录记录与使用关联由
   SessionStore 在新 Session 的同一事务里写入，记录的 subtree 等于这个 cwd；这一步失败即视为 Session 未创建，
   回调必须先删除已经创建的 Session 再把失败返回给 ManagedWorktrees。
4. 第 2 步之后的任何失败，ManagedWorktrees 用未取消的清理路径调用 `removeWorktree` 删除本次创建的目录与分支；
   它在 ownership 排他区内重查关联与根/子树下的 Session cwd，放锁后完成 Git 撤回，删除成功后才删目录记录。
   其他 Session 已使用该根或子树、Git 拒绝删除或目录写入他人内容时保留它们（不带 `-f`）；没有目录记录的残留由
   `list` 列为未登记，入口始终返回原错误。

创建成功后不写 Timeline 事件：worktree 是进程级事实，不是分支状态。映射子树进入本 Session 的工作区范围，
根的其余部分按 worktree-access §2.2 仍需审批；文件工具与显式 `exec` cwd 不再对映射子树逐文件审批
（[§5](worktree-access.md#5-文件工具与进程隔离)）。

## 4. 记录

- 持久事实只有现有的两类记录：`worktree_directories`（repository, root）与 `session_worktrees`
  （session_id, repository, root, subtree）。不新增表、标记文件或第二份索引；Git 是 worktree 实况，
  记录只是候选。
- 目录记录带最后使用时间，由关联的写入和解除写入（创建 Session 与删除 Session 都经过它）；没有值的旧行
  或外部记录视为未知，`--older-than` 不选未知项，`--keep N` 把未知项当作最旧。列变更遵守
  native-storage-format.md，由存储所有者决定。
- 通过识别写入、但根不在管理根下的目录记录不进入 `list`，也永不列为删除候选；管理根内的记录一律按托管候选处理。
- Session 删除解除它的使用关联，目录记录保留；目录记录只在 Git 删除成功、或根已被核验缺失的记录清理
  之后删除，失败先保留供重试。
- 一个 Session 只有一个托管 worktree；同一 Session 的第二个工作区属于 §1 排除的会话中切换。

### 4.1 来源工作区（`sourceCwd`）

创建入口在建立 worktree 前就把源工作区解析为规范路径：`cwd` 在输入边界规范化（符号链接被解析），
`git rev-parse --show-toplevel` 给出源工作树根，二者的差是启动子目录。ManagedWorktrees 把这个规范源目录
（工作树根接上该子目录）交给 Session 创建，SessionStore 在写入 Session 的同一事务里把它写进关联的
`source_cwd` 列。记录的是规范目录，不是启动写法：符号链接、相对路径与别名在入口已经不存在。

读侧只报告记录的值，不从 `repository` 推导。持久化的 Git 公共目录不能区分“工作树自己的 `.git`”与
“独立 Git 目录恰好也命名为 `.git`”：`git init --separate-git-dir=/backup/proj/.git /work/proj` 的公共目录是
`/backup/proj/.git`，按它的父目录推导会把 `/backup/proj` 当成源工作区。创建时判断没有这个问题，它知道源
工作树根，所以 `sourceCwd` 是创建事实，不是读取侧的猜测。普通、子目录、符号链接、linked worktree 与独立
Git 目录的源工作区都报告真实路径。

`source_cwd` 只由托管创建写入；按需识别写入的关联记录被识别目录里的映射前缀，不记录源目录。四类读取
因此共用同一个值：

| 读取 | 来源 |
| --- | --- |
| `session.create` / `sessions.launch` 的 `worktree` 对象 | 本次创建记录的源目录，总是出现 |
| `worktree.list` 行 | 该行自己的 repository 与 root 下、带 `source_cwd` 的创建关联；多个时取 session id 最小的 |
| `session.catalog` / `session.summaries` 行 | 该 Session 在托管根下带 `source_cwd` 的创建关联 |

字段不出现即表示该读取没有可命名的来源工作区：

| 情形 | 读取 |
| --- | --- |
| 关联写在 v55 之前，没有记录源目录；升级不回填，因为它不可恢复 | 后三类 |
| 目录没有关联的 Session（创建它的 Session 已删除），或只有按需识别写入的关联 | `worktree.list` 行 |
| Session 没有托管根下的创建关联（不是在托管 worktree 里创建的） | 目录行 |
| 托管根不可用或读取失败 | 目录行（`session.catalog`、`session.summaries`）省略字段，其余行照常返回；`worktree.list` 本身需要管理根，读取失败即报错 |

`worktree.list` 行按自己的 repository 与 root 匹配创建关联：同一路径被另一个仓库复用时，那个仓库的行不会
继承第一个仓库的源目录；只经识别写入的关联没有 `source_cwd`，也不会被当成创建。`sourceCwd` 是可选回复
字段：旧客户端忽略它，因此不需要新的 `hello.features` 条目；旧守护进程不返回它。列的格式由
[native storage format](appserver/native-storage-format.md#v55托管-worktree-的来源工作区) 决定。

## 5. 列出、删除与清理

三个操作都是 host 管理方法，注册在 `managementMethods` 的 `worktree` 命名空间：它们是用户命令，不是
agent 工具，不经过 Permission 批准，也从不服务给配对设备的连接（[ADR 002](../adr/002-plugin-scope.md)、
[management methods](appserver/management-methods.md)）。拒绝以类型化错误返回代号与阻塞方（Session id 或
路径），`list` 预先给出同一原因，客户端只展示，不自行判断。

- **list**：读 Git 的 `rev-parse` 与 `status --porcelain --ignored` 和 SessionStore 的目录记录、使用关联，join 后给出
  task-id、仓库、根、分支与 HEAD、所属 Session、最后使用时间、脏/未跟踪计数与来源工作区（§4.1；没有关联的 Session 时不出现），以及目录缺失、Git 已不登记、
  无法检查（unknown）或未登记。根下既无记录也无 Git 登记的目录列为未登记；管理根外的目录记录不进入本列表，也永不列为删除候选。
  `$DIMCODE_HOME/worktrees` 保留给托管 worktree：手工在其中创建的 worktree 同样按托管处理，不另设来源标记。
  记录的根必须是规范路径下的普通目录；任务目录被换成符号链接时按 `worktree_in_use` 拒绝，删除前再核验一次。
- **remove**：删除单个已登记的托管 worktree。仍有关联（任何 Session）、任何 Session 的 cwd 在根下、有未提交
  或未跟踪内容时拒绝；要清理仍有关联的工作树，先删除对应 Session。`--force` 只覆盖内容检查，也只有此时
  Git 才收到 `--force`，所以内容在检查后出现时 Git 自己会拒绝。删除走 `git worktree remove`，与记录删除在
  同一次存储操作里完成，分支保留，已提交内容不随目录消失。根已核验缺失，或存在但 Git 已不再登记时，只删
  记录并 `git worktree prune`；后者在目录非空时需要 `--force`。未登记目录按 task-id 显式删除，要求内容干净、
  目录记录中没有根在其下的条目、没有 Session 的 cwd 在根下且要删除的整棵树不含 `.git` 条目（目录、gitdir 文件或
  符号链接，含悬空链接）；非 Unix 平台上不带 `--force` 的未登记删除以 `worktree_in_use` 拒绝并要求 `--force`；
  带 `.git` 的残留由用户用 `git worktree remove` 处理，错误信息给出路径。
  记录只有 repository 与 root，同一路径被手工重建的 worktree 视为同一条记录，这是已知限制。
- **prune**：候选只包括根在 `$DIMCODE_HOME/worktrees` 下、没有剩余使用关联的目录记录，再按最后使用时间
  应用 `--older-than` 或 `--keep`；未知时间按 §4 处理，仍有关联、Session 的 cwd 在根下、无法检查、Git 已不再登记（除显式
  `--force`）或未登记的目录一律不选。删除前逐项复核 Git 登记、根未变与内容干净，先预览再按确认删除；apply
  携带预览的 task id，只删除用户看到的集合，单个候选失败时保留其记录并继续其余候选。保留项逐条给出原因。
  选择语义与交互沿用 [session cleanup](cli-commands.md#session-deletion-and-cleanup)，不新增第二套。
- **排斥**：删除分两步。已登记的 remove 与 prune 先在 ManagedWorktrees 的路径表里登记“正在删除”，再经由
  SessionStore 的 `store.removeWorktree` 操作：它在会话存储所有权锁内复核关联与存储中的 Session cwd；未登记的 remove
  同样先登记，再经由 `store.removeUnregisteredDirectory`：它在同一把锁内复核目录记录中没有根在该目录或其下的条目、
  存储中没有 Session 的 cwd 在该目录或其下。两个操作随后把要删的规范化路径登记进 store 内存的“正在删除”集合，放锁。调用方传入的删除步骤（`git worktree remove`、`cleanup_unregistered_root`、未登记目录
  的检查与递归删除）在本次请求自己的任务里前台完成，失败照样返回给调用方，记录只在删除成功后删除。删除结束时同一个任务把路径
  移出集合；外层请求被取消也不会提前移出，集合只在内存里，进程崩溃后半删的目录仍可按 task id 再删一次。
- **正在删除**：集合只拦与登记路径相同、在其上或在其下的操作：`session.create` 与 `sessions.launch` 的 cwd、
  `store.forkSession` 配置里的 cwd、`associate_worktree` 的根、同一路径的再次删除，以及同一目录的记录删除
  （`store.removeWorktreeDirectory`）都被拒绝（`worktree.remove` 报 `worktree_in_use`）。父路径方向也拒绝，
  因为它的内容正在被删（例如任务目录下的仓库），这期间不在其上新建 Session。删除结束后被删的目录自然通不过创建
  与关联的目录检查。不相关路径的创建、分叉、删除与关联不再等删除；复核之后也不会出现指向已删根的新 Session 或关联。
  `managedWorktrees.create` 与它自己的路径表比对；如果同时有绕过 ManagedWorktrees 的 store 删除在进行，回调写 Session 会
  以 `in_use` 拒绝，创建随即回滚。
- **正在创建**：`managedWorktrees.create` 选中目录之后、建目录之前，把选中的规范化路径登记进 ManagedWorktrees 自己的
  路径表，与它自己的“正在删除”共用一张表和一把锁。登记由创建自己的任务持有，只随创建结束而释放（回调成功之后，
  或失败清除完成之后）；`remove`、清理和另一条创建都移不掉它。其他创建、`remove` 与失败清除遇到相同、其下或
  其上的登记时以 `worktree_in_use` 拒绝或换一个 `<task-id>`。创建成功时登记在回调返回后释放，同一路径随后可正常删除；
  两条创建撞上同一路径时后一条换一个 `<task-id>`。
- **未登记目录的复核**：由 ManagedWorktrees 提供的删除步骤在删除前用文件系统检查复核目录仍是管理根下的普通目录、
  它的直接子目录仍是管理根内的普通目录，以及删除范围内每个目录都没有 `.git` 条目（目录、gitdir 文件或符号链接，含悬空链接；
  遍历不跟随符号链接，不起 Git 子进程），不满足就拒绝。
- **非 force 的删除**：只删检查记录下来的空直接子目录和任务目录本身，逐个按名字从已打开的目录句柄删除（Unix 的 `unlinkat`）；
  任务目录或子目录在检查后被换成符号链接时删除以 `worktree_in_use` 失败，不会删到管理根外。Windows 没有既能只删空目录、
  又能守住管理根边界的现成原语，所以非 Unix 平台上未登记目录的非 force 删除直接以 `worktree_in_use` 拒绝并提示 `--force`；
  `--force` 用标准库的 `remove_dir_all`，它按目录句柄遍历、不跟随树内的 reparse point。
- **时间上限**：锁只跨越复核与登记，没有慢步骤。删除本身没有时间上限：`git worktree remove` 有 30 秒超时，
  递归删除按目录内容多少决定，这是已知限制。
  可证明的使用只有记录与存储中的 cwd；其余使用不可证明，由预览、确认和 worktree-access §4 的删除授权承担。
- Session 删除和 `session cleanup` 不删除也不报告遗留的 worktree；`worktree list` 是查看它们的唯一入口。

## 6. 影响面

| Owner | 现有机制为何不够 | 需要的合同 | 顺序与失败 |
| --- | --- | --- | --- |
| SessionStore | `associate_worktree` 要求 Session 已存在，不能补写创建期记录；目录记录没有时间；删除目录记录会撞上未级联的关联外键 | 创建 Session 时同一事务写入目录记录、使用关联、源工作区与最后使用时间；关联写入/解除更新时间；按根查询任何存储中 Session 的 cwd；Session 创建、分叉、删除、关联写入与移除共用所有权锁，创建与关联在锁内重新核验 cwd/根；`store.removeWorktree` 与 `store.removeUnregisteredDirectory` 在锁内复核并把正在删除的路径登记到内存集合，放锁后运行调用方传入的删除（前者还在删除成功后删记录），同一路径及其上下路径的创建、关联、分叉与再次删除在删除期间被拒；删除目录记录的类型化操作（含核验缺失/Git 不登记的记录清理）。列变更遵守 native-storage-format.md（v55 记录源工作区） | 创建失败不留记录；删除成功才删记录，失败保留供重试，且不留下删除登记 |
| Agents | 现有 `cwd` 只能指向已存在目录，不能把创建目录和创建 Session 合成一次请求 | `session.create` 与 `sessions.launch` 共用可选 `worktree`、嵌套回复、创建关联与失败清除；launch 保持既有策略上限与非交互语义 | 入口只校验格式与权限；Git、失败清除由 ManagedWorktrees 执行，创建失败时入口调用它清除 |
| App Server 协议 | 客户端各自 `git worktree add` 会重新引入路径分歧；新成员会被旧 daemon 当作未知字段拒绝；客户端只能从 `repository` 去 `.git` 猜源项目 | `hello.features` 宣告 `session.create.worktree` 与 `sessions.launch.worktree`（仅在产品 home 与原生存储都存在时宣告）、`worktree.list`、`worktree.remove`、`worktree.prune`；`cwd` 声明为源工作区；三个操作注册为 `managementMethods` 的 `worktree` 命名空间，不服务配对设备；`sourceCwd`（§4.1）出现在 `worktree.list` 行与创建/启动回复的 `worktree` 对象上，`session.catalog` 与 `session.summaries` 的行也带它 | 客户端只在宣告存在时发送；失败不留半成品，重试创建新的 `<task-id>`；新增字段是可选的回复字段，旧客户端忽略 |
| CLI 与 Desktop | 没有可调用的创建入口，只能让模型跑 Git | 各自的入口与展示（`--worktree`、`dimcode worktree ...`；TUI 的 `/worktree` 面板留待后续），只消费类型化结果与拒绝原因 | 由各自 owner 更新 cli-commands.md 与 clients.md；不拼路径、不读存储、不直接调用 Git |
| ManagedWorktrees（本部件） | 现有 `Worktrees` 只做 Session 内识别，没有 Process 级根与创建/清理 | Process 部件：根与命名、Git 调用、创建与失败清除、list/remove/prune 的选择、复核与锁的编排 | 不持有 Session 或分支状态；只在用户命令或 Session 创建时动作 |

这些需求不改变 Timeline、Dispatcher 与装配；新增的公开内容只有 `store.removeUnregisteredDirectory` 与 `store.worktreeOrigins` 两个门面操作，其余复用已有机制，因此不向基础设施提通用能力。

## 7. 规则检查

| 规则 | 回答 |
| --- | --- |
| §1 部件与作用域 | 一个 Process 部件；目录和记录跨 Session，Session 关联写在 Session 的存储所有者里。App Server 只装配和暴露入口。 |
| §2 作用域关系 | 创建指令来自 Session 入口，执行在 Process 部件；部件不读 Session 内部状态，关联写入与工作区查询经所有者类型化操作。 |
| §3 正交 | 外部 worktree 的识别路径不变；清理只消费现有记录与 Git 事实，不改 Permission、HostPlatform 或 Timeline。 |
| §4.1 指令事件 | 不适用：worktree 生命周期不在 Timeline 上，没有可写的分支状态；创建与删除是进程级类型化操作。 |
| §4.2 交接 | 不适用：没有对象在模块之间交接；目录在创建成功后只由管理方法处置。 |
| §4.3 before 回调 | 不适用：不涉及写入前的草稿变换。 |
| §4.4 核心机制 | 不适用：Timeline、Dispatcher 与门面不带 worktree 业务含义，也不为它加特例。 |
| §4.5 批次 | 不适用：不新增 Timeline 批次；创建事务与记录删除由 SessionStore 自己提交。 |
| §4.6 模型上下文 | 不适用：不向模型上下文加入新事实。 |
| §4.7 公开事件与服务 | 新增的公开内容只有 `managementMethods` 的 `worktree` 命名空间、`hello.features` 条目与 `store.worktreeOrigins` 读操作；§6 说明它们的消费者。 |
| §4.8 基础设施 | 不修改 Timeline、Dispatcher 或装配；`store` 面新增 `removeUnregisteredDirectory` 与 `worktreeOrigins` 操作，复用 SessionStore 已有的记录，属于 SessionStore 自己的合同；`session_worktrees.source_cwd` 的列变更由 native-storage-format.md 的 v55 决定。 |
| §4.9 事实取舍 | 不新增 Timeline 事件；列表、计数、时间与路径是命令结果，不进 Timeline。 |
| ADR 002 | 无接线模块、无第二套容器；管理方法归 Process owner，配对设备不服务；配置不参与装载行。 |
