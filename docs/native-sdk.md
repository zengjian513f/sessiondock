# 多来源 SDK 模式

Grok、Agy、OpenCode、Claude 和 CodeBuddy 使用各自的原生机器接口，复用 Codex SDK
视图的消息样式、历史分页、草稿、附件暂存和会话导航，不通过 PTY 输入。
各来源的协议、版本证据与能力边界分别见：

| 来源 | 原生接口 | 合同 |
| --- | --- | --- |
| Grok | ACP JSON-RPC stdio | [Grok SDK](grok-sdk.md) |
| Agy | headless stream-json | [Agy SDK](agy-sdk.md) |
| OpenCode 2 | 原生服务 API，经 CLI `api` 调用 | [OpenCode SDK](opencode-sdk.md) |
| Claude | 双向 stream-json | [Claude SDK](claude-sdk.md) |
| CodeBuddy | 双向 stream-json | [CodeBuddy SDK](codebuddy-sdk.md) |
| Droid | 原生 JSON-RPC stdio | [Droid SDK](droid-sdk.md) |
| OMP | 原生 RPC JSON stdio（`--mode rpc`） | [OMP SDK](omp-sdk.md) |
| Codex | 共享 app-server | [Codex SDK](codex-sdk.md) |

## 配置与页面

节点必须配置该来源的原生根目录及 launcher profile；启动节点只装配桥接，
显式启动 SDK 会话才连接或启动原生客户端；只读打开与停止见[SDK 界面合同](sdk-ui.md#查看启动与停止)。`capabilities.native_sdks` 按来源声明
可用性，Hub 根据所属节点的能力显示入口。SDK 配置不兼容时记录在
`native_sdk_unavailable`，不阻止原有读模型和终端模式启动。
`SESSIONDOCK_NATIVE_SDKS=off` 关闭这四种 SDK 桥接；Codex 保留自己的配置。
SDK 能力同时遵守 launcher 的 CLI 安装探测；缺失文件、不可执行文件及返回
126/127 的包装器均不能启用 SDK 或绕过新建限制。首次探测在节点开始服务前完成。
本机和 Hub 的新建弹窗使用
所属节点当前 `term/list.native_sdks`，修复 CLI 后随周期探测恢复，无须重启。
普通 PTY 浏览器夹具显式关闭 SDK，SDK 夹具显式启用，避免假 CLI 被当成 SDK。

DELTA：SDK 可用的来源默认打开 SDK；新建直接调用原生接口取得 SID，不创建
PTY。原生 CLI 是否立即落盘由各协议决定。已配置的普通对话和终端入口仍可手动
选择。恢复只使用 inventory 或创建回执中的原生 SID/cwd，不按标题或目录猜配。
Claude、Kiro、CodeBuddy 和 Agy 的子代理由主会话管理。子代理可以查看自己的
记录与状态，独立启动、发送与停止入口按原生能力开放。
DELTA（视图与后端运行状态）：Codex、Claude、Grok、Agy、OpenCode 每次选择会话时，
先读取服务器的 SDK 归属和终端状态，再检查本页上次视图是否仍可用。
CLI 终端存活时保留对话／终端；只有 SDK 存活时切换到 SDK；只有 CLI 存活时不连接 SDK。
独立 CLI 没有可接入的终端时显示普通对话；没有运行实例时沿用可用 SDK 的默认入口。
CLI 与 SDK 均可用时保留候选视图。浏览器旧的 Claude 模式记忆不再读取或写入，
新客户端也按服务器现状选择。读取状态失败时不自动连接 SDK；切换不接管或结束任何进程。

输入共用服务端草稿。失败保留输入，成功只清本次提交，发送期间的新编辑保留。
DELTA：五种 SDK 的文件与图片统一沿用原版 SessionDock 附件逻辑：发送时发布到
会话 cwd 的 `sessiondock_attachments/<批次>/<文件>`，正文追加带编号的相对路径。
不再追加原生图片块、base64 或 data URI，不读取图片字节来构造 SDK 输入，也不提供
原生图片能力开关或常驻协议提示。旧准备队列中的图片字段在原生投递时不再使用。
草稿、上传暂存、发布去重及普通附件卡片沿用既有合同。
客户端自报 images/files/path 不授予读取权限。
已加载的原生 SDK 会话通过 `/api/live.sdk_uids` 标记为受管 SDK，沿用蓝色状态点。
创建回执只保留会话身份；缺少明确 `running: true` 的回执不证明 SDK 仍运行，
也不触发启动 CLI 时的 SDK 停止确认。停止后仍保留回执、历史与草稿。
Claude 空 SDK 会话停止后可从同一行启动 CLI，沿用创建回执中的 UID、SID 和工作目录。
首条 CLI 输入由 Claude 自己写入原生历史，网页草稿继续保留。
模型目录来自原生接口，目录失败不妨碍沿用会话当前模型。现已接底栏用量、
各来源可用设置、OpenCode inbox、Grok/OpenCode 会话动作和 Claude 压缩。
持久队列、失败恢复与原生消费证据分开显示。已实现范围、可补齐遗漏与
协议限制见[五种 SDK 功能审计](sdk-feature-audit.md)。

## 共用界面与读取

状态栏、菜单条件、可读标签、缓存先显示、异步隔离与视觉验收统一见
[SDK 界面合同](sdk-ui.md)，各来源只在自己的协议合同记录差异。

DELTA：打开子代理时，标题角标、侧栏与切换菜单使用所选身份的原生活动或已连接 SDK。
只读历史从子代理自己的记录展示最近进度，已确认运行时显示可观测的思考、工具、
回复和相应的字数与耗时。Kiro 使用原生子任务的完成、失败和中断状态，
失败详情保留原文。Claude 沿用自己的回合和停止证据。CodeBuddy 有子代理历史
时显示最近记录，进程状态未知时只显示只读。Agy 的步骤与定时任务见 [Agy](agy.md)。
Codex 和 Droid 的独立子代理使用所选 SDK 实例的实时状态。OpenCode 的子会话使用
自己的原生会话行和 SDK 状态。Grok 会话底栏在前台空闲时列出原生通知确认仍活跃的
子代理任务 ID，详情随原生任务创建和结束更新。
消息投影保留原生时间（包括 Kiro 回放元数据、OpenCode created 时间与 Agy transcript
created_at）；缺字段的新消息记录后台 `received_at`。stdio 优先取 sdkhost 原始输出的
接收索引，检查点与回放保留首次值，后续正文和工具状态更新不覆盖；不改写原生历史。
压缩进度与结果使用状态栏，不创建实时压缩气泡；SDK 历史不重复显示
`event_kind:compact` 提示，保留原生历史、分页和普通对话记录。

每份原生快照先按实际显示范围确定回合计划，延迟构建与实时折叠使用同一份计划。
历史和实时区相互接续时，有共同身份的过程段保留各自的手动展开状态。
原生增量让回合重新运行时，已移出折叠段的记录立即恢复正文。验收见
[折叠与落盘接续](../tests/sdk_turns_browser.py) 和 [原生增量恢复](../tests/presentation_browser.py)。
原生实时工具组按稳定身份原位更新。Droid 的折叠工具组只构建可见的尾调用，
其他调用在展开时分批构建，尾调用交接保留参数等手动展开状态。
[实时工具组回归](../tests/sdk_progress_browser.py)覆盖长工具组追加、拆分、合并和草稿编辑。

DELTA（BUG-20261121-111133-589aa4）：八种 SDK 共用回合进度底栏。Claude、CodeBuddy
使用原生流式内容块，Grok 和 Kiro 使用 ACP 的思考／回复增量，Droid 使用正文／思考
增量及工具回执，OpenCode 使用原生未结束的消息片段，Agy 使用当前回合的 ACTIVE 步骤。
有对应事件时显示「思考中」「执行工具」或「生成回复」，审批、问答、压缩、重试和停止
等待优先。如果只知道会话忙碌，显示「处理中」。普通 CLI 继续使用已有读屏与历史状态。
底栏详情按当前回合显示已观测耗时、可见思考／回复的字符数及有证据的工具名称。
宽屏直接显示一项数字，窄屏点开状态查看。字符数按合并后的文本计，排队输入、工具输出及
过往回合不计。刷新从快照恢复。对话区沿用无边框的「思考记录」和展开入口，Codex 的
原生摘要叫「思考摘要」，工具与计划仍按各自类型展示。验收见
[七来源回合进度](../tests/sdk_progress_browser.py) 和 [Codex](../tests/codex_sdk_bubbles_browser.py)。

DELTA：四来源的 `last_turn` 与运行实例状态独立；原生中断、失败和未完成结果在
重开时继续显示，不能因实例闲置而改成成功。Grok/Claude 的 `runtime_error`
只补充实例退出原因，不覆盖已收到的回合结果；无结果时标记未完成。
Grok `retry_state` 与 OpenCode 最新 assistant 的 `retry` 进入状态栏，输出恢复或
回合结束后清除；压缩通知/记录只更新状态与上下文，不生成系统气泡。
历史与 live 只按原生身份对齐：Claude UUID、OpenCode message ID、Agy step index、
Grok prompt index。缺少可关联身份时保留历史，不使用相同文本推测边界。
Grok 普通 ACP prompt 尚未提供与 chat_history prompt index 的可靠关联，不能把
网页 request ID 或同文匹配冒充该身份，也不据此宣称已验证原生消费。

历史和 live 的用户消息共用按能力开放的顶部操作栏；Grok/OpenCode 还提供对话回退。
操作使用该消息的原生身份，成功后追加原输入并保留已有草稿，不自动发送。
分支和回退先弹窗确认；取消保留当前会话及草稿，不发起原生变更请求。
Claude 仅分支，Agy 不显示未经原生支持的会话动作。`/new` 打开共用新建弹窗；
`/rename 名称` 走原生改名；无参数时复用改名弹窗，取消、缺能力或失败保留输入。新建 SDK 模型目录与已打开
会话使用同一原生来源；无 UID 查询不创建会话或模型回合。

Grok `model_changed.model_id/reasoning_effort` 和 configOptions 更新有效选择；
OpenCode 读取原生 session model/variant，Claude 使用 init/assistant 与控制回执。
Agy 保留 init/原生历史模型证据和下一轮设置，未知的有效 effort 不伪造回读。

网页离开、SSE 断开或切换视图不取消已接受工作；重开取桥接快照，不重发输入。
SDK 实时流占用连接时，落盘历史由增量轮询同步。只有原生历史可读、实时流关闭或
切回普通对话时，当前会话通过历史 watch 接收新增记录。
[双标签页回归](../tests/sdk_multitab_browser.py)覆盖发送与撤销。

五种 SDK 的模型、强度、模式、权限、Fast、服务档位和原生代理选中后立即调用本来源设置接口，
不等待发送正文。HTTP 回执早于原生通知时保留所选值，禁用设置与 SEND，确认后恢复；
失败回到已确认值并保留草稿。普通发送、排队及 Codex 立即引导不携带选择器的旧模型/强度覆盖。
已经执行的原生步骤不回溯更换。Agy 立即保存会话设置，前台就绪后的下一条输入
通过原生 Connect 接口切换目录中的模型/强度档位，保留原进程和后台任务；前台仍在
执行时先排队，权限模式等不能在线应用的设置仍等待完整回合结束。覆盖：
[Codex 排队与设置](../tests/codex_sdk_model_queue_browser.py)、
[四来源选择与设置](../tests/native_sdk_selection_browser.py)。

同一会话再次打开时，SDK 历史跟随新的读取请求；已被替代的旧请求取消不显示
历史错误，也不覆盖新请求成功得到的内容。
提交 ID 和明确的重试/撤销操作 ID 保存在私有输入账本，完整节点重启后的
原生任务恢复边界仍见各来源合同。
新建回执保存在私有 `native-sdk-sessions.json`，同一创建请求可恢复其 UID/SID。
DELTA（BUG-20261020-155723-71869d）：四种原生 SDK 的新建回执缺少时间字段时，
在创建成功时补齐并持久保存创建／排序时间，刷新及重试不重新计时；原生记录出现后
沿用各来源读模型的活动时间。[新建列表回归](../tests/sdk_create_list_browser.py)
覆盖节点与 Hub 上新建空会话、刷新及首次发送。尚未进入原生列表的 CodeBuddy、
Droid 会话也从创建回执恢复。可打开会话链接，或从首页恢复上次选中的会话。
持久排队准入后沿用既有 SEND 回执及草稿修订规则，服务端持久清除本次提交字段；
响应丢失或立即刷新不恢复已发送的输入，发送期间的新编辑仍保留。
原生记录进入 inventory 后，回执停止充当侧栏待落盘行，后续原生删除不会复活它。
DELTA（BUG-20261125-154646-6c656a）：单个会话、批量和会话树删除在移除原生记录前，
用删除时核实的原生身份持久更新创建回执，页面在确认删除后立即清理缓存中的回执。
节点启动时用已完成的回收站清单补齐旧回执。

## HTTP 与事件

所有请求均由节点校验所选 UID/agent 对应的 inventory 身份。Hub 沿用 UID
命名空间和单节点代理；新建使用 `_node` 指定节点。

创建子会话时，已有父会话 UID 的脚本在 `POST /api/native-sdk/create` 正文中传
`launch_parent_uid`，继续用回执的 `uid` 投递。使用原生 SID 时，改用
`POST /api/native-sdk/create?identity=sid` 并传 `launch_parent_sid`，后续投递给
`POST /api/native-sdk/turn?identity=sid` 时传回执的 `sid`。
只换字段名会漏掉显式父级。跨节点示例和参数限制见[创建时指定父会话](metadata.md#创建时指定父会话)。

| 接口 | 输入与行为 |
| --- | --- |
| POST `/api/native-sdk/create` | `{source, request_id, cwd, create_cwd?, model?, effort?, launch_parent_uid?, no_parent?}`。原生创建，返回会话身份、session 与能力 |
| POST `/api/native-sdk/open` | `{uid, agent?}`；恢复原生会话，返回能力 |
| GET `/api/native-sdk/events?uid=&agent=` | SSE `sdk` 事件：原子快照与订阅，之后持续发布快照；可带 `snapshot_delta=1` 接收首次快照与后续增量；滞后时要求重连 |
| POST `/api/native-sdk/turn` | `{uid, agent?, request_id, text, attachments?, quotes?, model?, effort?}`；先持久排队再调用原生 |
| POST `/api/native-sdk/stop` | `{uid, agent?}`；取消待投递输入并停止所选桥接，保留原生历史和共享服务 |
| POST `/api/native-sdk/interrupt` | `{uid, agent?}`；原生中断，只针对桥接所属任务 |
| POST `/api/native-sdk/respond` | `{uid, agent?, key, result}`；回答该会话仍未解决的原生审批或问题 |
| POST `/api/native-sdk/models` | `{uid, agent?}` 或新建前的 `{source, cwd?}`；原生模型目录，Hub 加 `_node` |
| POST `/api/native-sdk/rename` | `{uid, title, request_id}`；Grok/Claude/OpenCode/Kiro/Agy 原生改名 |
| POST `/api/native-sdk/usage` | 原生 Token/上下文；Agy/Claude/Kiro/Droid 合并已有 quota；`refresh:true` 仅查询本来源 |
| POST `/api/native-sdk/settings` | 来源自己的模型/effort/模式/权限/Fast；OpenCode `native_agent` 与身份字段 `agent` 分开 |
| POST `/api/native-sdk/fork` | Grok/OpenCode/Claude 原生分支，返回稳定身份；成功网页回执持久化、Hub 命名空间处理 |
| POST `/api/native-sdk/compact`、`shell` | 按 capability 走原生操作；mutation 带 request_id |
| POST `/api/native-sdk/queue_cancel`、`queue_retry` | 本地队列撤销/重试，`id` 以 bridge: 开头；未知结果须 confirmed:true；操作带 request_id |
| POST `/api/native-sdk/queue_steer` | Kiro/Droid/Agy `{uid,id}`；将未投递的桥接队列项原子转为引导（Kiro 仅纯文字，Droid/Agy 保留已发布附件引用），复用投递身份，重复操作返回原记录 |
| POST `/api/native-sdk/queue_update` | OpenCode 未投递 inbox 显式 steer；其 queue_cancel 仍只撤销原生未投递项 |
| POST `/api/native-sdk/steer` | Grok/Kiro/Droid/Agy 显式原生引导，独立 request_id；不进入普通 FIFO，不把接收回执当消费 |
| POST `/api/native-sdk/revert`、`unrevert`、`revert_commit` | OpenCode 对话-only stage/撤销/永久提交，固定 files:false |
| POST `/api/native-sdk/rewind_points`、`rewind`、`billing` | Grok 原生选择点、conversation_only 回退和额度 |
| POST `/api/native-sdk/agents`、`commands`、`command` | OpenCode 原生目录与命令；不把命令伪装成普通提示词 |
| POST `/api/native-sdk/discard` | `{uid}`；释放未落盘创建回执，保留原生历史；能力与拒绝条件由来源声明 |

普通操作响应为 `{ok, raw, ...原生桥接结果}`，创建结果直接位于顶层。
SSE 包为 `{seq, type:"snapshot", raw:{session_id,running,items,requests,...}}`。
队列更新另发 `{type:"input_queue",raw:{input_queue:[...]}}`，不改变原生 seq；
首快照与队列订阅原子取得，普通原生快照也附带当前 input_queue。
DELTA（BUG-20261119-000133-abcaed）：浏览器在普通发送收到持久入队回执后，
若一秒内仍未见该提交的队列记录或实时正文，就重新订阅 SDK 快照。
SDK 事件与心跳均可维持连接，三十秒无活动时自动重新订阅。
恢复使用原会话和草稿，不重发输入，也不把入队判为原生消费。
消息及请求有稳定 ID；工具参数、输出、错误和审批选项经原生协议保留。
快照不会推进历史分页的 live checkpoint，也不会自动补齐省略的中间历史。
SDK 连接错误显示原生原因并保留草稿；再次点击已选 SDK 按钮重试打开。

Agy headless 没有审批回答协议，按 CLI 自身策略允许或软拒绝；界面不伪造批准。
Grok、Agy、Claude 的独立 TUI 不能像 Codex daemon 那样共享实时上下文；
桥接报告原生占用冲突，不结束或接管独立 TUI。OpenCode 共享服务与 standalone
运行时的边界见其合同。

网页未知 slash 保留输入并说明；`/usage` 与聊天发送分开。原生操作失败/不支持
明确显示，不自动放宽权限。用量详情区分累计 Token、步骤用量、上下文估计和
额度窗口；不可用的实验接口保留旧值与错误。创建/分支回执持久化不意味着所有
在途操作具有跨进程 exactly-once 保证。

## 持久输入与失败恢复

DELTA：有 state dir 时，`native-sdk-inputs.sqlite` 按记录保存原始提交、可信发布后的
实际输入、投递 ID、准入结果与重试回执。启动只加载在途／恢复中的记录；完成回执
按提交 ID 查询，不常驻队列。每次状态变更只提交该条记录，返回结果不保存
`raw.items/subtasks` 历史副本。正文恢复、原生执行结果及去重身份保持原语义。
旧 `native-sdk-inputs.json` 一次性导入，事务提交后移除；中断后重跑不覆盖新记录。
目录/文件保持私有，无 state dir 时用内存数据库；账本不改写原生 transcript。

有请求 ID 的创建会在调用原生提供方前保存首次发起证据或续写目标。服务用来源、
Kiro 账号范围、目录和请求 ID 核对创建回执。取得子会话身份后，归属写入元数据，
再移除这条创建上下文。两次写入之间发生重启时，后台会根据已有回执完成元数据写入。
跨机证据迟到和显式解除的行为见[附属元数据](metadata.md)。

Grok/Agy/Claude 按所选 UID/agent 串行调度，前一任务、审批或问题未结束时继续排队。
OpenCode 保留原生 inbox 的 queue/steer 语义，本地账本只跟踪未确认准入。
网页区分 preparing、queued、sending、failed 和 unknown。原生接收回执使发送
进入 completed；completed 只表示发送结束，不代表任务成功。消费回显独立记录：
Agy 的关联 user_input、Claude 的真实 user UUID 回显和 OpenCode 的已消费消息
提供 observed 证据；没有回显的来源仍保留 unverified，不影响已确认的发送完成。

DELTA：输入账本的 `runtime_state` 单独跟踪 observing／recovering，保持原生订阅
及恢复租约；原生忙碌或等待审批时阻止下一条 FIFO 投递。回合完成、中断、模型错误、
进程退出及恢复失败只更新运行结果，不把已发送输入退回 failed／unknown，不要求
移除旧发送记录才能继续。执行错误保留在原生 last_turn／状态详情和账本 runtime_error。
旧账本中带接收回执或消费证据的 failed／unknown 自动归为发送 completed，错误转入
runtime_error；保留正文、投递身份和去重记录，不重发，不推断任务成功。

只有发送前失败或明确的发送拒绝属于 failed；尚未取得接收确认的断线等结果属于
unknown，并阻塞后续投递。独立宿主恢复按原投递 ID 核对回执，成功则完成发送，
无法确认则继续 unknown，绝不自动重发。已发送工作的恢复属于运行阶段。
明确重试生成新的原生投递 ID，原始提交 ID 保持去重；同一个重试操作 ID 不重复执行。
未知投递重试前要求核对历史并确认重复风险。移除未知记录只解除本地阻塞，不停止
原生任务；停止须显式中断。
“恢复文字”追加到当前输入框，保留新编辑；附件/引用仍由已有草稿与发布路径管理。
Grok 引导单独记录，不会在重启或失败后变为普通输入自动重试。

排队及已接受工作持有原生订阅，避免闲置回收误杀任务。Grok/Claude 无订阅、任务、
审批和原生控制等活动后经过十分钟才回收桥接子进程，重开恢复相同身份且不重发输入。
Grok 尚未证明终结的引导和已观测后台任务保持租约；各来源的细节见其合同。


## SDK writer evidence

`sdk_common::writers` 只为 SDK 准入采集进程参数、父子关系、cwd 和指定文件的持有者，
不提供通用进程列表或控制能力。适配器保留各自 SID、共享原生服务与文件占用语义；
未知 cwd 不等于所有目录，未知 SID 不成为所有会话的锁。自有 PID 与多层后代排除，
父进程启动时间晚于子进程时不把重用 PID 当成自有祖先。

Linux 使用 proc；Claude/CodeBuddy 额外保留原有 procscan 的环境和文件证据。
macOS 使用 `KERN_PROCARGS2` 的 argv（不读取环境内容）、libproc 启动时间和 lsof 的
cwd/文件字段。Windows 使用 CIM 的命令行/父 PID、只读 PEB cwd 和 Restart Manager
指定文件查询；不调用 shutdown/restart，不取 debug privilege。cwd 的 PEB 布局按
64 位/WOW64 查询；无法读取时保留未知，不伪造目录。Kiro ACP 只使用进程实际打开的
原生诊断日志和晚于进程启动的 SID 证据，Windows 从 launcher HOME（否则当前 HOME/USERPROFILE）的 `.kiro/logs` 定位候选日志。
采集失败显示错误；采样不是原生排他锁，不能阻止检查之后新启动的独立 CLI。

平台接口依据：[CIM Win32_Process](https://learn.microsoft.com/en-us/windows/win32/cimwin32prov/win32-process)、
[Restart Manager 文件查询](https://learn.microsoft.com/en-us/windows/win32/api/restartmanager/nf-restartmanager-rmregisterresources)。
浏览器验证：[公共占用准入](../tests/sdk_writers_browser.py)、
[Kiro](../tests/kiro_sdk_browser.py)、[OpenCode](../tests/opencode_sdk_browser.py)。

浏览器在 SDK 事件流上选择 `resume=1`。节点用 SSE 的 `id` 标记已发送的
SDK 事件；同一面板断线后通过 `cursor` 提交最后应用的 ID，沿用相同快照增量基线。
节点保留近期事件（至多 256 条、1 MiB）和短暂断线的订阅（约 45 秒）。
能衔接时按顺序补发遗漏事件，以 `resumed` 确认完成。游标过期、服务重启、
基线丢失或会话不匹配时重新从完整快照开始。首次打开、刷新或切换面板取得
完整快照。缓存上限只影响重放，实时传送的大事件仍完整送达。心跳不占用重放窗口。
