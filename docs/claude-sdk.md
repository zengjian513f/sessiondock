# Claude 原生 SDK 桥接

`claude_sdk::Bridge` 使用 Claude Code 的持久双向 `stream-json` 子进程，
不发送 PTY 按键，不模拟 Codex app-server，不写原生 JSONL 或只读镜像。
普通历史仍由现有 Claude read-model 提供；统一由
[独立 SDK 宿主](sdkhost.md)持有原生进程，桥接快照及待回答请求可跨节点服务重启恢复。

## 启用与接入

- `new(&Config, CancellationToken) -> io::Result<Option<Arc<Bridge>>>`
  只读取配置，不执行 CLI。必须同时配置 Claude 原生根和唯一的 Claude launcher
  **profile**；只有 root、只有 fixed adapter 或没有 Claude profile 时返回 `None`。
- 使用 profile 的 `executable`、固定 `args`、`env` 和 `env_remove`；
  不使用 TUI 专用 `new_args/resume_args`。清除 launcher 已定义的会话血缘变量。
  CLI 启动失败在具体请求中返回错误，不假装 SDK 已连接。
- 原生 root 必须是 `CLAUDE_CONFIG_DIR/projects`，CLI 启动时将
  `CLAUDE_CONFIG_DIR` 使用 profile 中与 root 对应的目录，未配置时从
  `projects` 父目录推导；支持 root 的原生目录软链接。这是关联原生身份的必要条件；
  不支持把任意镜像根当作 Claude 可写原生根。配置不会被改写。
- facade 调用 `call(method, target, input)`，其中已有会话的可信 target 为
  `{uid,session_id,cwd,agent}`；create 为 `{source:"claude",cwd}`。
  `open/create` 的返回值含 `session_id,cwd,capabilities`；create 还含
  `uid,session`，交给共享服务保存 pending 列表与草稿身份。
- facade 负责 inventory 授权、pending 回执解析、HTTP/Hub 路由、SSE 心跳及
  broadcast lag 后重新订阅。此模块不改 `lib.rs`、AppState 或共享 HTTP/UI 文件。

公共方法：

| method | 原生操作及返回 |
| --- | --- |
| `create` | 生成 CLI 原生 UUID 和路径派生 UID；不启动 CLI、不创建目录或 JSONL。相同 `request_id` 与相同输入返回同一回执 |
| `open` | 启动或复用本桥接拥有的持久 CLI，等待 `initialize`；已有文件按**完整原生路径** `--resume=…` 恢复，避免跨项目同 SID 搜索歧义 |
| `turn` | 把 `{type:"user",uuid,session_id,message:{role:"user",content:text}}` 写入原生 stdin；返回 `{accepted,request_id,session_id,message_id}` |
| `steer` | 活动实例的 stream-json 用户帧带 `priority:"next"`，原生可在工具步骤之间吸收输入，临近结束时也可能另起一轮。沿用当前模型，不中断任务，不为补充输入额外等待一条 result，写入回执不代表消费 |
| `interrupt` | 原生 `{subtype:"interrupt"}` 控制请求；回执说明原生控制已确认，实际结束由原生 result/state 事件更新；保留原生 `still_queued` 等结果于 `raw` |
| `respond` | 按原生 request ID 回送一条 `control_response`；已取消或已回答的卡片返回 request-gone 错误 |
| `models` | 使用 `initialize.response.models`；保留原生字段并添加 `id/name/efforts` 对应 `value/displayName/supportedEffortLevels`。无 uid 时优先复用已打开会话或 `<SESSIONDOCK_STATE_DIR>/models/sdk-claude.json` 持久缓存；仅首次未命中或显式 `{refresh:true}` 时启动仅初始化的临时原生进程查询并清理该进程 |
| `discard` | 仅空闲时释放桥接运行时与 pending create 缓存；已停止的创建回执可直接丢弃，无需重启 CLI；保留所有原生历史 |
| `settings` | 显式更新 `permission_mode/fast_mode/model/effort`；逐项等待原生确认，仅更新进程级设置。必填 `request_id`；相同请求不重放已尝试的控制 |
| `usage` | 查询 `get_context_usage {detail:"summary"}` 和实验性 `get_usage {skip_behaviors:true}`；失败按字段降级并保留最近有效数据 |
| `compact` | 将原生 `/compact` 作为 user 命令写入 stream；必填 `request_id`，重试不重复提交。接受不等于完成，进度与结果来自原生事件 |
| `rename` | 原生控制 `{subtype:"rename_session",title,source:"host",session_id}`；不模拟模型输入，不重写 JSONL |
| `fork` | `request_id` 必填；全会话冻结当前原生主链 tail，`before` 接原生 user UUID 并冻结其 parentUuid。返回新 UID/SID、session 和可信 `sdk_fork` 计划；重试不会重复派发未确认操作 |

