# 读模型设计：惰性索引 + 按需视图

本页定义会话读模型：列表、详情、分页、SSE、搜索及运行时身份的数据来源。

## 原则

1. **按需建立索引。** 列表读取目录、文件 stamp 和头尾摘要；当前模型、回合与活动时间
   使用独立标量扫描，必要时读取摘要窗口之外的记录，不建立正文消息视图。
2. **每个文件相互独立。** 一个文件在读取期间被追加、重写或删除，只影响它自己
   这一行/这一份视图；永远不存在"整份索引作废"。
3. **只在打开时才解析。** 会话视图（消息投影、LF 检查点、媒体片段）只为被打开
   的会话建立，按需增量续读，进有界 LRU；不为未打开的会话保留任何消息对象。
4. **正文视图有界。** 索引摘要随文件数增长，每个文件保留一条行摘要（几百字节），
   正文仅在 LRU 中保留有限个视图。
5. **没有人为的历史容量上限。** 不以单文件、单记录、记录数、事件数或索引
   大小拒绝读取；实际分配和 I/O 失败仍正常报告。
6. **搜索不重复解析。** 每个主会话的可搜索正文按文件版本持久化在搜索文本
   缓存里（见下文"搜索"）；一次搜索只读缓存、只解析版本变了的会话，
   投影结果不留驻，命中语义与逐文件流式扫描完全一致。
7. **多线程用在读摘要上。** 头/尾读取在有界阻塞线程池上并行；并行不是用来给
   全量解析提速的。

## 组件

| 组件 | 职责 | 输入 | 输出 |
| --- | --- | --- | --- |
| `sessions/index` | 目录遍历、`stat`、并行摘要及标量扫描、按 stamp 缓存、行推导、归属图、`sig`/`built_at` | 配置的原生读根与私有投影根 | `/api/sessions` 行、候选文件表（uid → 路径/来源/stamp/原生 id/归属）、运行时原生目录 |
| `sessions/index/summary` | 各来源的有界摘要：头 96 KiB（Claude 最多 40 条、Codex 最多 120 条）+ 尾 512 KiB | 单个文件 | `RowSummary` |
| `sessions/views` | 单会话视图：经既有 `RecordCache`/`RawIndex`/provider 投影流式解析**这一个**文件，增量续读，重写重建；LRU（条数 + 字节） | 候选文件 + 可选时间线 pin | `ViewSnapshot`（消息、分页、媒体、检查点、原生输入证据） |
| `search` + `search/cache` + `search/service` | 搜索文本缓存（按会话、按文件版本持久化的语义正文）、解析预算、按需构建；未缓存的会话借用已缓存视图或流式投影后丢弃；有界准入与 `partial` | 查询 + 候选表 + 缓存目录 | NDJSON 命中流 |
| `observe`（SSE） | 每会话 `stat` 轮询 + 视图增量扩展；列表 SSE 用索引 `sig` | 索引 + 视图 | 事件流 |
| 运行时 / lifecycle / trash / delivery | 从候选表取原生 id、路径、stamp、归属；发送确认边界与原生尾部来自打开的视图 | 索引、视图 | — |

## 展示计划

DELTA：消息批次与历史页响应在原始 `messages` 之外返回 `presentation`（version 1）。
每个 span 的 start/end 是本批消息下标；active/fold/complete 分别描述活动尾部、
只折叠尾部过程、完整回合三种显示状态。工具结果引用、轮次和摘要在服务端计算；
不会复制消息正文，也不改变原生记录、分页授权或实时检查点。窗口缺口不跨 span 合并。
媒体是否非空参与可见性判断，媒体 URL 仍由原授权流程生成。消息仍从已有字节缓存
输出，展示计划不要求重新序列化整个历史。前端布局和手动展开不进入服务端会话状态。

DELTA（BUG-20261213-155903-d6899b）：Codex 原生 `retained_context.verified_answer`
按落盘顺序投影为同回合的 `answer` 气泡，包含问题及已提交的选项或自由文本，普通对话与
SDK 历史共用此投影。答案参与历史分页、增量读取和正文搜索，并使用原生时间戳。
回归见 [Codex 问答历史](../tests/codex_sdk_questions_browser.py)。

## Agy 原生数据投影

Agy 使用成对的 `SESSIONDOCK_AGY_HOME`（显式原生目录）与
`SESSIONDOCK_AGY_ROOT`（私有可写镜像）接入：只读目录 DB 加完整
`brain/<sid>/.system_generated/logs/transcript_full.jsonl`，生成
`<AGY_ROOT>/cli/<sid>/summary.json`、`messages.jsonl`，复用下游索引、历史分页、
增量、搜索和媒体。持续连接的 `data_version` 负责目录提交，已知 transcript stamp
及每会话原生数据库/WAL stamp 负责正文变化；追加保留前缀，旧记录改写/回退原子重写，相同字节不改 mtime。
DELTA：原生回退截短数据库 `steps`，诊断 transcript 保留后缀并复用步骤编号。私有投影
按现存步骤取最后一条完整记录。两侧都有创建时间时，按原生日志的秒精度核对时间。
数据库确认的同号新用户步骤也划定回退边界，仍在数据库里的后续旧步骤不会重新显示。
原生摘要里尚未更新的 `step_count` 不决定历史边界。
完整目录 DB 暂时缺失保留镜像；目录行尚在但 transcript 缺失则保留上次消息镜像，
摘要标记 `transcript_missing`，历史详情显示暂不可读提示（从未导出时消息文件才
为空）；恢复后重新核对并清除提示。成功读取
目录发现行被删时只清理带本实现标记的私有镜像，不修改 native 文件。

工具调用保留原始 JSON。Agy SQLite 提供可核对的原生工具调用 ID 时，私有镜像附加该 ID，
调用和结果在同一历史窗口内用它配对。缺少身份的结果独立显示；图片使用媒体授权。
原生 parent 经私有镜像进入子代理归属图，明确的运行 status 用于子代理活跃标记；
它不等同于完整回合三态。来源字段和验证边界由 [Agy](agy.md) 维护。

