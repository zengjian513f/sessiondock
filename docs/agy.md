# Agy（Antigravity CLI）

本页记录 Agy 的接入合同、适用原生版本与验证边界。
接入范围是 Rust 后端与 legacy 前端。

官方接口依据：[会话管理](https://www.antigravity.google/docs/cli/conversations/)、
[恢复命令](https://www.antigravity.google/docs/cli/commands/resume)、
[headless 模式](https://www.antigravity.google/docs/cli/headless/)。

## 启动、模型与恢复

来源为 `agy`，显示名为 Agy。每台节点配置唯一一个 CLI profile：

```json
{
  "id": "agy-cli-v1",
  "source": "agy",
  "executable": "<absolute path to agy>",
  "args": [],
  "resume_args": ["--conversation", "{sid}"]
}
```

新建使用 `new_pending`，不生成或猜测原生 conversation ID，不传 `--session-id`。
原生行出现后，索引的完整 SID 和 CLI 打开的 `conversations/<sid>.db` 文件描述符
提供身份依据；绑定沿用宿主进程证据路径，不能仅凭 cwd 配对。
停止后恢复的默认 argv 为 `--conversation <sid>`，SID 来自已验证的索引身份。
真实 CLI 浏览器验证包含停止、启动新宿主恢复同一 SID、再次网页发送与原生回复。

模型目录执行 profile 环境中的 `agy models`（15 秒上限），解析 stdout 的
`id\tdisplay name` TSV；失败不填入猜测模型。目录没有默认模型或逐模型强度元数据。
ID 以强度级别结尾的条目（如 `gemini-3.8-flash-high`、`gemini-3.1-pro-low-thinking`）
本身就是强度变体，原始目录行的 `efforts` 为空。网页将同一基础模型的强度变体
合并成左侧一项，右侧 effort 只允许目录中存在的组合，缺失档位置灰禁用。
选择强度变体时映射回对应原生模型 ID，启动不另带 `--effort`；原生基础模型行存在时
也提供“CLI 默认”。旧的已保存变体 ID 自动恢复为基础模型及对应强度。
目录按 profile 指纹缓存在服务内存并持久化到私有目录 `<SESSIONDOCK_STATE_DIR>/models/`（CLI 与 SDK 模式共用结果，绝不写入原生 CLI HOME）：CLI 探测（启动及每 5 分钟）在后台预热缺失或超过
10 分钟的目录，重启服务后直接读取匹配的磁盘缓存而不阻塞弹窗；模型行右侧提供“刷新模型列表”按钮（`?refresh=1` / `{refresh:true}`）按需重新探测并更新内存与磁盘缓存；
空结果或失败不覆盖已有目录，刷新失败时前端保留原模型列表与已选值。
没有强度变体元数据的普通模型使用 `--model <id>`；可选强度用 `--effort <level>`，提供
low、medium、high、xhigh、max，由 CLI 判断没有强度变体元数据的模型是否接受。
网页的「Extra」对应原生 `xhigh`。按[官方模型说明](https://antigravity.google/docs/models)，
Gemini 4 Neon 和 Hydrogen 可提供这一档。Gemini 4 Carbon 的目录只到 `high`。
实际可选档位以当前节点的 `agy models` 为准。
这些普通模型的 Agy 选择器支持空值
“CLI 默认”，省略 `--effort`；合成网关的自定义模型测试使用此空值。
未选模型时也省略模型 override。CLI 的后台 title generator 可能另选目录中的
第二个合成模型，验收应分别检查 interactive planner 和 title 请求，不能据标题请求
推断主会话模型选错。

新建选择器、来源筛选、图标和客户端矩阵沿用已有组件及 profile 能力门控。
未安装或未配置时禁用该节点的 Agy 选择。未绑定 pending 清理只处理启动回执和
宿主，不删除原生数据库。当前浏览器套件针对 legacy 前端。

## 全局规则与共享 Markdown

Agy 使用原生[规则入口](https://antigravity.google/docs/rules/)：
`~/.gemini/AGENTS.md`（也支持 `GEMINI.md`）作为始终加载的全局规则。
多台机器共享规则时，在每台机器的 CLI 用户 HOME 中将该入口软链到共享入口文档；
HOME 本身不因项目目录共享而共享。已有规则文件须保留并合并入口说明，不能直接覆盖。
共享入口应明确以 `agy` 选择客户端规则，并按实际 hostname 读取机器规则。

SessionDock 的 CLI 与 SDK 使用 launcher profile 的环境和会话 cwd，
由原生 Agy 读取规则，不将共享 Markdown 拼进用户消息，也不扫描全部共享文档。
profile 覆盖 HOME 时须在对应 HOME 配置入口；`SESSIONDOCK_AGY_HOME` 是会话数据根，
不能代替全局规则入口。配置后以新会话验证；已有进程不保证重新加载规则。
入口可读取只证明配置可用，实际读取哪些引用文档仍须以该会话的原生上下文或工具记录确认。

Agy 会话内的委派遵循共享入口加载的 `agents/agy.md`。通过 SessionDock 派发独立的 SDK
会话时，用 [CLI 的 `--parent`](session-cli.md#父子关系) 指定侧栏父级，归属记录在 `nest_parent`。
原生 `invoke_subagent` 创建的子代理则按 Agy 目录中的 `parent_conversation_id` 归入主会话。
[动态工作流](https://antigravity.google/docs/dynamic-workflows) 的 `agent()` 会创建独立会话，
即使选用同名的自定义子代理配置。

## 原生存储与只读镜像

agy 默认数据目录为 `~/.gemini/antigravity-cli/`，SessionDock 不自动发现它。
`SESSIONDOCK_AGY_HOME` 必须显式指向原生数据目录，与私有可写的
`SESSIONDOCK_AGY_ROOT` 成对配置，否则启动配置报错。只读来源为：

- `conversation_summaries.db` 的 `conversation_summaries` 表：SID、标题、workspace
  URI、更新时间、status、parent conversation ID、step count、agent name。
- `brain/<sid>/.system_generated/logs/transcript_full.jsonl`：完整文本记录。
  同目录 `transcript.jsonl` 可能带 `truncated_fields`，不作为正文来源。
- `conversations/<sid>.db`：agy 的原生二进制会话库；用于 CLI 恢复、fd 身份证明，
  以及只读核对步骤创建时间、回退边界和工具调用身份。显式删除空会话时核对步骤及父引用是否为空。

DELTA（导入索引的正文来源）：可选 `SESSIONDOCK_AGY_TRANSCRIPT_HOME` 显式指定第二个
只读原生数据目录。当 CLI 目录中的完整 transcript 不存在时，只读取该目录下同 SID 的
`brain/<sid>/.system_generated/logs/transcript_full.jsonl`。CLI 正文存在时始终优先；
不导入备用目录的额外索引，不混合两份正文。两处都缺失时沿用缓存与缺失提示。
备用正文的追加、改写和来源切换参与同一镜像刷新，历史、分页、搜索随之更新。
原生恢复、占用检查、改名和删除仍以 `SESSIONDOCK_AGY_HOME` 为准；备用正文可读
不代表 CLI 数据库存在或可恢复。普通读取不复制、移动或修改任一原生目录。
验证见 [备用正文浏览器](../tests/agy_transcript_home_browser.py)。

### 跨机迁移

停止会话和它的原生子代理后，在 Hub 的会话菜单中选择“迁移会话树”，选定目标并核对成员。
也可以通过 `sessiondock move` 操作。两端需要独立的原生存储、相同的原生目录及工作目录路径，
目标 Agy 已初始化且索引结构兼容。迁移保留会话 ID、原生数据库、brain 文件、改名注记、索引行、
星标和分组，目标可按原 SID 继续。只留有镜像或缺少完整历史时会说明原因。
备用正文可以作为迁移输入，清理时保留原文件。详见[原生会话迁移](session-move.md#agy-原生会话)。

### 历史镜像与子代理

镜像位于 `<AGY_ROOT>/cli/<sid>/summary.json` 和 `messages.jsonl`，标记
`sessiondock-agy-mirror`。新建私有目录/文件采用 0700/0600。列表、历史分页、
增量视图、搜索和媒体复用文件读模型，不复制镜像冒充原生恢复载体。
列表标题优先使用目录标题，否则取首条 user 正文，再回退 `Agy 会话`；cwd 解码
workspace 的 file URI。目录查询没有模型字段；模型来自完整 transcript 中最近一次
`USER_INPUT` 外层附加的 `USER_SETTINGS_CHANGE` 模型通知，用户正文与工具引用不参与。
DELTA（BUG-20261020-082043-e49ea2）：该名称写入私有摘要，供列表、顶部及历史元信息
共用；追加、改写或恢复文件时重新解析，完整 transcript 暂缺时保留缓存模型。
无通知时保持未知，不据启动 argv 或模型目录的顺序猜造模型。
DELTA（BUG-20261128-130946-392b6c）：列表与历史元信息使用原生目录更新时间和
当前有效步骤的最新创建时间中较晚的一项。目录时间回跳时仍按有效历史排序。
DELTA（BUG-20261020-155723-71869d）：空会话的原生零时间不作为活动时间；
私有镜像首次使用原生会话 DB 的修改时间，并保留到原生目录提供有效活动时间，
避免只读刷新或重新连接改变排序。没有历史且原生步骤数明确为 0 时不显示正文缺失警告；
已有步骤或缓存历史的会话仍保留缺失提示。
原生 `parent_conversation_id` 经镜像 `parent_id` 进入归属图：子会话按同来源 SID
解析父会话，沿父链归入根会话的 `agent_items`，复用现有子代理折叠、历史、搜索与分页。
子代理身份为自己的 UUID，标题优先目录标题、其次 agent name；只有明确的
`CASCADE_RUN_STATUS_RUNNING` 或尚未结束的原生后台任务标为活跃，不据此推断完整回合三态。
DELTA（BUG-20261118-043820-6e33ab）：目录的 `IDLE` 不代表后台命令、定时器已结束。
镜像从完整 transcript 的原生任务头提取本 SID 的任务身份，按完成／定时器唤醒通知的
sender、同一步骤的结束状态以及原生重启停止通知核销。命令的完成或取消通知须在首行明确给出同一个任务 ID；
运行时的进度通知保留任务及输出入口。定时器按自身 sender 的唤醒通知核销。普通用户、助手或工具输出引用
不作为通知。正文追加、改写、回退和旧镜像升级均重算，正文暂缺保留上次证据。
DELTA（BUG-20261125-120323-dda1db）：`manage_task(Action=kill)` 的独立 `GENERIC/DONE`
结果 `Task "<SID>/task-N" cancelled.` 按同一调用的任务身份核销；仅发起取消、报错或正文引用
不算成功。升级时重算已有镜像，避免原生文件未变化的已取消任务继续显示活跃。
DELTA（后台任务与输出）：普通对话和 SDK 的底栏显示「后台任务 N」，只列所选会话自己的
原生命令和定时提醒。子代理和嵌套子代理在各自的视图查看任务与输出。主会话 SDK 前台
空闲等待回执期间，有子代理任务时，状态详情提供跳转到对应子代理的入口。
提醒显示内容、设置和预计触发时间，已到期的提醒折叠在「已到期，待回执」中，收到回执后移除。
只读子会话没有活跃步骤且仅剩到期提醒时，底栏显示「等待回执」，不凭到期时间宣称仍在运行。
命令登记了本任务的原生日志即可打开输出，缺少日志的命令仍列出。只有一个可读命令且没有其他任务时，
底栏直接打开输出。多行命令可在输出窗口展开全文；主回合执行时也可查看。
底栏和历史工具结果共用输出窗口，原有文件链接也可在新标签页打开。
从所属节点读取最近 64 KiB，支持自动刷新、手动刷新和
下载完整日志。任务结束后从底栏列表移除，列表为空时收起入口。只要历史保留该工具记录且日志文件仍在，
就可从工具结果打开。见[后台输出浏览器验收](../tests/agy_task_output_browser.py)。
子代理的运行标记仍要求所属主会话进程在线，不把遗留历史当存活进程。
列表、标题栏、切换菜单和只读子会话底栏共同使用所选子代理的状态；
状态缺失时底栏显示“只读子会话”。普通对话和 SDK 底栏复用主会话的阶段与详情展示。
只按所选子代理的原生进行中步骤显示思考、执行工具或生成回复，以及当前步骤可见的
工具名称、耗时和字数。已知活动为后台定时任务时显示“后台定时任务等待中”，详情列出本子代理
的任务说明、设置时间和预计触发时间。到时未收到原生通知仍保留后台状态。
Agy 子代理由主会话管理。普通对话与 SDK 子代理视图的底栏和标题栏不提供独立启动，
状态详情说明应在主会话操作，子代理历史继续更新。
缺失父会话、歧义及循环沿用已有原生子代理处理；不写 `nest_parent` 或原生文件。
目录父关系变化和重启重新构图，不从同目录或 `self` 名称猜测父会话。

验证：[agy_nesting_browser.py](../tests/agy_nesting_browser.py)，包含无 user 记录的 `self`
子会话、嵌套代理、父缺失、目录父关系变更、折叠/打开/刷新/增量/重启及宽窄明暗画面。

持久只读 SQLite 连接以 `PRAGMA data_version` 检测目录提交；在读事务前采样，
整轮同步成功后确认，后续提交留给下一轮。每秒查看已知 transcript 的
dev/ino、size、mtime（Unix 加 ctime）stamp，目录未提交也能发现正文追加或改写；不遍历其他 HOME。
正文只导出以 LF 结束的完整行；不凭未证实的 status 名称截断后续记录。
增长且旧字节完全为前缀时追加，旧记录改写或回退时原子重写。
相同字节不重写镜像。DELTA：摘要持久化原生文件版本、镜像版本及目录元数据，
目录 DB 原子替换、连接恢复和服务重启先核对这些小摘要；未变化的正文不再重读。
近期会话保留已核对的正文步骤和投影。只有 SQLite 或 WAL 变动时重新核对当前步骤与工具
注释，复用同版 transcript。正文增长时核对旧前缀，只有解析结果及私有镜像仍和旧投影
一致才追加新投影；原地改写、回退、截断和外置来源切换采用完整投影。

缺失与删除有不同含义：

- 完整 `conversation_summaries.db` 暂时缺失：关闭连接、重置版本证据，保留已有
  镜像，等待 DB 重现；不是所有会话被删除。
- 目录行仍存在但完整 transcript 缺失：保留上次消息镜像，摘要标记
  `transcript_missing: true`。索引摘要与历史详情按缓存状态生成相同提示：已有记录时说明
  “保留上次读取的历史”；没有记录时说明仅找到会话索引、没有正文与缓存，暂时无法
  显示消息，并建议在 Agy 中确认该会话是否仍可打开。从未导出过时才建立空消息文件。
  文件重现后重新核对并清除提示，不能把缺失当回退或空会话，也不能在没有缓存时
  声称保留了历史或承诺原文件必然恢复。打开的详情页随增量元数据刷新提示，文件恢复
  后无需重新加载页面即可清除旧提示。
- 成功读取目录后 SID 行不再存在：只清理带本实现标记的私有镜像，原生 transcript
  和会话库保持原样。重启也清理这些已失去目录行的旧镜像。
- **DELTA（BUG-20261016-133224-f27b18，删除后索引复活）**：成功原生删除后，
  私有镜像根的 `deleted/<sid>` 保存删除回执。后续原生目录重新出现同一 SID，
  但会话数据库和 brain 目录均不存在时，不重新导出；列表、历史、搜索共同使用此结果。
  回执跨服务重启保留。原生数据库或 brain 目录真正重现时撤销回执并重新导出；
  没有删除回执的正文缺失仍按上面的缓存合同处理，不因文件缺失擅自删除会话。

## 历史投影与证据

真实 agy 1.2.16 在临时 HOME、仅监听 loopback 的合成 OpenAI 协议网关中产生了
原生样本，未使用账号凭据或付费模型。已核对 native user、planner final、thinking、
`ERROR_MESSAGE` 和原生会话 DB 的 fd identity。

- `USER_INPUT`：仅去除 CLI 外层 `<USER_REQUEST>`，保留用户自己的正文与内层
  同名文本，作为原生回显对账依据。尾部 `<ADDITIONAL_METADATA>` 识别为
  `native_metadata`，不混入用户正文；`<USER_SETTINGS_CHANGE>` 独立显示为
  “设置变更”的系统气泡，并与所属 `USER_INPUT` 一同留在回合顶层时间线，不收进折叠的
  “本轮过程”。**DELTA（2026-10-16 自动折叠）**：已识别的原生
  `The user changed setting` 说明默认只显示一行旧值 → 新值，`Model Selection`
  标为“模型”；点击展开完整原文，未知结构仍保留原有正文。其他完整尾部 tag 保留类型和正文，显示“附加信息”；
  不完整结构保留原文，不按正文里的代码/HTML tag 推断系统消息。
- `SYSTEM_MESSAGE`：独立投影为 `system`，使用既有系统气泡并标注“系统消息”，
  不进入工具组、不计为回复。仅移除原生说明前缀和完整外层 `<SYSTEM_MESSAGE>`；
  `[Message]` 头的 timestamp/sender/priority 单独保留在消息字段与标注提示中，
  content 显示为正文。后台任务完成通知沿用系统角色，不冒充工具结果或用户输入；
  纯文本和不完整包裹保留可见正文。
  **DELTA（BUG-20261113-132137-89196c）**：发送者与正文任务 ID 一致、且明确包含命令
  退出码的完成通知，在普通历史及 SDK 历史／实时区复用任务事件样式：默认显示后台任务
  已完成或失败、任务编号和退出码，点击“查看结果”展开完整原文与输出。退出码 0 不表示
  会话断连，非零退出码保留失败标识；未知格式、来源不匹配及用户引用沿用原有显示。
  验收见 [后台任务通知浏览器](../tests/agy_task_notice_browser.py)。
- `PLANNER_RESPONSE`：`thinking` 单独投影；无 `tool_calls` 且 status 为 `DONE`
  时正文为 `phase: final`，其他情况为 `progress`。`ERROR_MESSAGE` 投影为可见错误消息。
- `CHECKPOINT`：**DELTA**，上下文压缩投影为既有的
  “上下文 · 已压缩”事件，不计消息数、不进入工具组；完整摘要用“查看结果”展开并渲染 Markdown。
- 所有投影消息携带 `native_type`。`GENERIC` 沿用独立工具结果；未知原生步骤仍
  保留类型名称与原始内容，不猜工具配对或丢弃内容。未知 tag 保留原文，不按未验证的结构剥离内容。
- `tool_calls` 和 `media` 已取得真实 CLI 样本：`view_file` 调用包含 `name` 与 `args`，
  后续 GENERIC 步骤提供文本或图片结果。调用保留 native JSON；可确认同一原生调用 ID
  时在调用内展示结果，缺少身份的结果独立显示。
  **DELTA（BUG-20261016-084905-94b5af）**：按原生 `args` 字段生成
  `run_command`、`view_file`、`search_web`、`read_url_content` 摘要，其他调用优先使用
  原生 `toolSummary`，复用现有参数展开控件。读取摘要保留 `StartLine` 及
  `EndLine` 对应的行数。`replace_file_content` 仅在
  `TargetFile`、`TargetContent`、`ReplacementContent` 均为字符串时生成既有的片段 diff；
  `write_to_file` 的 `TargetFile`、`CodeContent` 为字符串时显示完整写入内容，原内容
  标记不可用，不按 `Overwrite` 猜测修改前的文件。
  原始调用可在同一卡片展开，缺失字段和未知结构保留普通工具展示。GENERIC 的显示名为
  “工具结果”，独立结果的名称使用共用工具卡片标题栏，与输出正文分区，
  不拼入正文预览、全文或复制内容；不把原生类型名当作正文；`native_type` 仍为 `GENERIC`。错误正文为空时
  回退到原生 `error` 字符串，避免丢失失败记录。全文、分页、增量和搜索使用同一投影。
  **DELTA**：GENERIC 只有在原生 `Created At`、`Completed At`
  时间头及紧随其后的 `The command exited with code N.` 结构成立时投影 `exit_code`，
  非零码标记失败；输出正文内的同名句子保留普通文本，不反推工具配对。
  已识别的命令和文件结果头默认收进“原始记录”，首屏保留退出状态或读取行范围及
  有效输出预览；原始记录可展开，不删除字段或时间。正文输出不重复铺原生行号说明。
  缺少跨步骤 call ID 的记录不按位置猜测调用/结果配对。
- 图片按 `media[].mime_type` 和 `uri` 接入既有媒体授权/文件校验。
  DELTA（BUG-20261112-075842-b01ef4）：非图片附件保留为 `native_files`，在所属消息或
  工具结果中使用现有文件链接、预览和下载；不把 JSON、音频等有效附件标为未知并丢弃。
  文件引用来自所选会话的原生媒体字段，保留完整 URI，不改写用户正文或原生文件。
  缺少有效 URI 的非图片记录仍显示跳过提示；文件缺失或读取失败由文件入口报告。
  [附件浏览器套件](../tests/agy_media_browser.py) 实际打开节点与 Hub 的会话、展开工具结果，
  验证普通历史与 SDK 中的 JSON 预览、音频播放、下载、图片、增量及失效引用。

工具验收使用本机合成网关，私有 HOME 与临时文件，不改变日常模型或网关配置。
用 CLI 已知模型元数据选择工具能力，核对映射后的请求模型；所有模型请求由 loopback 网关响应。

`instance.busy` 从已识别编辑区下方的原生状态判断：running 后台任务栏或左侧
`esc to cancel` 为忙碌；没有任务栏时，`? for shortcuts` 为闲置，非空草稿下只剩
右对齐模型标签时也为闲置。正文、草稿中的
同名文字不参与判断；菜单或未知布局返回 `null`。真实隔离请求的进行中、完成及
非空草稿画面已核对，浏览器检查同一状态与会话头的工作指示。
摘要仍不输出 `turn`：实测 Esc 中断流式输出后，目录也会回到 IDLE，已产生的
PLANNER_RESPONSE 仍为 DONE，与正常完成无法仅凭这些字段区分；没有独立原生
中断记录。`phase: final` 不代表整个回合正常完成，不据此伪造中断/完成三态。

## Composer 与原生菜单

已实现 agy 1.2.16 的正向编辑区识别：匹配上下相同的完整横线、`> ` 首行、续行
缩进及区内光标，底部为单行页脚，或 1.2.17 的后台任务栏（带时间的 `●` running 行、
同宽分隔线与 `/tasks` 页脚）。默认页脚下可叠加任意正文的自定义 statusline，
包括多行及折行；后台任务栏与 statusline 可同时存在，不按模型名子串授权发送。
任务栏参与同一 CHECK/SEND 识别，并令 `instance.busy` 为 true。任务面板按任务行结构
识别，默认页脚独立定位，其后的自定义文本不参与输入正文或 busy 判断。
[菜单浏览器套件](../tests/cli_menus_browser.py) 用私有假 CLI 重放布局，覆盖 CHECK、
实际 SEND、后台任务、原生草稿及框外光标。
空编辑区可进入普通 CHECK/SEND，非空编辑区返回 `cli_input_pending` 保留输入。
可见正文写入 `cli.editor.text`；原生 user 镜像用于 SEND 回显确认，多行发送复用
粘贴后画面再检。真实 CLI 浏览器覆盖普通正文、多行正文以及完整问题报告正文。
网页发送精确的裸命令 `/model`、`/permissions`、`/resume`、`/help`、`/settings` 时，CLI 打开菜单而不写
原命令的 `USER_INPUT`；这些发送只确认终端投递，不建立等待原生回显的队列项。
带参数、空白变体和其他命令尚未核实分派语义，仍沿用普通输入对账。

当前菜单投影支持 model 单选/取消、workspace trust 的信任/退出选择、permissions
scope 的 Project / Shared with Antigravity / Global 选择。沿用 `screen_menu`
题卡和当前焦点推算的 Up/Down/Enter；model 与 scope 提供 Escape，trust 不猜取消键。

1.2.17 的命令审批保留完整命令与四种原生范围：单次、当前会话、持久允许、拒绝；
Escape 中断。文件创建审批保留路径、可见 diff 与允许/拒绝选项。Tab Amend 打开的是
批准并补充下一步说明，仍在终端输入；文件审批的 `f` 打开完整 diff，Escape 返回。
`ask_question` 支持当前页单选、多选 Space 勾选、前后题切换和明确提交；`Write-in...`
进入自填页后，仅空白原生输入框提供网页填写。终端已有答案时保留 native 编辑路径。
语义 ID 包含命令、diff、题目和授权范围，焦点或多选勾选变化只更新 revision；
点击前重新 CHECK，命令或题目变化后不得沿用旧题卡授权。

已识别菜单先于编辑区判断并阻止普通 SEND。未知菜单（包括权限深层编辑、settings、
help、resume 的复杂列表操作）、Amend 文本与完整 diff 视图保留原生终端路径。
编辑区未识别时拒发并保留网页草稿，不把未知画面当普通输入框。

Command 审批识别 `↑/↓ Navigate · tab Amend · ctrl+g edit/expand command` 页脚。
服务端画面投影同时供 CHECK、题卡与 SEND 门控使用，不修改原生记录。

## 操作、更新与问题报告

**DELTA（Agy 原生删除）**：单条及批量删除永久生效，经网页或 CLI 确认后由会话所属节点执行。
取得串行执行位置后重新核对运行状态，运行中会话须先停止。支持 `conversations clean` 的
Agy 使用完整原生 SID 执行 `--dry-run`，只有预览唯一命中该 SID 才执行 `--yes`。
预览包含子会话、身份不符或删除后原生索引或数据库仍存在时，返回明确错误。清理命令
在 Agy 原生数据目录运行，不恢复项目会话。原生删除完成后，删除该 SID 残留的
`transcript_full.jsonl` 和 `transcript.jsonl`，保留用户产物，再写入删除回执、同步镜像和启动记录。

旧版 CLI 明确不识别清理子命令时使用私有 ptyhost 和原生选择器。按完整 SID 核对
当前选中行和 F4 确认画面，提交一次后验证原生索引、数据库和 brain 目录均已消失。
遇到原生工作目录信任页时报告原因并关闭私有终端。HTTP 断开不取消已开始的操作；
服务日志记录 `agy.delete_started/completed/failed`。

**DELTA（BUG-20261020-122359-62331a）**：Agy 1.4.3 的恢复菜单不列出零步骤会话。
用户确认删除后，若原生索引的 `step_count=0` 且没有父会话，原生数据库的 `steps`
及 `parent_references` 均为空，并且完整及截断 transcript 都不存在，则直接删除该 SID
的 brain 目录、数据库及其 WAL/SHM 侧文件，再保存上述删除回执。保留共享原生索引，
由回执阻止空壳重新导入；不启动 CLI，因此不会因删除操作把空会话重新标活。
正文缺失、旧索引的零计数或空镜像单独均不触发此分支；非空、未知或不可读的数据库仍走
原生 CLI。普通读取不清理任何原生文件。

删除验证使用私有 HOME、合成 loopback 网关和假 CLI，覆盖节点、Hub、批量、取消、
身份不符、子会话范围和原生失败。Agy 不提供克隆和整树删除。迁出记录仅用于交接后的清理，
普通永久删除不产生该记录。

`--version` 输出纯版本号。客户端 latest 已实现读取官方 updater 的平台 manifest
`version`（OS/arch，Linux musl 使用对应后缀），沿用后台缓存；手动更新执行
`agy update`，关闭 stdin 并遵守现有有界更新合同。本机与 Hub 浏览器用替身验证更新成功、失败和关闭 stdin；没有为验收升级真实 CLI。
问题报告的服务端允许来源及 legacy 选择器已加入 Agy，复用普通模型选择、启动与
composer 路径；真实 CLI 浏览器核对了处理会话、完整报告提示及原生回复。

## 验证方法与未决项

下列验证使用私有运行目录和 loopback 服务：

| 套件 | 数据与范围 | 证据边界 |
| --- | --- | --- |
| [agy_browser.py](../tests/agy_browser.py) | `python3 tests/agy_browser.py --binary target/debug/sessiondock`；fake CLI pending，新建、effort argv、终端键入、刷新重连、清理、未安装与 390 px 深浅主题 | 不证明 native history 或真实 CLI 恢复 |
| [agy_history_browser.py](../tests/agy_history_browser.py) | `python3 tests/agy_history_browser.py --binary target/debug/sessiondock`；native schema seeds，Chromium 列表/搜索/分页/增量/旧记录改写/回退/DB 替换/重启/transcript 缺失与恢复/目录行删除/图片/原始工具字段/错误、删除确认取消/缺少启动项及混合组内仅有镜像的会话不可迁移，检查原生字节及 mtime 不被修改 | 合成 schema，图片路径已有通过记录；不证明真实工具或媒体产出，不是原生删除 API 测试 |
| [session_selected_move_browser.py](../tests/session_selected_move_browser.py) | `--agy-only --peer <测试节点>`，多级子代理、占用保护、WAL、备用正文、冲突回滚、保留目标已有文件和索引行、清理重试、旧链接与往返迁移 | 两台机器的临时目录和合成原生数据 |
| [agy_real_browser.py](../tests/agy_real_browser.py) | `--move-peer <测试节点>`，真实 Agy 创建、通过 Chromium 迁出、目标续聊、重启、CLI 迁回并通过 CLI 和 Hub SDK 继续对话 | 两端临时 HOME，合成网关核对请求中的原对话，不使用订阅 |
| [agy_message_presentation_browser.py](../tests/agy_message_presentation_browser.py) | 报告与遍扫字段形状的合成数据；Chromium 点击过程/参数/全文/压缩摘要展开、替换与写入 diff 并排与换行，覆盖读取范围、命令失败及输出正文反例、未知结构、错误字段回退、实时追加及 1280/675/390 px 明暗主题截图 | 私有 HOME 与 loopback，不启动 CLI，不执行工具，不使用生产会话 |
| [agy_delete_browser.py](../tests/agy_delete_browser.py) | 私有假 CLI；节点与 Hub 实际点击单条/批量删除、取消、失败、SID 选择不符、重复请求及刷新 | 合成原生索引/文件；不证明真实 CLI 存储语义 |
| [agy_delete_real_browser.py](../tests/agy_delete_real_browser.py) | `--real-only` 或直接执行；真实 CLI、私有 HOME、合成 loopback 模型；永久删除、取消、运行中保护、其他 SID 恢复及四种视口/主题 | 不访问生产会话，不使用账号或付费模型；删除阶段无模型请求 |
| [agy_real_browser.py](../tests/agy_real_browser.py) | `python3 tests/agy_real_browser.py`（`run_validation --real-only` 发布验收；`--agy` 默认取已安装的 `agy`）；临时 HOME/XDG、私有目录和 loopback 合成 gateway，真实 CLI + Chromium | operator only，`--real-only`；验证发送、多行、绑定、思考、网页发送菜单命令不等待原生回显、菜单阻发/回答/取消、停止恢复、问题报告与窄屏；不调用付费模型 |
| [agy_tools_real_browser.py](../tests/agy_tools_real_browser.py) | `python3 tests/agy_tools_real_browser.py`（`--real-only`）；真实 CLI 读取临时文本和 PNG，再由 Chromium 展开原生工具历史和加载图片 | operator only，`--real-only`；loopback 合成模型，核对实际请求模型；不证明跨步骤配对或其他工具语义 |
| [agy_clients_browser.py](../tests/agy_clients_browser.py) | 本机与 Hub 的模型、强度 argv、版本、官方 manifest、更新成功/失败、未安装与离线门控 | 仅运行私有假 CLI/curl，不修改已安装客户端 |
| [cli_menus_browser.py](../tests/cli_menus_browser.py) | `--sources agy`；28 个捕获/边界夹具，含本次脱敏报告画面 | Chromium 点击选项、操作和文本提交，验证过期画面、命令/信任路径变化及同名宿主实例替换不写入；回放保留捕获列宽 |
| [agy_interactions_real_browser.py](../tests/agy_interactions_real_browser.py) | `python3 tests/agy_interactions_real_browser.py`（`--real-only`）；真实 CLI、私有 HOME 和 loopback 模型；审批、问卷、自填及五个菜单命令 | 实际 wire 模型为 `gemini-3.1-pro-preview`；验证单次/拒绝/取消/补充说明、会话/持久授权及后续命令、创建文件、多选和前后题；无账号或付费请求 |

能力限制：可靠工具配对、回合三态、原生子代理及非交互删除能力尚未证实。
历史工具/媒体验收覆盖 `view_file` 的文本和 PNG；交互验收另覆盖临时命令、创建文件
与 `ask_question`，不能推广为所有原生工具行为。未完成的交付项记录于 [TODO](../TODO.md)。