`turn` 的模型变化通过原生 `set_model`，effort 通过原生
`apply_flag_settings {settings:{effortLevel}}`。首次启动的选择用
`--model/--effort`。不改日常默认值、不配置 fallback、不自动批准。
多个接受的输入交给 Claude 自己的 streaming input 队列；桥接不添加输入长度、
行长、总量或排队数量拒绝规则。相同 `request_id` 在本桥接进程生命周期内
只发送一次；断线和不确定的写入结果不自动重放。

图片与普通文件统一使用 SessionDock 附件发布后的文本路径引用，`turn` 发送字符串
正文。已移除原生 image/base64 内容块转换；客户端直接提供图片字段不授予文件访问权。

## 快照与回答

恢复已有会话时，SDK 模型栏在原生 `system/init` 或回答报告模型前显示 read-model
确认的最后一个主会话模型，并标注“上次使用”；忽略 `<synthetic>` 和子代理记录。该历史证据只用于显示，
不会变成 `--model` 或 `set_model`，原生实时模型到达后优先显示实时值。
没有历史或实时证据时仍显示“选择模型”，不从模型目录推测默认模型。

主会话订阅 key 是完整 `target.uid`。`uid+":"+agent` 保留为共享 facade 的
子代理命名约定，但 Claude 不支持独立恢复子代理 transcript，明确返回
`claude_sdk_unsupported`，`subagents:false`，不会误发给父会话。

`subscribe(key)` 在同一把状态锁里建立快照和 broadcast receiver。每次变更广播
完整快照，序号单调递增：

```json
{"seq":1,"type":"snapshot","raw":{"session_id":"native-uuid","running":true,"items":[],"requests":[],"model":null,"effort":null,"error":null,"capabilities":{}}}
```

消息包含 `id,role,content,text`；`text` 兼容现有 `renderMessage`。
文本和 thinking 的稳定 ID 使用原生 API message ID 与 block index，
工具用原生 tool-use ID；完整 assistant 帧到达后补充 `native_id`（JSONL UUID）。
发送的 user UUID 直接作为实时 ID，便于普通历史对账。
只有实际收到原生 user 回显才标记 `native_echo:true`；乐观消息不能充当输入已消费证据。
工具参数保留于 `input/native_block`，参数碎片在流中累计，工具结果和
`is_error` 保留于同一工具消息的 `result`；不会把失败工具当作成功回答。

`can_use_tool` 映射为审批卡，`AskUserQuestion` 映射为问题卡，保留完整原生
`input/questions`、tool-use ID 和请求内容。原生取消请求会撤掉对应卡片。

- 审批：`respond {key,result:{behavior:"allow"}}` 或
  `{behavior:"deny",message?:"…"}`。allow 仅批准该次原始工具输入；
  不持久化 permission suggestions，不创建统一允许规则。
- 问题：`respond {key,result:{answers:{"原生问题全文":"回答"}}}`，
  写入原生 `updatedInput.answers`。多选按 Claude 的字符串答案约定由 UI 组合；
  不把自由文本或缺失回答冒充 allow。问题也可以明确 deny。
- MCP `elicitation` 保留 form 的 `requested_schema/property_order` 和 URL 模式的
  `url/elicitation_id`。显式回答 `{action:"accept"|"decline"|"cancel",content?:{…}}`；
  form accept 必须有对象内容，不把空回答或取消解释为许可。