Agy 的原生 `SYSTEM_MESSAGE` 独立显示为带类型标注的系统气泡，保留通知来源、
优先级和时间，不作为工具结果或回复计数。用户外层包裹的附加元数据与设置变更
分别投影为 metadata 与系统气泡；用户正文里的同名 tag 保持原样。每条投影携带
`native_type`，未知类型/不完整包裹保留可见内容，规则详见 [Agy 历史投影](agy.md#历史投影与证据)。

## 读取目录与默认值

[节点配置](../crates/sessiondock/src/config.rs)先读取 Claude、Codex、Grok、OpenCode 和 Agy 的显式根。
这些变量未设置时对应根为空，设为空字符串会报错。OpenCode 和 Agy 还需配对配置数据库或原生目录。
Grok 的旧目录与 [Unified 投影](grok-sdk.md#grok-unified-本地会话)共用配置入口。

以下来源有条件地使用 `HOME`。只有 `HOME` 已设置，并且上述五个根全部未配置或其中至少一个在
`HOME` 下，未设置的变量才采用表中路径。显式非空路径优先，**显式空字符串关闭该来源**。
推导出路径不代表已有记录。已配置但暂缺的会话目录允许稍后出现。

| 变量 | 条件满足时的默认路径 | 读取方式 |
| --- | --- | --- |
| `SESSIONDOCK_KIRO_ROOT` | `$HOME/.kiro/sessions` | [Kiro](kiro.md) 使用原生账号作用域，另需私有投影目录 |
| `SESSIONDOCK_CODEBUDDY_ROOT` | `$HOME/.codebuddy/projects` | [CodeBuddy](codebuddy.md) |
| `SESSIONDOCK_DROID_ROOT` | `$HOME/.factory/sessions` | [Droid](droid-sdk.md) |
| `SESSIONDOCK_OMP_ROOT` | `$HOME/.omp/agent/sessions` | [OMP](omp.md) |

## 列表：索引与摘要

- **候选发现**：Claude `<root>/<project>/<sid>.jsonl` 主会话与 `agent-*.jsonl`
  sidecar；Codex 根下递归的 JSONL；旧版 Grok `<root>/<project>/<sid>/summary.json`
  （+ `chat_history.jsonl`）。目录递归和普通文件链接跟随 `glob`/`rglob`
  语义，不另设目录层数、canonical root 或硬链接数量门槛。
  DELTA：Codex 根的直属 `tmp/` 是临时区，恢复副本不进入候选索引。活动、归档和其他
  历史目录仍按原方式发现；索引中的重复 rollout ID 仍报告冲突。
  已配置的原生读根不存在时，该来源暂为空，不阻断其他来源或服务启动，也不创建目录；
  后续扫描会自动发现重新出现的目录。权限及其他 I/O 错误仍按原有错误语义报告。
  在 Linux 本地文件系统（`ext4`、`btrfs`、`tmpfs`、`xfs`、`ramfs`、`f2fs`、`overlayfs`）
  上，索引对已发现目录建立先挂载后读取的 `inotify` 缓存：未收到目录事件且不存在
  `always_recheck` 条目（符号链接、`nlink > 1` 或非本地挂载）时，过 `CHECK_TTL`
  后的未强制刷新直接复用候选表而不重走全树 `getdents`/`stat`；事件溢出、实例/watch
  耗尽或非 Linux 平台自动回退为按目录遍历。
- **stamp** = `dev/ino/size/mtime_ns`。摘要缓存以 stamp 为键：stamp 未变则
  热刷新只有 `stat`；变了只重读这一个文件。
- **摘要字段投影**：头/尾中的完整 JSONL 行超过 64 KiB 时，结构扫描器完整验证
  JSON、UTF-8、转义和数值，但只构造摘要消费的字段；无关子树不分配 `Value`。
  标题正文、模型、身份/归属、回合与后台状态所需字段保留，重复键仍以后者为准；
  仅含未知字段的 Codex `session_meta.payload` 回退完整值，保持真值语义。
  小记录继续原有快速解码，读取窗口和半行处理不变。sidecar、独立最新模型/回合扫描、
  历史与搜索正文解码不接入这个投影；64 KiB 只是选择解码路径，不是输入限制。
- **摘要读取**：头 96 KiB 内 Claude 最多 40 条、Codex 最多 120 条完整记录，加尾 512 KiB 内的完整记录
  （残行丢弃）；推导 `title`
  （custom-title > 最新 ai-title > 首条用户输入生成；Claude 都没有时为
  `新建 Claude 会话`，Python 回退为文件名前 8 位，DELTA）、`cwd`（头部优先，尾部
  计数兜底）、`branch`、`created`、`updated`（各来源的活动时间）、`size`、`model`、
  Codex `session_meta`/`history_base`、Claude `sessionId`/fork 来源、Grok
  `summary.json` 字段。Grok 的 `size`：会话目录内全部普通
  文件字节之和（递归、不进入链接目录、没有额外深度或条目数门槛），与
  摘要一起按 summary/chat 的 stamp 缓存。头/尾里
  发现的硬错误（`content` 标量、缺 id 等）使该行 `supported:false` 并给出
  `migration_warnings == [原因]`；坏行、重复 `session_meta` 与未知记录类型只计入
  **详情 `meta.migration_warnings`** 的非致命备注（`跳过无效的JSONL 记录 ×N`、
  `跳过重复的Codex session_meta ×N`）：公开列表行（含 `agent_items`）只在
  `supported:false` 时带 `migration_warnings`（前端不消费，
  真实根上它占了列表载荷的一半以上）。
- **Codex 首条输入标题**（DELTA，BUG-20261023-171446-2858bc）：未显式命名时，
  按文件顺序扫描到首条真实用户输入，不受头 96 KiB／120 条或尾窗口限制；沿用注入规则、
  协议消息和图片包裹的过滤规则。只缓存标题和完整行位置；尚无输入时追加续扫，找到后
  不再扫描后续正文，重写、截断及文件替换重建。列表、详情、搜索共用结果。
  原生显式名称保持更高优先级；Bug Report 和 Feature Report 继续使用各自的专用命名
  流程，此回退不调用 rename、不写原生文件，也不覆盖报告标题。
  DELTA（BUG-20261025-054101-4f35bf）：原生线程 ID 不变的已验证历史文件轮换
  共用最早真实用户输入生成的标题，回退到空历史也保留；最初为空文件时，采用后续
  首次出现的真实输入标题。显式名称仍优先，普通副本冲突不据此合并身份。
  列表、详情、搜索及逻辑分支祖先标题使用同一结果，不修改原生名称或历史。
- **Codex 活动时间**（DELTA，BUG-20261020-085512-56b058）：主会话与子代理的
  `updated` 使用最后一条有有效时间戳的对话活动记录：用户／assistant／工具消息、
  已确认的问答、推理、工具调用与结果、回合开始／完成／中断及压缩；没有活动记录时使用创建时间。
  SDK 连接可能追加 `thread_settings_applied`，设置、`turn_context`、用量和其它
  元数据写入以及单纯文件 mtime 变化均不刷新活动时间。它们仍正常更新文件大小、
  游标和模型；真实新活动仍参与排序。列表、详情、搜索和嵌套父行共用此字段。
  与模型／回合标量复用反向冷读及追加扫描，不受摘要头尾窗口限制；重写、替换及
  截断重建，不通过前端冻结行序或修改原生文件掩盖问题。
  [`tests/codex_activity_browser.py`](../tests/codex_activity_browser.py) 验证已运行旧会话
  在节点／Hub 上点击连接后的顺序、子代理、真实活动、搜索、详情及重启冷读。
- **活动通知**：节点／Hub 的 UI 事件将 `updated`、`size` 与列表游标一并发送。
  处理中的会话持续追加时，即使回合状态没有变化，未选中行及子代理也按新活动时间
  更新排序；详情仍按需读取。点击只改变选中项，不补做已通知活动的排序。
  [`tests/ui_events_browser.py`](../tests/ui_events_browser.py) 覆盖无手动刷新的追加、
  未读、活动排序及点击稳定性，同时约束不增加未选中正文或整表请求。
  列表文档与视图版本未变时，UI 事件观察器、列表增量传输（`list_sync`）及运行时拓扑／
  采集目录同步直接复用已准备快照或编码帧，不重复解码与比较整份列表。
- **当前模型**（BUG-20261003-110654-be9964）：Claude 取最近一条有效 assistant
  的 `message.model`，Codex 取最近一条有效 `turn_context.payload.model`。
  主会话跳过 Claude sidechain；子代理只读自己的文件；空值和 `<synthetic>`
  合成回复标记不覆盖已知模型。冷读以块反向查找，追加只检查上次 LF 后的完整行，
  缓存标量模型与 Codex 回合状态；记录不受头/尾摘要窗口限制，截断、同尺寸重写及
  inode 替换重建。列表、详情、搜索元数据使用同一索引字段，模型变更会刷新已打开
  的标题栏。显示的是最近原生记录确认的模型：CLI 尚未写入模型记录的选择无法由
  转录确认。相对冻结 Python 的 Claude 空值 / Codex 首个模型，这是用户要求的
  **DELTA**。回归见 `tests/session_model_browser.py`。
- **并发变化**：读头/尾前后各 `stat` 一次；不一致则重读（最多 3 次），仍不一致
  就按已读字节发布并带上读取时的 stamp。删除的文件在下一次刷新消失。
  模型/回合标量同样发布已读出的完整记录，沿用读取起点的 stamp；读取期间的
  mtime 更新不把有效会话降级成不可读。下一次刷新仍按 stamp 对同尺寸重写、
  截断和 inode 替换重建；真正的 I/O 错误或短读仍走不可读分支，并记录
  `native_state.read_failed` 元数据日志。块内的记录直接借用读取缓冲区，只有跨块
  记录才拼接。浏览器回归见 [`index_append_browser.py`](../tests/index_append_browser.py)。
- **归属图**（`index/graph`）：Claude sidecar 归属主会话（目录 + 文件名 +
  头部 `sessionId`）；CodeBuddy 子代理按同一来源中的主文件路径确认归属，文件名的任务 ID
  与记录中的 `sessionId` 各自保留；Codex 子代理 rollout 归属（头部元数据）；Agy 原生子会话
  归属（镜像 `parent_id`，见 [agy.md](agy.md)）；fork 父子
  （`history_base`/`forked_from`）。规则与 [history-pages.md](history-pages.md)
  中记录的一致，输入改为摘要。
- **子代理运行态与续写**（`index/agent_stops`）：`agent_items[].active`
  ——Codex 看子代理 rollout 最后一条回合边界 `event_msg`
  （`task_started`/`turn_started` 开、`task_complete`/`turn_complete`/`turn_aborted` 关）；
  回合边界不受头/尾窗口限制：Codex 冷读按块反向查找最近边界，只解码回合与
  最新问题调用的标量字段；后续仅检查上次 LF 后新增的完整记录，缓存标量状态。
  扫描期间同一文件继续追加时保留已扫描前缀的状态和原 stamp，下次读取新增后缀；
  不把普通追加当成不可读，也不让会话行暂时丢失。重写、截断与 inode 替换仍使缓存失效。
  半行不生效，截短、同尺寸重写或 inode 变化重建；主会话 `turn` 使用同一状态。
  Codex 恢复后的子代理可能保留未关闭的旧回合，但父线程后续已报告它不在执行
  （BUG-20261005-124541-c50fee）。增量扫描直接父线程各 rollout 代里的
  `collaboration.list_agents` 调用与同 `call_id` 结果，按完整 `agent_name` 匹配：
  `pending_init`、`idle`、`shutdown` 或 `completed`/`errored`/`interrupted` 状态
  撤销不晚于该结果的旧回合活动。只有子代理新的回合开始边界才能重新激活；
  settings/token 等记录不算唤醒，未知状态、无匹配调用和引用正文不算停止证据。
  该状态校正用于列表和子代理活动标记，不改原生历史；相对仅看子代理边界的
  基线为 **DELTA**。回归见 `tests/turn_state_browser.py`。
  Claude 看 sidecar 尾部最后一条 user/assistant 记录是否为 assistant `end_turn`
  （只有它算收尾），未收尾时再对照主会话里该子代理最近一次停止通知
  （`<task-notification>` 的 `<task-id>` 或前台 Agent 的 `toolUseResult`，
  `async_launched` 不算；同一段通知文本只认首次出现的时刻）：无通知或 sidecar
  最后记录晚于通知即 `active:true`。停止通知可能离尾部很远，所以主会话文件按
  已消费的 LF 偏移**增量**扫描（只读新增的完整行、只解码能点名子代理的行、
  半行留待下次），扫描状态按 owner 路径缓存并以 stamp 判定是否需要续读；
  **只对存在未收尾 sidecar 的 owner 扫描**，与摘要同一线程池并行，冷列表仍
  ≤ 1 s、热列表仍只 `stat`；文件变短或 inode 变化则从头重扫。Claude 主会话尾部的
  `continued-in` 记录（`continuedInSessionId`）在同源主会话里按 sid 解析成
  `continued_in` uid（按路径序最后一个同 sid 行胜出，
  指向自身丢弃），解析不到则不出字段。Codex 同线程轮转的旧代 rollout 行同样
  带 `continued_in` = 最新一代 uid（最新一代链校验通过时），列表只显示一行。
- **主会话回合状态**（`turn`）：Claude/Codex 主会话行按尾部从新到旧第一条能定论的记录
  给出最近一个回合的状态，词汇与对话 `activity` 相同。Codex 看最后一条回合边界
  `event_msg`：`task_started`/`turn_started` 为 `working`（其后最新一条 response item
  是提问工具调用则为 `waiting`），`task_complete`/`turn_complete` 为 `idle`（带 `error`
  为 `failed`），`turn_aborted` 为 `aborted`。Claude 跳过 sidechain、`isMeta`、注入文本与
  `!` shell 记录：`system` 的 `turn_duration` 或压缩边界为 `idle`，Esc 中断标记为
  `aborted`，含提问工具调用的 assistant 为 `waiting`，API 错误为 `failed`，`end_turn`
  为 `idle`，其余输入、工具调用与工具结果为 `working`。主回合已收尾但仍有
  `agent_items[].active` 的子代理（后台子代理还在跑、主会话在等它们）时，非 `waiting` 的
  `turn` 记为 `working`。后台任务同理：尾部主转录里 Monitor 结果带 `taskId`、后台 Bash
  结果带 `backgroundTaskId` 即开始，带 `<status>` 或 Monitor 到期事件的
  `<task-notification>`（user 记录或 `queue-operation` 正文）、`TaskStop` 结果的 `task_id`
  即结束；Monitor 命令监视的是已结束任务的 `tasks/<id>.output` 时（看门狗的 `tail -F` 会一直活到到期，却不会再有进展）不计入；仍在跑的个数写进 `background`（没有则不出字段），非 `waiting` 的 `turn` 记为
  `working`。开始于尾部窗口之前的任务看不到。尾部没有能定论的记录、Grok 与 OpenCode 不出字段。`turn` 只说转录写到哪里，进程是否还在由 `/api/live` 决定；
  前端只在会话运行中时区分轮转中/等待/空闲，正在看的会话再用对话 `activity` 与
  [CLI 状态对象](cli-state.md)的 `instance.busy` 覆盖（等待回答优先）。
- **刷新节奏**：500 ms TTL 内复用上一份行；`force=1` 立即重扫；扫描在有界
  阻塞线程池并行（默认 16 路）。
- **签名**：`sig` = 行序列化的散列，`built_at` = 发布时刻；两者只由摘要与持久元数据
  （星标、fork 可见、pin）决定。门面给每个支持的行加索引可知的物理 `cursor {end, head}`，
  语义 `anchor` 只在服务端缓存着该文件当前版本的视图时借用，且不进签名：打开会话
  永不改变 `sig`（细则见 [history-pages.md](history-pages.md)）。

## 详情：按需视图

- 打开会话 = 从候选表取路径与 stamp，经 `records::RecordCache` 流式解析这一个
  文件（LF 检查点、前缀 digest、provider 投影、媒体片段），产出不可变
  `ViewSnapshot`。追加时从上次已提交偏移续读；stamp/前缀 digest 不一致
  （重写、截断）则重建；读取期间文件变化只对这一会话返回既有的重试码。
- LRU：默认 16 条、128 MiB 视图记账预算，最近使用淘汰，依赖 stamp 变化即
  失效。缓存预算决定保留量，不是历史可读容量或 RSS 保证。
- 文件读取、解析、版本检查和 metadata 重组在共享视图锁外完成；同一 owner
  的打开请求排队复用结果，不同 owner 可以并行。门闩只随在途请求保留，依赖链
  不获取另一个 owner 的门闩。发布前按最新列表复核文件、pin 和依赖关系，短暂按
  list → views 顺序完成缓存准入；列表在复核期间变化时只重新协调已有结果。
  删除使重叠构建失去缓存准入资格；已通过最新依赖检查的无关读取仍正常返回，
  不因别的会话被删除而返回 503。被删除的 owner 和失效依赖仍按原有错误处理。
  AST 独占借出并归还全局预算，淘汰对象在锁外释放，解析临时内存在锁外回收。
  并行读取会增加在途内存，常驻缓存预算不等于进程 RSS 上限。
- **继承前缀共享**（`views::PrefixCache`）：Codex 分叉子会话继承父文件
  `[0, cut)` 的投影按（父 uid、cut、父 stamp）缓存（≤ 8 条、同一 128 MiB 视图字节
  预算），已打开的视图、SSE 续读和搜索的瞬时投影共用同一份；十个分叉共享一个 1.6 GB
  父文件时只流式解析一次。父文件 stamp 一变即重读，不按内容猜。

### 大文件的读取代价

打开会话必须把这个文件（及其继承前缀）的每个字节读一遍：LF 边界、记录计数、
`message_total`/`partial.omitted`、语义锚点都依赖全部记录。但"读一遍"不等于
"全部解码驻留"：

- **文件指纹**：物理索引每行的前缀校验点、追加复用时对旧前缀的整段校验、
  私有 span 的读回校验使用 `crate::fingerprint`（128 位非加密混合）。
  它们检测本机文件变化，不提供对抗性完整性；
  能改写原生根的人本来就拥有数据。SHA-1 仍用于 `head`（首 4 KiB）、`sig`、
  uid 等短输入。
- **64 KiB 以上的字符串使用 span**（`budgets::INLINE_STRING_BYTES`）：
  图片以 `NativeSpan` 留在文件里，GET 时按范围读回校验；普通巨型文本从 stamped
  来源读回进记录。AST 能保留在追加复用缓存且旧前缀校验通过时，追加只解码新增行。
- **小记录先走 serde_json**：≤ 64 KiB 的完整行不可能含 span，`serde_json` 与结构
  扫描器对它接受的输入产生相同的 `Value`（保序、重复键后者胜、同一数字解析器）；
  它拒绝的（超过其递归深度、真正的语法错误）再交给没有深度门槛的扫描器裁决。
- **Codex 大字段投影**：流式解码及含大字段标记的小记录可在语法校验时略去
  `payload` 中的加密推理、重复完成项和压缩上下文。这些字段不参与历史投影，
  仍参与原生字节检查点。推理摘要、工具输出、压缩标记和无效行计数照常产生。
- **Agy 追加投影**：旧 AST 仍在缓存、完整旧前缀校验通过、上次投影成功且 summary
  stamp 与选项不变时，无媒体/sidecar 的 Agy 前缀只复用 turn、跳过计数和旧事件，
  reducer 处理新增记录。状态计入视图预算，不额外保留 AST；改写、截断、元数据变化、
  媒体或缓存淘汰恢复完整投影。坏行计数、summary 提示与原生身份重新计算。
  仍有完整读取、旧事件复制和编码比较成本；其他来源保持完整投影。
  详见 [append-cache.md](append-cache.md)。
- **长字符串用 SIMD 跳过**：扫描器在字符串内用 `memchr2` 找下一个引号/反斜杠，
  逐行读取器只在本次能拷贝的窗口内找 LF。

历史测量见 [performance.md](performance.md#大文件-2026-09-15)；后续工作见 [TODO](../TODO.md)。
- 每视图契约不变：游标 schema `rs-m2-1`、前缀散列、语义锚点、时间线 pin、
  `valid_checkpoint`、
  分页/媒体授权、`message_total`/`partial`/`activity`。见
  [history-pages.md](history-pages.md)、[native-input.md](native-input.md)、
  [media.md](media.md)。

### 视图字节缓存

每个已解析文件（`Parsed.encoded`，
`views/encoded.rs`）在投影之后**只序列化一次**，把结果留在视图里，
HTTP/SSE 的响应（`views/body.rs`）按字节拼接：

- **单位是一个事件列表**：叶文件 `parsed.events` 一份，视图的继承前缀
  `inherited` 一份（与链一起复用）。每条非 status 消息的 `serde_json::to_vec` 原样
  输出首尾相接、逗号分隔，并记每条的起点，于是任意连续的一段消息位置就是一次
  `memcpy`；status 事件另存（不进 `messages`，但进语义 digest）。
- **同一次序列化还产出**语义 digest（`projection_digest(events, committed)`，
  使用 SHA-1 输入）和 LRU 记账（Σ 消息字节）；过期检查点的锚点
  （`start < committed`）也从缓存字节计算 digest。
- **响应 = 小字段 + 拼接**：`meta`/`version`/`reset`/`start`/`end`/`anchor` 由 serde_json
  照旧生成、去掉收尾的 `}`，接 `"messages":[` + 缓存片段 + `]`，再接
  `message_total`/`partial`/`activity_changed`/`activity`，最后由 handler 追加
  `prompt`（主视图）并收尾。全文、`window=1`（快照准备好后按
  [首屏窗口规则](history-pages.md#finite-history-pages)截取首尾两段）、
  `start=/head=/anchor=` 增量（`end > start` 的后缀）、`append=1`、
  历史页（`/page?cursor=`，按非 status 位置切片）都走这条路；分页预算
  （`pages::Budget`）使用缓存中的消息长度与文本引用数。
- **编码格式**：可缓存的消息使用自身的 `to_vec` 输出，周围字段通过 `json!` 值序列化。
- **具有请求副作用的消息逐次投影**：带类型化图片的事件（描述符注册是每次请求的
  副作用，超过 16 张还要签发 `media_more` grant）和正文里发现了图片引用的事件
  （文件 token 每次随机）在编码时标为 `special`，请求时克隆、投影并序列化；
  其它消息直接拷贝。Codex 重命名事件（`rename_at`）按 `ts` 插在序列
  里，只切断一次拷贝。
- **追加只编码新尾巴**：追加后的投影（除上述 Agy 路径外仍是全量投影）对照上一次解析逐条比较
  （`same_value`：键序敏感、`-0.0`/`0.0` 区分——`Value::eq` 都不区分，而字节要求
  区分），`end` 与消息树都相同且无类型化媒体的消息直接拷贝旧字节，只有新尾巴和被
  后续记录改写的旧消息（Codex `turn_aborted`、Claude 分支）重新序列化；重写/截断
  让比较失败即全部重编码。测试证明扩展后的字节与从未见过旧文件的进程投影相同。
- **同 owner 单飞**：字节在 `Views::open` 的 owner 门闩下、共享缓存锁外随解析
  建立；同一 owner 的并发冷读在结果可保留时复用同一份。缓存预算不足则后续请求
  重新构建，不拒绝读取；不同 owner 不等待这次解析。
- **冷搜索只取正文**：搜索的 `search_text` 复用同一原生解码与语义投影，直接提取正文，
  不为非搜索内容（尤其是工具输出）序列化消息、扫描媒体引用或计算详情游标。
  这种私有投影不生成 `ViewSnapshot`，不进入文件/视图 LRU；后续打开详情仍完整编码，
  历史、分页与 SSE 检查点保持原样。共享继承前缀仍按原合同解析、校验与记账。
- **预算**：字节与 `Value` 树使用同一视图缓存预算（`SESSIONDOCK_VIEW_CACHE_MB`），
  见下文"常驻内存预算"。缓存记账不等于进程 RSS。

### 视图模块的接口（`sessions/views`）

- `Views::open(&ViewRequest, &dyn Dependencies) -> Arc<ViewSnapshot>`：`ViewRequest`
  由索引填充——`uid`（主会话）、`agent`（`""` 或精确 agent id）、`owner`
  候选文件、`selected`（agent 自己的文件，主视图为 `None`）、`pin`（Claude
  主会话的时间线 pin）、`row`（已发布并经 names/metadata 装饰的主会话行；
  视图 `meta` 就是这一行，agent 视图按 `row.agent_items` 派生）。
  候选只带索引发现的路径（来源/根/数据文件/sidecar），
  视图自己 `stat` 并按与上次解析的差异续读/重建；行变化只重组 `meta`，不碰
  文件。视图读到的文件版本比索引发布的新时，门面强制重扫一次再复用视图，使
  `meta` 与视图描述同一份字节。
- `Dependencies::thread(source, thread_id) -> Result<Candidate>`：Codex
  `history_base` 父线程由索引按原生线程 id 解析（501 未索引/子代理文件、
  409 歧义）；视图从不拼接路径。可选 `parsed(candidate, pin)` 让持有同 stamp
  解析的调用方免于重复流式读取。
- `Views::cached_current` 供搜索借用仍然有效的缓存视图；`search_text`
  为搜索未命中做一次性正文投影，不进 LRU、不留 AST；`evict(uid)`、`clear`、
  `stats`（视图数 / 文件数 / 序列化字节）。
- 每文件解析（`parse_candidate`）与视图组合分离：leaf/owner 解析进文件 LRU，
  继承前缀按父文件 stamp 缓存，父文件 tail 追加不重读前缀，前缀改写改变
  身份并重置游标。
- 打开视图时列表的新鲜度：`open` 复用 3 s 内（`OPEN_TTL`）
  的索引快照——视图自己 `stat` 它显示的文件，新文件 / 归属变化在几秒内仍会出现；
  视图读到比索引更新的字节时仍立即重扫一次，`meta` 与字节始终一致（节流过一次，
  撤回）。`/api/sessions` 与列表调用仍按索引自己的 500 ms 窗口；
  `/api/live` 与 spawner tick 用同样的 3 s 窗口（`list_recent`）。目录遍历后如果
  每个文件的 stamp 都与上次相同（且名称索引未变），直接复用上一份快照，不重建
  行 / 图 / 签名。`/api/sessions?sig=` 命中时不克隆、不装饰、不序列化文档；
  `/api/events` 观察器按已发布文档与视图装饰版本复用归一化会话快照，`/api/live`、
  spawner 与采集器 `Catalog` 同步共享按文档指针缓存的拓扑解析、编码帧和成熟进程的启动环境摘要。
`GET /api/sessions?children=hidden` 用于「按需展开」：初次只传主会话与 `child_count`，
省去子会话行和 `agent_items`。点击箭头时追加 `expanded` JSON 数组，每项是
`{source, sid, node_id}`（本地 `node_id` 可为空）；只返回这些父会话的直接附属会话和
子代理，更深层保留计数。收起从本页展开集合移除对应分支及后代；刷新页面不保留展开态。
扫描和内部索引保持完整，详情与全文搜索接口不受影响。精简形态的字节缓存和签名均含
展开选择，轮询支持 `unchanged`，不同分支不会误用缓存。节点用 `child_counts` 聚合
跨节点附属关系的父身份与数量，Hub 把它们加到对应主会话的箭头计数；原生 SID 相同的
不同机器仍分别匹配。前端同时按当前展开集合过滤搜索结果。

详情增量/SSE 的 `meta` 不携带列表投影的 `child_count`，不得用它抹掉已有计数；
未展开父行也不得因详情包含 `agent_items` 而载入子代理行。计数仍由列表响应更新，
包括 Hub 汇总的跨节点子会话。`child_modes_browser.py` 覆盖打开父会话、原生追加、
详情跟进后展开三个 Codex 子代理并打开历史的路径。

## 测试数据隔离

测试使用临时独立数据根，不通过生产显示过滤隐藏会话。
`debug-runs.json` 文件和 `debug_run` URL 参数均不影响读模型。
列表、搜索、live、term 与 Hub 始终使用正常会话集合，共享普通缓存与 SSE 观察器。
独立测试节点通过 `SESSIONDOCK_CLAUDE_ROOT`、`SESSIONDOCK_CODEX_ROOT`、
`SESSIONDOCK_GROK_ROOT` 指定对应来源的临时目录；OpenCode、Agy 使用临时原生目录和镜像根。

## 搜索

字面搜索默认是多关键词 AND：`q` 按空白拆词，双引号保留连续短语，
例如 `部署 失败` 要求整个会话正文同时包含两个词，顺序不限、可以在不同消息中；
`"部署 失败" 重启` 要求连续的“部署 失败”以及“重启”。`mode=any` 选择 OR，
省略 `mode` 或其他值使用 AND。`AND`、`OR` 本身是普通关键词。空词与完全相同的
重复词忽略，不做中文自动分词；未闭合引号把剩余输入作为短语，引号内 `\"`、`\\`
分别表示字面引号、反斜杠。默认不区分大小写，`case=1`、`word=1` 分别作用于每个词。
`regex=1` 仍把原始 `q` 作为一个正则，忽略 `mode`，不拆词。

正则 Worker 加载或执行失败时，页面在既有搜索状态区显示故障，提示 Enter 重试或修改查询；
不会将故障默认为正常的空结果。重试沿用现有搜索入口。故障诊断只含次数，不含表达式或正文，
同页十秒内合并重复故障，恢复时记录汇总。这是浏览器故障可见性的 **DELTA**。

前端搜索框内的 AND / OR 按钮切换“全部词 / 任一词”，偏好保存在 `sessiondock.opts`。
匹配方式与 `Aa`（大小写）、`ab|`（全词）、`.*`（正则）按钮保持单排布局；
AND 与 OR 始终使用相同的蓝色样式，通过文字表示当前匹配方式；
正则启用时匹配方式按钮禁用，但保留颜色和位置。
即时筛选无需回车，将标题、目录、节点名、Agent 来源标识与显示名、模型名、
代理类型、原生会话 ID（UUID）和 UID 作为同一候选文本；复用上述匹配选项，
只匹配已加载的列表字段，不发起全文搜索。子代理使用自己的标题、模型、类型与 ID，
共用所属会话的 Agent 来源和机器名；目录缺失时沿用所属会话目录，
不加入所属主会话的 ID 或模型。缺失字段按空值处理。完整 ID 或任意连续片段都可筛选。
Enter 匹配正文，正文未命中或不可读时也按同一查询匹配该行的 ID；正文与 ID 分别
应用 AND / OR、大小写、全词及正则选项，不跨两者拼凑关键词。ID 命中显示其摘要，
不把元数据写入正文缓存，也不改变详情正文。预览、正文高亮和
导航分别匹配每个词，使跨消息满足 AND 的所有词都可见。命中数是各个不同关键词的
出现次数之和（重叠关键词分别计数），上限仍为 200。摘要在各词首次命中的上下文中
优先选覆盖词最多的片段，再补其他词的片段，以 ` … ` 分隔；不保留整个会话正文。

子代理也按自己的视图独立匹配，关键词不跨主会话与子代理或不同子代理拼凑。
搜索结果的 `agent_items` 只含命中的子代理，每项带自己的 `hits`、`hits_capped`、
`snippet`；仅子代理命中时，响应中的所属主会话只承载身份与导航元数据，其 `hits` 为 0，
左栏平铺模式不显示未命中的主会话行；分层模式保留命中行所需的父会话作为结构入口，
但不显示其摘要或命中次数，也不带出未命中的兄弟会话。
子代理显示自己的命中次数与高亮摘要，点击直接打开该子代理。
搜索结果计数只统计实际命中的主会话与子代理行，不计结构入口；即时标题筛选遵循同样规则。
两行摘要缩短命中前的上下文，避免关键词及其高亮被裁切；悬停仍可查看完整摘要。
独立进程的附属子会话仍按自身正文参与搜索，不因父会话命中而带出未命中的子会话；
平铺模式中，命中的独立子会话按根项显示；分层模式沿可见附属关系保留必要的父级结构。
即时标题筛选同样只展开匹配的子代理。
搜索与即时筛选结果默认展开，不沿用主列表的日期、目录分组或子会话折叠状态；
结果中可手动折叠分组及子会话，列表刷新保留本次折叠。修改查询、再次 Enter 搜索
或退出搜索会清空搜索折叠；主列表保存的折叠状态保持独立。
收起的子会话箭头仅在实际匹配的子代理或任意层级附属子会话被折叠时标红；
父会话自身命中、未加载子项的数量及被筛除的不活跃子项不作为子会话命中依据。
这是 BUG-20261015-012602-e1a043 相对冻结页面的 **DELTA**。
列表刷新只更新搜索结果的元数据，不恢复未命中的子代理。`scanned`、`total_pool` 和
结果上限仍以主会话候选计数；子代理解析失败带 `agent` 标识，计入显式部分失败。
子代理复用按原生文件 UID 与版本保存的正文缓存；冷搜索投影只读取自己的正文及
声明的继承前缀，不为生成原生操作范围反复解析所属主会话。搜索投影不用于原生操作授权。

**DELTA（BUG-20261102-104958-712bf3）**：未指定 `limit` 时搜索全部候选，不再默认
每节点截断到 60 条；显式 `limit` 保留。进度最多每 100ms 推送一次，起点和最终扫描数
必发，命中仍即时流式返回。全文搜索自动切换到全部会话范围，避免先前的活跃筛选
把历史命中隐藏。节点与 Hub 的超过 150 条命中由
[`search_scope_browser.py`](../tests/search_scope_browser.py) 覆盖。

真实读根（803 会话、3.4 GB）上逐文件流式投影一次要 40 s 以上，所以搜索文本按会话
持久化（`search/cache.rs`、`search/service.rs`，2026-09-13）。命中语义、结果
顺序、片段、`scanned`/`truncated` 与逐文件顺序扫描完全一致，只是正文的来源变了。

- **可搜索正文** = `search::body`：主视图里 `user/assistant/user·subagent/
  assistant·subagent/thinking/question/answer` 角色的语义文本按 `\n` 拼接，
  工具参数/输出、媒体、游标、私有片段不进正文。
- **缓存条目**：`<SESSIONDOCK_SEARCH_CACHE_DIR>/<source>-<hex>`——配置目录后以
  同目录临时文件 + rename 更新；首行 JSON 头（schema、uid、版本键、kind、
  字节数），其后是未压缩正文。确定性的打开失败也按版本缓存，避免每次
  搜索重新流式解析。未配置目录时缓存只在
  内存（≤ 64 MiB）。
- **版本键**（`SessionStore::search_version`，只 `stat` + 索引，不读正文）：数据
  文件 `size/mtime_ns/dev:ino:ctime`、Claude 显示 pin（`tip`/`stale_end`）、
  Codex 声明的固定前缀链（每个父文件的路径、`cut` 与版本）或使链不可读的图错误；
  搜索投影（包括各源及父链解析）、可缓存失败或缓存格式改变时递增搜索缓存 schema。
  相同 schema 的条目可跨重启和部署复用。元数据 sidecar、名字索引、行装饰不影响正文，不进版本键。
  解析前后各取一次版本，期间变化的结果只用不存。每次搜索仍为每个候选 `stat`
  一次，以便下一次搜索发现追加，不依赖尚未刷新的索引版本戳。
- **折叠副本与预筛**（`search/fold.rs`、`search/prefilter.rs`）：
  能装入折叠缓存的正文可在内存里保留一份大小写折叠副本
  （`SESSIONDOCK_SEARCH_FOLD_BYTES`，默认 128 MiB，按最近使用淘汰）。折叠 = 把每个字符映射为其 Unicode simple case folding 等价类
  （`regex-syntax` 的 `ClassUnicode::case_fold_simple`，正是匹配器 `(?i)` 用的表）
  中码点最小的成员：匹配器认为 `c` 与 `d` 大小写相等 ⟹ 折叠相同，所以任何能
  命中的正文，其折叠文本必含折叠后的 needle。折叠不保长
  （`K` U+212A → `K`），因此预筛只回答"是否包含"，从不给位置；位置一律来自原文。
  每个查询先在折叠副本上跑预筛：单词字面/全词查询要求折叠 needle 出现；多词
  AND 要求每个折叠词出现，OR 要求至少一个出现，超出预筛子句预算时只减少预筛、
  不改变精确匹配或拒绝输入；正则查询从
  `fancy-regex` 自己的语法树取**必需字面量**（串联、分组、正向 lookaround、下限
  ≥ 1 的重复里的字面量必须出现；交替取各分支各一个字面量组成"至少一个"子句；
  字符类、`.`、反向引用、负向 lookaround、`*`/`?` 不要求任何东西；至多 8 个子句、
  每子句 32 个字面量，超出即不预筛）。预筛不通过的候选不打开缓存文件；通过的才
  按下文流式匹配。已缓存折叠副本且预筛排除的查询只需检查文件版本。
  磁盘正文按 UTF-8 边界分块回填，与跨行匹配共用在途内存预算。关闭折叠缓存或
  按正文长度即可确定装不下时，直接匹配原文。原文超出折叠预算但仍可能缩短到
  能装入时，先分块计数，确认能装入才分配折叠副本。
- **正文来源顺序**（`SearchService::source_at`）：① 缓存命中（版本相等）→ 流式读；
  ② 视图 LRU 里仍是当前版本的视图（用户正打开着、SSE 增量续读的那些）→ 借用并
  写入缓存；③ 解析：同一 uid 只允许一个生产者（其余等待后重读缓存），先按数据
  文件大小取解析槽（`SESSIONDOCK_SEARCH_WORKERS` 个槽，每 8 MiB 一槽，大文件
  占多个槽，最大文件独占），然后一次性流式投影，投影随即丢弃、解码记录在投影
  完成时立即释放，并在每次大文件解析后 / 每 32 次解析后 `malloc_trim` 把 glibc
  各 arena 的空闲堆还给内核。**追加过的会话整体重解析**，不做"只解码新增字节"：
  增量解码要把该会话的解码记录常驻（约文件的数倍，每个活跃会话几十到几百 MB），
  违反本文的常驻内存原则；实测活跃的 20 MB 会话重解析
  ≈ 0.3 s，并行后热搜索仍 < 1 s。搜索不占普通读池的任何名额。
  BUG-20261010-092945-6a8e05 中，跨节点搜索等待冷正文构建；旧路径还为所有工具输出
  做详情编码和媒体引用扫描。冷路径现在只返回同一语义投影的搜索正文，省去详情专用工作；
  仍须读取并解析未缓存的原生文件，不承诺冷搜索具有热缓存的耗时。
  [`tests/search_cold_browser.py`](../tests/search_cold_browser.py) 用工具输出密集的隔离夹具，
  实际输入、搜索、追加和打开详情，核对冷/热结果、工具排除、原生字节与详情检查点。
- **匹配**：候选来自索引（按 `updated` 倒序；同一
  已发布列表的候选行只构造一次、各次搜索共享），`workers` 个
  线程并行取正文并匹配，但命中/进度
  严格按候选顺序发出。已调度但尚未按顺序交付的候选最多有 `workers` 个，
  `limit` 停止点与顺序扫描相同。缓存正文按行对齐的 1 MiB
  块流式匹配（块只在 `\n` 处切，不含换行的模式命中不跨块，首个命中的上下文
  跨块拼接；非最后块末尾的空匹配留给下一块计数），原文整体不进内存；只有可能
  跨行匹配的正则整体读入；在途预算只调度内存使用，不拒绝有效查询。字面查询
  直接用 `regex` crate 的字面量搜索（`fancy-regex` 对纯字面量本就委托给它）；
  **全词**字面查询取字面量的每个出现，再检查前后邻字符。邻字符在
  `[\p{L}\p{N}_]`（`regex-syntax` 同一张表）里则挡住这次出现；汉字、平假名、
  片假名、谚文、注音与其它字母直接相邻时不算挡住，所以 `tag` 命中
  `无法识别的tag`，`猫` 仍不命中 `猫猫`，数字和 `_` 仍粘在词上。该规则与
  `whole_word` 的环视逐位置等价，使用字面量预扫；多词各用一个字面匹配器，在扫描器里跨块
  保留每个词的命中状态，AND 必须找到所有词才返回结果（即使某个词已达计数上限），
  不合成为回溯正则；不含换行的词和短语仍分块读取。`regex=1` 的查询仍由 `fancy-regex`
  提供 lookaround 与 backreference。未知 `source` 是
  空筛选，`flags` 只有数值等于 `1` 时启用。
- **按需构建**：仅搜索请求为候选检查版本并构建或复用正文缓存；启动和空闲期间
  不遍历会话预热，也不定时刷新历史。已有持久条目
  重启后仍复用；追加或改写由下一次搜索的版本检查发现。
- **容量**：`SESSIONDOCK_SEARCH_CACHE_BYTES`（默认 1 GiB）按最近使用淘汰磁盘
  条目；`SESSIONDOCK_SEARCH_FOLD_BYTES`（默认 128 MiB）单独按最近使用淘汰常驻
  折叠副本（`CacheStats.folded_*` 记账 = 折叠字节 + 每条 256 B），被淘汰的
  正文退回"读文件、不预筛"。
- 搜索并发在服务内部排队；没有 10 秒 Busy、查询长度、编译大小或结果总字节数的
  Rust 专属拒绝。`limit` 控制命中条数。搜索结束只在本次解析过正文时
  `malloc_trim`。

## 目标与验收

列表行为由 `sidebar_scale_browser.py`、`list_delta_browser.py` 等 Chromium 套件覆盖；
历史与分页使用 `history_browser.py`、`history_pages_browser.py`。
性能验证使用隔离合成数据，记录数据规模、构建、运行环境及冷／热缓存条件；
适用套件和命令见 [验证合同](validation.md)。历史测量不作为当前产物的通过记录。

## 历史容量与读取边界

不按固定的记录大小、文件大小、记录／事件／检查点数量、消息或索引总量拒绝历史。
源文件的已验证长度限定实际读取范围；JSON 语法、完整行、
源身份、跨度长度和 digest 校验仍生效。AST 节点/键/驻留记账上界从实际输入长度
推导，缓冲区随已读数据增长，不按允许上限预分配。

历史分页的 8 MiB JSON / 128 张图片 / 24 MiB 图片估算是分组目标。超过目标的
单条消息独占一页，下一页仍能继续；每页事件数限制和游标一致性校验保留。

结构扫描不另设重复键、嵌套深度、节点/键/数字长度门槛；重复键
由最后一个值胜出。工具 envelope 不另设层数、候选数或累计 replay work 门槛，
单张解码图片保留 [媒体合同](media.md#size-and-cache-behavior) 的 32 MiB 上限。

## 常驻内存预算

两个 LRU 缓存决定解析结果的保留量。单用户机器上的默认值如下，启动时由
环境变量覆盖（`--check-config` 回显）：

| 缓存 | 默认 | 环境变量 | 记账口径 |
| --- | ---: | --- | --- |
| 已解析文件 / 视图 LRU 条数 | 16 | `SESSIONDOCK_CACHE_ENTRIES`（0 = 不保留） | 条数；AST 缓存取其一半 |
| 视图 LRU 字节 | 128 MiB | `SESSIONDOCK_VIEW_CACHE_MB`（0 = 不保留） | 视图序列化消息及内嵌图片的驻留字节记账；同一预算约束 `Value` 树与编码字节的缓存保留 |
| 解码 AST 缓存 | 64 MiB | `SESSIONDOCK_AST_CACHE_MB`（0 = 不保留，追加全量重解码） | `serde_json::Value` 树的估重 |
| 搜索折叠副本 | 128 MiB | `SESSIONDOCK_SEARCH_FOLD_BYTES` | 折叠正文字节 + 每条 256 B（[搜索](#搜索)） |

AST 在其记账预算内保留，满足前缀校验时可复用已解码记录。跨度、对象树、
序列化字节、响应缓冲及分配器保留均会影响 RSS，不能用单个缓存预算承诺进程内存上限。
搜索的瞬时投影不进入视图 LRU；折叠副本按上表预算保留。新解析与淘汰后的内存归还
由实现按平台处理，热响应复用编码字节。异步工作线程默认
`clamp(核数/8, 4, 16)`，配置见 [环境变量](environment.md)。

索引容量与视图序列化字节保持记账；预算控制缓存保留，不拒绝合法输入。

## 明确不做

- 不做落盘的**列表**索引缓存：没有启动解析，也就没有需要缓存的东西。搜索
  文本缓存是按会话、按文件版本的正文快照，不是列表状态，丢了只会多解析一次。
- 不做跨文件的"一致性快照"：没有任何消费者需要它。
- 不为搜索预建倒排/全文索引：正文缓存 + 折叠副本预筛 + 正则流式匹配已经够快，
  倒排索引才是超出范围。

## 面向调用方的 SID

DELTA（会话寻址）。节点和 Hub 的列表、活跃状态、搜索支持 `?identity=sid`。列表行由 `node_id`、`source`、原生 `sid` 及可选的 `record` 标识；`record` 是索引中已有的路径。增量响应和活跃响应使用同一组字段。活跃响应的 `sessions` 逐条给出 `active`、`managed`、`working` 等标记。滚动升级期间，无版本参数的旧接口保留原有 JSON 合同。

`POST /api/sessions/resolve` 接受 `{"identity":"sid","links":[{"node":"…","sid":"来源:原生标识"}]}`。也可以传旧 SID 或旧 UID。普通读取跟随有依据的接续关系；`exact: true` 或 `record` 选择物理记录。同 SID 独立副本返回 `ambiguous`，候选给出来源、机器和记录路径。节点不可用时 Hub 返回 `unavailable`。

会话信息、历史、运行状态、偏好、投递和 SDK 接口支持同样的表示。例如 `GET /api/session/info?sid=来源:标识&node=节点`，以及 `POST /api/session/star?identity=sid`，正文为 `{"sid":{"node":"…","sid":"来源:标识"},"starred":true}`。流式观察保留事件游标和供应商消息正文。实例控制与请求回执按原记录核对。
