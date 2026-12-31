# CodeBuddy 原生 SDK 桥接

`codebuddy_sdk::Bridge` 使用 CodeBuddy 的持久双向 `stream-json` 子进程，不发送 PTY 按键，
不写原生 JSONL。历史由 [CodeBuddy 读模型](codebuddy.md)提供；配置持久 state dir 时由
[独立 SDK 宿主](sdkhost.md)持有原生进程，桥接快照和待回答请求可跨节点服务重启恢复。
结构沿用 [Claude SDK](claude-sdk.md)，下面只记录与它不同的、已用真实 2.175.0 核实的协议事实。

## 启用与接入

- `new(&Config, CancellationToken)` 只读配置：需要 `roots.codebuddy` 和唯一的 `codebuddy`
  launcher profile，否则返回 `None`。使用 profile 的 `executable`、固定 `args`、`env`。
- 原生配置目录：profile 的 `CODEBUDDY_CONFIG_DIR`，否则取根（目录名必须是 `projects`）的父目录，
  两者必须与配置的根一致。桥接不导出该变量，也不改写配置。
- 启动 argv：`--input-format=stream-json --output-format=stream-json --verbose
  --include-partial-messages --replay-user-messages`，新会话 `--session-id <sid>`，
  已有文件 `--resume <sid>`（工作目录必须是会话原 cwd），可选 `--model`、`--effort`。
  不带 `--print`，权限请求默认以 `can_use_tool` 控制请求到达。

## 方法与能力

| method | 原生操作 |
| --- | --- |
| `create` | 生成 UUID 和路径派生 UID，不启动 CLI、不写文件；相同 `request_id` 返回同一回执 |
| `open` | 启动或复用持久 CLI，发送 `initialize`（带 `askUserQuestion` 能力） |
| `turn` | 写入 `{type:user,session_id,message:{role,content}}`；相同 `request_id` 只发一次 |
| `steer` | 活动实例使用 `{subtype:"steer",session_id,client_user_message_id,content_blocks}`（2.189.0）。仅同一 SID 且 `steered:true` 确认原生缓冲，正文以原生回显为准。版本不支持、已空闲或被拒时保留草稿 |
| `interrupt` | `{subtype:interrupt,session_id}`；实际结束由后续 `result` 更新 |
| `respond` | 回送 `control_response`；审批 `{allowed,updatedInput,tool_use_id}`，拒绝 `{allowed:false,reason,interrupt,tool_use_id}`（与 Claude 的 `behavior` 不同） |
| `models` | `initialize.response.models`（`id/name`），强度为固定六档 |
| `settings` | 权限模式 `set_permission_mode`、模型 `set_model`、强度 `set_config {reasoningEffort}`，均带 `session_id`；必填 `request_id`，相同请求不重放 |
| `fork` | CLI `--resume <源SID> --fork-session --session-id <新SID>`；按消息分支随后执行新会话的原生对话回退 |
| `revert` | `rewind {user_message_id,scope:"Conversation"}`；先只读 `dry_run` 核对原生检查点，成功须有 `canRewind/historyRewound` |
| `discard` | 仅空闲时释放桥接运行时与未落盘回执，保留历史 |