- `request_user_dialog` 只支持官方 `refusal_fallback_prompt`，initialize 只声明该种类。
  保留 `originalModel/fallbackModel/guidanceText`；显式回答
  `{behavior:"completed",result:"retry_fallback"|"edit_prompt"|"cancelled"}` 或
  `{behavior:"cancelled"}`。原生 `retractedMessageUuids` 仅在回答或取消后撤去，
  不在收卡时删除。未知 dialog kind 不自动回答或取消，由原生 deadline 处理。
- initialize 返回的 pending permission/dialog 请求与实时请求按同一 request ID 对账。
  OAuth 回调、MCP SDK server 及其他控制请求仍未实现；其他控制明确 unsupported。

## 用量、状态与设置

`raw.usage.tokens` 给出 `input/output/reasoning/cache.read/cache.write/total_tokens`；
`reasoning` 已包含在 output 中，不再加进 total。缺少 thinking 统计时为 null。
恢复旧版原生历史时，已有 thinking 字段也可能只覆盖记录过该字段的部分回合。
`result.modelUsage` 与 `total_cost_usd` 是跨 streaming turns 的原生累计估计，
每次覆盖，绝不逐 result 累加；`result.usage` 只作为最近一轮主循环统计保留。
crash/startup error 携带的占位零累计不会抹掉已观测的有效累计，原始错误统计单独保留。
原生累计数据到达前，同一 API message ID 的多个 assistant block 合并计数，
不重复计入。`model_usage` 保留原生模型细分，成本是估计而非账单。

`raw.usage.context` 使用原生 summary 的已用 tokens、有效窗口和百分比，
明确标注最近响应与本地估计；不拿会话累计 tokens 当上下文。
open、result 和 compact boundary 后刷新；手动 usage 也可刷新。
实验性 get_usage 不可用、账号无计划额度或查询失败时不伪造零值，
`usage_errors` 保留失败原因，最近有效上下文和额度仍可查看。
`rate_limit_event` 保留本来源窗口、利用率、重置时间与 overage 信息；
`api_retry`、`status.compacting` 和 `compact_boundary` 分别投影重试、压缩进度及结果。

权限通过 `set_permission_mode`，Fast 通过
`apply_flag_settings {settings:{fastMode}}`；不写日常配置、不自动放宽权限。
`raw.settings` 记录原生确认的选择，并保留 `fast_mode_state/fast_mode_disabled_reason`，
不能把 Fast 选择已接收解释为账号或模型一定可用。

## 生命周期与限制

启动 argv 在固定 profile 参数后追加 `--print --input-format stream-json
--output-format stream-json --verbose --include-partial-messages
--replay-user-messages --permission-prompt-tool=stdio` 和精确身份。
stdin 在每个 result 后保持打开。HTTP future 和 SSE receiver 都不拥有子进程，
因此离页、切换会话、刷新和单个 SSE 断开不会结束已接受工作。
按官方 SDK 设置进程内 `CLAUDE_CODE_SDK_READS_SESSION_STATE=1`，
使用原生 session-state 通知区分 result 与仍在执行的后台后续工作。
持久宿主模式下桥接 shutdown 只断开通道；明确停止才清理自己启动的隔离进程组。
未启用持久宿主的开发模式仍由桥接管理子进程。
原生回合错误标记 `error_kind:"turn"`，传输故障标记 `"transport"`；
未确认的断线输入不能自动重放。
stderr 的诊断尾部经过配置/环境中的 secret 值及 token 形态脱敏，
不返回 argv、环境或凭据；原生退出错误（包括 `initialize` 尚未完成的退出）
会附带已脱敏的末条诊断，网页可直接显示 `command not found` 等启动原因。
原生 CLI 的 `SessionStart` 启动钩子在加载 `--resume` 身份前可能使用临时 UUID。
桥接仅丢弃 `system` 的 `hook_started` / `hook_response` 且
`hook_event:"SessionStart"` 的遥测，不读取其输出；消息、控制请求及其余帧
仍要求原生 `session_id` 与选定 SID 一致，不接受另一会话的内容或审批。