`rename`、`compact`、`usage` 均不提供：CLI 没有对应控制请求，stream-json 中的
`/rename` 会被当作普通提示词交给模型（已实测），因此桥接明确返回 `codebuddy_sdk_unsupported`，
不把命令文本发给模型。`fast_mode`、MCP elicitation、user dialog 均不支持。
原生子代理可从主会话打开[只读记录](codebuddy.md#原生存储)，发送和停止仍属于主会话 SDK。
`shared_tui:false`：无法加入独立 TUI 正在使用的运行时；Linux、macOS、Windows 在首次连接和每次发送前
检查 SID 与完整原生文件持有者，排除 SDK 自有进程及后代，冲突返回 `codebuddy_sdk_session_busy`，
不接管、不发信号。SDK 运行期间启动同一会话的 CLI 返回 `sdk_session_busy`。
DELTA：macOS/Windows 通过[公共占用采集](native-sdk.md#sdk-writer-evidence)后可恢复已有会话；
不增加同 cwd 或未知身份的全局拒绝。

DELTA（2.182.0）：分支和回退已接到消息按钮及网页命令；必须空闲、指定原生用户 ID 与 `request_id`。
回退只改对话，不恢复文件；没有原生检查点时显示原生错误，不伪造回退点。初始化回执先于恢复完成，只读预检可等待 `No active session`，写操作结果不确定不重发。
分支继承的记录仍可带源 SID，原生 `session-meta` 确认新路径身份；回退以 `resend-fork-notice.parentId` 标记保留分支，历史和搜索只投影当前祖先链。
原生追加日志全部保留，桥接不裁剪或改写它们。持久操作回执及清空的实时投影随服务重启恢复。

## 协议事实（2.175.0 基础协议、2.182.0 历史操作实测）

- `initialize` 响应含 `models`、`commands`、`currentModelId` 和 **`account`（含登录令牌）**。
  桥接只读取 `models`；账号字段不进入快照、检查点、日志或浏览器。
- `system/init` 在每次运行开始时发出（首条用户消息之后），`session_id` 与 `--session-id` 一致。
- DELTA（BUG-20261121-015748-3bae52）：原生 `Agent` 工具启动子代理时，主进程 stdout
  也会发出带子代理 SID 的 `system/init`。确认主会话身份后，桥接按 SID 丢弃异会话帧，
  主回合继续运行。异会话帧不能写入主会话投影、更新设置、发起审批或结束主回合。
  初次绑定仍校验主 SID 和 cwd，确认状态随检查点恢复。
- DELTA：重开已退出的运行实例时，上一实例的传输错误从当前状态移出。已接受输入而没有回合结果时，
  错误原因保存在 `last_turn`，状态栏显示上一回合未完成，允许发送新回合。重附着已完成初始化、
  仍在回放旧历史的健康实例时，旧检查点遗留的上一实例传输错误按同样规则归档。
- 恢复原生输出时，桥接按读取批次推进投影和检查点。读过附着时已经存在的输出后即可发布快照，
  后续输出继续增量跟进。普通输出合并发布，控制回执仍即时处理并落盘。
- 恢复时 CLI 在 `initialize` 之后把**整段历史**重放到 stdout（`system/init`（`model:"unknown"`）、
  历史 `user`/`assistant` 帧以及每轮一个 `result`）。历史属于读模型，桥接在 `replaying`
  期间丢弃这些帧（仍处理控制消息），直到已接受回合引出模型不是 `unknown` 的下一条
  `system/init`。`replaying` 写入检查点，重启后同样生效。
- `--replay-user-messages` 回显的 `user` 帧 `uuid` 由 CLI 生成，**不保留**客户端 `uuid`。
  桥接把回显按文本 FIFO 对应到最早未确认的已接受输入，写入 `native_id`（等于原生记录 `id`）
  并标 `native_echo:true`；此后输入账本的消费证据为 `native_echo && request_id == delivery_id`。
- 流式帧（`stream_event`）、`assistant`（每块一帧，共享 `message.id`）、`result`
  （`usage`、`modelUsage`、`total_cost_usd`）与 Claude 同形，投影共用同一实现。
- `set_model`、`set_config` 实测不修改 `~/.codebuddy/settings.json`；强度对后续请求的实际影响
  只验证了 CLI 接受（`updated` 回执），没有独立观察模型请求。
- 未观察到 `session_state_changed`、`control_cancel_request`、`get_usage` 等 Claude 专有帧。

## 只读后台工作（2.187.0）

原生 stream-json 的 `task_started` 来自各会话的后台注册表，后续
`task_updated` 和 `task_notification` 可证明任务结束。SDK 只在原生
`session_id` 和顶层 `tool_use_id` 一致时显示 Bash、PowerShell 或 Monitor。
旧帧缺少所有权证据时不纳入根列表。

Unix 上，非管道执行可能在 CLI 的原生临时目录为会话和任务分别保存 stdout 与 stderr。
已观察的当前任务和确实存在的原生文件允许按需读取最近 64 KiB。两个流独立呈现，
次序不能还原；截掉的开头无法从此视图补读。浏览器通过选中会话和任务 ID 请求，
快照只发布日志可读状态。退出后不继续读取旧 SDK 实例。独立 TUI shell 任务、未证实的
子代理日志、纯管道输出与 Windows 日志均没有此读取能力。

普通对话可只读默认项目目录下的 `.codebuddy/scheduled_tasks.json`。只有显式
`sessionId` 与选中主会话一致、启用且未过期的未指派任务才归属该会话。内存定时器和
项目配置目录覆盖不在此读取路径中。浏览器显示原生创建时间及 Cron 表达式；
文件缺少预计触发时间时不计算本地估计。查看命令和定时器不启动 CLI、不发送模型输入。

这些形状来自[官方 CodeBuddy Code 2.187.0 npm 包](https://registry.npmjs.org/@tencent-ai/codebuddy-code/2.187.0)。
假 CLI 的 Chromium 回归覆盖顶层任务、子代理隔离、空输出与增长、截断、执行结束、
以及同一项目下持久定时器的会话归属和独立刷新。

## 验证状态

[codebuddy_sdk_browser.py](../tests/codebuddy_sdk_browser.py) 用复现上述协议的假 CLI
（[codebuddy_sdk_fixtures.py](../tests/codebuddy_sdk_fixtures.py)）覆盖：读模型列表和历史、
设置立即生效且不发模型提示、发送／去重／历史与实时对齐、关页后继续与停止、审批允许／拒绝／
问题回答、令牌不外泄、创建的目录命名、不支持的控制、子代理流隔离、子代理记录导航与实时更新、
同 SID 独立进程冲突、节点重启重附着。
真实 2.175.0 的证据来自隔离探测（`glm-5.3-flash`，临时工作目录）：审批和问题回答、中断、
恢复重放、目录命名；假 CLI 与真实 CLI 的结果分别记录，真实 CLI 套件尚未纳入仓库。