能力包括 send、interrupt、respond、approval、question、models、create、resume、
effort、settings、permission_mode、fast_mode、usage、context_usage、compact、rename、fork、fork_before、revert、
mcp_elicitation 和限定种类的 user_dialog；`shared_tui:false`、`subagents:false`。这是独立原生 runtime，
无法加入一个独立 TUI 正在使用的 runtime。Linux、macOS、Windows 在首次连接和每次发送前
检查 SID、完整原生文件持有者及同 cwd 尚未明确身份的裸 Claude 进程，排除本桥接的
进程树。Linux 保留 procscan 的既有证据；其他平台使用[公共占用采集](native-sdk.md#sdk-writer-evidence)。
发现冲突返回 `claude_sdk_session_busy`，不接管、不发信号。
DELTA：macOS/Windows 已有会话恢复不再仅因平台返回 unsupported；仍须通过实际占用检查。

进程观察是操作前采样，**不是 Claude 原生跨进程排他锁**，不能阻止另一个
外部 TUI 在采样后启动。共享终端接入不得把本桥接进程当作可强杀的旧 TUI；
需要切换到独立 TUI 时先显式“停止会话”，再选择 CLI 启动；
SDK 运行期间终端接管（包括 force）返回 `sdk_session_busy`，不向桥接发信号。
持久宿主模式将 pending 回执、请求去重、待回答请求与实时快照保存在私有适配层状态，
节点重启复接原进程并补读输出；未确认写入不会自动重发。无持久目录的开发模式
不承诺重启恢复。已存在的原生历史仍可按同一 SID 恢复。
DELTA（BUG-20261024-154228-478a04）：对话空闲、回合完成和离页不回收原生运行时。
后台任务投影仍用于展示状态，不用空任务列表推断进程可以结束。显式停止与原生退出
结束实例；服务重启通过持久宿主重附着，不重放输入。

fork 使用 `--resume=<精确源路径> --fork-session --session-id=<新SID>
--resume-session-at=<原生链UUID>`，全部原生 transcript 写入仍由 CLI 完成。
全会话和按消息 fork 都在接受请求时冻结边界，源会话随后追加内容不会被带入。
`before` 的前驱可以是原生 attachment，不能退成“最后一条 assistant”而丢掉保留回合的尾部。
首条用户消息的 parentUuid 为 null 时，分支没有保留历史，创建空的新原生身份。
CLI initialize 不创建 fork JSONL；首次真实 user 输入才原生落盘，绝不发送虚构输入来触发复制。
未落盘的分支在私有创建回执中保存 `sdk_fork`，重启后从可信回执恢复计划；
只有其原生 JSONL 已存在才改为直接 resume 新 SID。
桥接不自行复制、裁剪或改写源/目标 transcript。
DELTA（2.1.306）：`revert` 调用原生 `rewind_conversation`，传用户 UUID 及页面已看到的末条用户 UUID，
只在空闲时执行；要求原生 `rewound:true`，原生拒绝及不确定结果可见，不自动重发。
它保留 SID 和工作区文件，清空旧实时快照并持久保存回执；原生 `last-prompt` 的显式叶子决定历史，
`leafUuid:null` 和旧版全零 UUID 都表示空对话。后续分支只选当前原生祖先链，不带回已回退后缀。
`rewindFiles` 是独立的工作区文件回滚，本操作不调用它。

新建路径使用 Claude Code 2.1.302 包内 `sanitizePath` 的确切算法：
按 JS UTF-16 把非 ASCII 字母数字替为 `-`，超过 200 个编码单元时取前
200 个并追加 `Math.abs(simpleHash(original)).toString(36)`。
这是原生命名算法，没有新增 cwd 长度限制。最终通过
`crate::sessions::uid_for("claude", native_path)` 生成 UID。
原生会话路径从未被桥接自造文件、重序列化或改写。

## 只读后台工作

SDK 用原生 `background_tasks_changed` 的全量活跃清单更新 `raw.background_commands`。
旧版本没有清单时，只接受明确进入后台的任务及对应的状态更新。按 `run_id` 区分同一任务的不同运行，
迟到的终止通知不会移除新运行。根列表只接入能对应顶层工具调用的 Bash／Monitor，跳过前台、
环境任务和子代理任务；子代理自己的普通记录独立归属。

普通对话以选中 transcript 中配对的 Bash／Monitor 调用和原生启动结果识别任务，使用
`TaskStop`、已归属的终止通知和 Monitor 到期记录移除任务。只有存在当前运行证据才显示在跑的
命令。Bash 启动结果中的日志路径复用该会话原有的文件引用，SDK 界面同样从已落盘历史获取该引用。
路径可以实时跟随；Monitor 只有可证实的命令信息时，仅显示任务信息。结束帧中的
`output_file` 属于终止通知，不能用作仍在运行的日志证据。

Cron 只读归属来自本会话成功的 `CronCreate`、`CronDelete`、`scheduled_task_fire`
记录及 `session_cron_carry` 的延续和结束项。可证实的 `ScheduleWakeup` 结果携带原生预计
时间和实际延迟。周期表达式按原生记录展示，预期触发只使用原生结果里的时间。
项目级 `.claude/scheduled_tasks.json` 的 `createdBySessionId` 记录创建者，
调度器仍可由其他项目进程执行该任务，故它不作为选中会话的定时器来源。读取这些数据不发
`CronList`、模型输入、终端按键或恢复请求。

协议依据为 Claude Code 2.1.332 官方 npm 包、[SDK 任务消息](https://code.claude.com/docs/en/agent-sdk/typescript#sdkbackgroundtaskschangedmessage)
和[原生定时任务](https://code.claude.com/docs/en/scheduled-tasks)。假 CLI 的 Chromium 回归覆盖
活跃清单、迟到的另一运行终止通知、子代理和环境任务隔离、普通对话文件引用及 Cron 结束项。

## 接口证据与验证状态

本节为历史接口证据，保留当时实际型号；当前测试使用 `claude-haiku-5-5` / low。

2026-10-18：本机 PATH 及已配置的 shell 包装器都找不到 `claude`，
因此没有声称验证本机已安装版本。为了核实接口，只在临时目录下载官方
npm Claude Code **2.1.302** Linux 包并执行 `--version/--help`，
另检查官方 Agent SDK **0.3.302** 包及官方 Python SDK 源码。

在临时 HOME、显式 Haiku low 和只返回合成错误的 loopback 网关下，
发送 initialize、effort 更新及 interrupt 控制请求：三者都收到原生 success，
initialize 确实返回 models，首次 user 输入前没有 JSONL。
另在只返回合成 Anthropic SSE 消息的 loopback 网关下发送一条合成 prompt：
实际请求模型确认为 `claude-haiku-4-5-20251001`，收到 user/partial/assistant/result，
SID 全部一致；包含非 BMP 字符且超过 200 个 UTF-16 单元的 cwd 所生成的原生
JSONL 路径与桥接算法完全一致。没有调用真实账号或真实模型，也没有读取或修改日常配置。

2026-10-19，继续使用该官方 **2.1.302** CLI、隔离 HOME 和 loopback 合成模型，
显式 `claude-haiku-4-5-20251001 --effort low`，实际 API 请求模型全部核对一致。
实测 `--fork-session` 全会话和 `--resume-session-at=第二条 user.parentUuid`
分别保留三轮、第一轮历史；后者前驱含原生 attachment。
新帧和目标 JSONL 都使用新 SID，复制的原生消息 UUID 保留，源文件未被 fork 改写。
initialize 后等待仍无目标 JSONL；首次真实输入后才落盘。
另在 fork initialize 后让源原生 CLI 追加一轮，再向分支发送真实输入，
冻结 tail 的分支没有带入后加内容。以上只证明合成模型下的原生协议和落盘行为，
不等于真实账号、工具工作区或文件回滚经过验证。

依据：

- [Claude CLI reference](https://code.claude.com/docs/en/cli-reference)：机器输入输出、恢复、指定 SID、partial messages 和用户回显参数。
- [官方 streaming input 说明](https://code.claude.com/docs/en/agent-sdk/streaming-vs-single-mode)：持久多轮输入、中断和 SDK 控制。
- [官方 Python query 实现](https://github.com/anthropics/claude-agent-sdk-python/blob/main/src/claude_agent_sdk/_internal/query.py)：initialize、control_request/response、can_use_tool 和 interrupt 封包。
- [官方 subprocess transport](https://github.com/anthropics/claude-agent-sdk-python/blob/main/src/claude_agent_sdk/_internal/transport/subprocess_cli.py)：stream-json argv、resume/session-id、effort 和 partial messages。
- [官方 Claude Code 2.1.302 包元数据](https://registry.npmjs.org/@anthropic-ai/claude-code-linux-x64/2.1.302) 及 [Agent SDK 0.3.302 包元数据](https://registry.npmjs.org/@anthropic-ai/claude-agent-sdk/0.3.302)：版本固定的 CLI 帮助、包内命名与控制协议实现。
- [官方 session path 实现](https://github.com/anthropics/claude-agent-sdk-python/blob/main/src/claude_agent_sdk/_internal/sessions.py)：projects 根与路径命名。最终长路径算法以本次检查的 CLI 2.1.302 为准。

合成夹具在 [claude_sdk_fixtures.py](../tests/claude_sdk_fixtures.py)，
浏览器验收在 [claude_sdk_browser.py](../tests/claude_sdk_browser.py)。
该套件通过 Chromium 操作发送、停止、流式内容、工具失败、审批和问题回传、
刷新恢复、去重、新建及独立 writer 冲突，并覆盖用量/上下文、设置、图片、
MCP form/URL、refusal dialog、压缩、重试、限流和实验查询降级。
新增浏览器路径操作全会话/按用户消息/首消息空分支，验证来源保留和 request_id 去重。
空闲测试通过只注入测试服务进程的 `LD_PRELOAD` 单调时钟 shim 推进一小时，
没有生产超时 override；验证 active turn、待审批、后台任务、订阅者及无人观察的静默实例保活，
以及静默后的同实例重开与已确认权限设置保留。该测试夹具需系统 `cc`。
共享 Hub 的真实审批/问题控件和草稿恢复
见 [native_sdk_hub_browser.py](../tests/native_sdk_hub_browser.py)。
验证命令见[验证清单](validation.md)；合成协议验收不扩大上述实机实验的证据范围。

## Claude Code 浏览器验收

在已安装 Chromium 的开发环境执行。沿用[验证前提](validation.md#prerequisites)中的本地构建产物。

```sh
python3 tests/run_validation.py --claude-code --list
python3 tests/run_validation.py --claude-code --binary target/debug/sessiondock \
  --keep-going --json target/validation/claude-code.json
```

[操作清单](../tests/claude_browser_plan.py)按 SessionDock 的操作组织浏览器套件。

- 新建、选择启动模式、已有会话续接、CLI 与 SDK 启停互斥、外部 CLI 识别与接管。
  专项验收直接启动 `claude`，并从停下的空白 SDK 会话实际打开 CLI、输入首条消息并核对原 SID、历史和草稿。
- CLI 终端、普通对话发送、队列、退出、中断、附件、授权与提问菜单。
- SDK 流式回复、工具、审批、问答、MCP 表单、压缩、分支、设置、额度、后台任务和恢复。
- 原生历史分页、搜索、回退、迁移、回收站与恢复。

套件默认使用假 CLI 和私有目录，通过真实节点及 Hub 的浏览器入口操作。
日志与支持的截图写入验证报告目录，`--only` 可以缩小范围。
验证单独的发布包时，`--web-dir` 指定同一包的前端。供夹具使用的
`ptyhost`、`sdkhost`、`sessiondock-hub` 和 `sessiondock-transfer` 可与待测
`sessiondock` 放在同一个私有测试目录内。默认调试产物仍由部分共享夹具使用。
官方 CLI 与账号相关场景单独运行，参见[发布验收](release.md)。
