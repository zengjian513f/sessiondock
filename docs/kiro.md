# Kiro sessions

Kiro 使用同一原生 SID 提供 CLI 与 ACP SDK 两种模式。CLI 可在普通对话与终端之间切换。协议见[SDK 桥接](kiro-sdk.md)。
[实施计划](../implementation_plan_codex_for_kiro.md)只记录接入前的设想。
普通对话读取原生 V3 历史，发送前按[当前终端输入区](composer-input.md)核对就绪状态。

## 全局规则与共享 Markdown

Kiro 使用原生[全局 Steering](https://kiro.dev/docs/steering/)：
`~/.kiro/steering/AGENTS.md` 始终作为规则加载，不需要 frontmatter。
多台机器共享规则时，在每台机器的 CLI 用户 HOME 中将该入口软链到共享入口文档；
保留已有入口内容，不覆盖用户规则。共享入口以 `kiro` 选择客户端规则，
按实际 hostname 读取机器规则，参考文档按任务需要读取。

SessionDock 的 CLI 与 ACP SDK 沿用 launcher profile 的环境和会话 cwd，
不额外注入规则或递归加载共享 Markdown。HOME 或原生 Kiro 配置目录被覆盖时，
须在实际生效的原生目录配置入口；`SESSIONDOCK_KIRO_ROOT` 是目录/历史观测根，
不能代替 Steering。配置后以新会话验证，已有会话不保证热更新。
入口可读取只证明配置可用，不证明模型已读取入口引用的所有文件。

## 原生验证及限制

2026-10-21 在独立 HOME/XDG、配置目录和工作目录中验证 `kiro-cli 2.24.1`：

- 使用标准 `kiro-cli login --use-device-flow`，在菜单中选择用户日常使用的 Google
  登录；认证只留在隔离 HOME/XDG 环境。不要把菜单默认的 Builder ID 当作用户的
  日常登录方式。当前 `whoami` 类型为 Social。
- `initialize` 广告 `loadSession`、标准 `session/list`、`session/delete`、
  `session/fork`（支持 `messageId`），以及 `_kiro/session/history`、
  `_kiro/session/export`、`_kiro/session/context`、`_kiro/session/compact`。
  没有广告改名、steer 或账户额度接口。能力仍以每次运行的广告为准。
  未广告的 `_kiro/account/getUsage` 在同版本 ACP 中可直接调用，返回套餐、
  `billingCycleReset`（UTC 日期）及 credits used/limit；额度查询只用它，见[额度合同](quotas.md)。
- ACP `session/list {}` 能跨本地工作目录列出会话；显式 `cwd` 会筛选。
  分页使用 `nextCursor`；尚无真实多页或远程来源的验收证据。
  同一安装版 CLI `--list-sessions --all-cwds --format json` 返回空列表，
  不能替代 ACP 目录或据此删除缓存。
- 真实 Chromium 页面以用户指定的 `auto` 新建 SDK 会话，原生配置确认模型后
  发送消息并收到成功回复；通过页面停止 SDK、CLI 按同 SID 恢复并显示原回复，
  再停止 CLI、显式启动 SDK 后回放同一助手回复。完整身份与回复连续性验收通过。
  `load` 响应可以没有 `sessionId`，桥接保留可信请求中的 SID。
- `auto` 的原生 `hasEffort=false`，没有 effort 配置项；不能把界面默认强度当作
  原生已生效的值。
- effort 不是独立的配置项，而是写在 model 配置项每个选项的
  `_meta.kiro`（`hasEffort`、`effortLevels`、`defaultEffortLevel`，`effortSchemaPath=output_config`）里；
  `chat --list-models` 不含任何 effort 字段。因此 effort 只能来自实时会话的
  configOptions：新建/报告选择器在该来源已有运行会话时复用其 configOptions（同时省掉
  CLI 探测的数秒等待），据此按 `effortLevels` 列出各模型的强度；`hasEffort=false`
  的模型（如 `auto`）保持无强度。每模型 effort 通过 `session/new` 的
  `_meta.kiro.effortLevel` 下发，实时修改走 `session/set_config_option` 的
  `configId=effortLevel`。
- 早先另一个隔离 Builder ID 登录使用 `qwen3-coder-next` 时返回
  `TemporarilySuspendedError`。这只描述当时那个认证环境的失败，不代表日常
  Google 登录账号整体暂停，也不能据此确定错误由模型、提示词或账号的哪一项造成。
- 真实测试使用自然语言问题，核对实际助手回复及其恢复，不要求模型回显测试标记。

`history {sessionId}` 在独立 ACP 中能返回结果，但会发初始化通知；实测其默认
`updates:[]` 与随后 `load` 回放的用户消息不一致。因此不能将它当作完整只读历史，
也不能由调用成功推导零激活副作用。非空历史分页、删除／分支的全部原生交互、工具
审批和问答的真实模型回合仍需验收；合成测试不替代这些证据。

## 目录、身份与缓存

发现只使用广告的 ACP `session/list`，完整分页后保留可信 SID/cwd/标题/时间。
目录失败保留已知数据；普通列表、查看和搜索不调用 `session/load`。
每 30 秒的刷新完整取回各页，再合并到最新目录；任一页失败则保留上次目录，
合并保留并发宿主绑定、删除墓碑和本批次采集期间确认的改名。后续批次仍采纳原生标题变化。
DELTA：目录查询使用独立的只读 ACP 连接，跨页和成功批次复用，出错时释放并在下次刷新建立新连接。
连接由最多十分钟的宿主租约限时托管，避免服务意外退出时留下常驻进程；仅目录进程设置 `KIRO_NO_AUTO_UPDATE=1`。
目录先原子提交，仅发布变化的摘要。单条摘要写入失败时按 SID 记录错误，继续启动并处理其他条目；
启动时尝试从已提交目录补齐，刷新时即使 ACP 不可用也会重试待补齐项。

外部脚本也必须显式选择 V3：`kiro-cli acp --agent-engine=v3 --auth-method=cli`。
Kiro CLI 2.24.1 的 `acp` 默认使用 V2；仅传 `--model`、`--trust-all-tools`
不会选择 V3。V2 写入的 `sessions/cli/<sid>.json` 和 `.jsonl` 不属于当前 V3
目录与历史观测范围，因此不会显示在 SessionDock 列表中。调用方须同时按
[V3 SDK 合同](kiro-sdk.md)适配初始化、模型及权限参数；切换启动参数不会迁移
已有 V2 会话，不可将其 SID 直接当作 V3 会话恢复。

`SESSIONDOCK_KIRO_ROOT` 标识账号配置作用域及 V3 原生只读会话根，见[读取目录与默认值](read-model.md#读取目录与默认值)。
CLI profile 的 HOME/XDG/Kiro 环境决定原生认证作用域。私有投影默认放在
`<state>/kiro-catalog/<scope>`；`SESSIONDOCK_KIRO_PROJECTION_ROOT` 可设置其基目录。
切换 HOME／配置作用域时目录、历史和创建回执隔离；切回原作用域保留原身份。
旧身份清单只在初始作用域导入一次，删除 tombstone 不因重启重新导入。
没有私有 state 或投影目录时不启用这个缓存适配器。

UID 由配置作用域与原生 SID 绑定，独立于原生文件的存在和布局。创建意图、宿主
实例和原生结果先持久化，再返回 HTTP 回执；响应丢失重试取原结果。
同一创建请求不能换目录或选项。CLI 新建通过 ACP 预创建，确认释放**原创建宿主**后
按同 SID 启动 CLI；重试旧请求不会结束后来启动的新 SDK 实例。

升级前使用 [身份迁移准备工具](../deploy/kiro_identities.py)从原 SessionDock 目录 API
保存 UID/SID 映射；工具不读原生会话正文。启动导入这些记录和已有 SDK bindings／
receipts，保留旧 UID。不能逆推路径哈希，不能按目录、标题或最近时间猜身份。
离线节点必须先完成该准备步骤再升级。

DELTA（BUG-20261023-152641-5d716c）：外部 CLI／ACP 会话的本地 V3 历史可只读观测。
目录仍由 ACP `session/list` 确认 SID；只在配置根的 bucket/session 两级查找同 SID、
`dataModelVersion=1` 的 `session.json` 与 `messages.jsonl`，不遍历工作区或 snapshots。
每三秒检查文件版本，变化时将完整 JSONL 行中的用户、助手、思考、工具调用及结果投影
到 SessionDock 自有消息文件。半条尾行等待后续追加；读取失败或完整行损坏保留原缓存。
模型、标题、时间和回合状态来自原生元数据；UID、账号作用域和目录身份不变。

受管 SDK 宿主绑定期间仍由 `load` 回放与 live 更新发布投影，外部观察器不覆盖它。
历史与搜索共用自有投影及公共分页；只读查看不调用 `session/load` 或 history，
不创建新的原生执行实例。没有可读取的原生历史时沿用缓存；尚无缓存则显示未同步提示。
原生实时 chunk 尚未落盘时不会出现在历史中，搜索只覆盖已投影正文。

## 生命周期与管理

SessionDock 启动 Kiro 默认使用 YOLO：SDK 新建／显式加载传原生 `allow-all` 权限预设，
并开启原生广告的 Autopilot；两者分别控制工具权限和自主执行。
CLI 新建／恢复默认传 `--trust-all-tools`。SDK 界面只显示
原生确认后的权限状态。运行中手动关闭后，刷新、重连或服务重附着不改回；停止后
重新启动采用默认值。显式 SDK 权限参数及 CLI profile 的工具信任选项优先于默认。

受管 Kiro CLI、SDK 和目录查询进程默认通过 `NODE_OPTIONS` 设置
`--max-old-space-size=16384`（16 GiB V8 old-space），保留其它 Node 选项；
配置或继承环境中显式指定的堆大小优先。此值不是预分配内存，也不是进程总内存上限，
只影响新启动进程；服务重启附着的已有宿主保持原上限。其它来源不受影响。

CLI／SDK 的启动检查、受管实例绑定和停止使用同一会话锁；另一模式仍活动时提示
先停止。外部 CLI 使用明确 `--resume-id` 进程证据；首次 V3 headless／交互启动
也可由 CLI 自身或其内部 ACP 子进程打开的日志确认唯一原生 SID，并归到该 Kiro CLI。
Linux 外部 ACP 读取活进程
打开的 `.kiro/logs/*/kiro.log`（包括已取消链接的日志），只接受本次进程启动后的加载完成
或结构化 `rootConversationId`／`rootTurnId` 证据。仅目录 status、cwd、SID 字符串或
历史日志不能点亮运行标记。没有此证据的平台或进程不声称已识别。
外部 ACP 在节点和 Hub 显示运行点及“外部只读”，禁止自动连接、发送、停止、接管或
并行启动 CLI／SDK；原进程退出后保留历史并恢复显式启动入口。观测 PID 不进入可控
进程列表，不读取或清理私有锁文件。网页断线不结束原生进程。
同一日志证据可用于资源归属和启动者发现，包含 SSH 跨节点附属；它不授予外部 ACP
控制权。多个原生 SID 不能选定唯一资源所有者；恢复旧会话仍按原生创建时间排除
自动附属，用户显式解除附属的决定保持有效。
验收见 [外部 ACP 浏览器](../tests/kiro_external_browser.py)。
首次启动及跨节点归属见 [Kiro 启动浏览器](../tests/kiro_spawn_browser.py)，
分别运行默认采样路径和 `--with-agent` 采集器路径。

改名未广告则明确不可用。分支和删除只调用实时广告的官方方法；分支请求通过
独立持久宿主保存 RPC 结果，重试不重复创建。Kiro 删除是原生永久删除，不模拟可恢复
回收站，不移动或改写原生文件；确认成功后才清私有投影和创建回执。
通用复制／移动不模拟原生恢复能力，混合组保留具体阻碍项。

DELTA：SessionDock 的 Kiro 回退在所选用户消息之前创建新会话，把该条输入作为草稿；
分支保留所选整轮及回复。原会话和工作区文件保持原样。
消息菜单显示“回退”和“分支”，只在消息具有原生 `message_id` 且
`sessionCapabilities.fork._meta.kiro.messageId=true` 时显示。当前 SDK 发送的消息收到
`user_message_id_assigned` 后更新原气泡和历史投影，可直接操作。服务重附着到旧宿主时，
已保留的原生 ID 回执按发送请求关联并补到原消息。补齐只写 SessionDock 缓存，原生宿主
继续运行。缺少可对应回执的旧消息仍可在原生历史重放提供 ID 后操作。回退使用所选
`before` 消息之前的原生边界，分支使用所选 `messageId`。两者都将相应 ID 发送给
`session/fork` 的 `_meta.kiro.messageId`，并传 `createdReason=rewind`。回退首条输入
时使用 `session/new` 创建空白后继。保留旧回执中已有的按整轮回退含义。
“回退”在新会话成功打开后隐藏旧分支，“分支”保留旧分支可见；
两项执行前均弹窗说明保留边界和新会话行为，回退另说明原分支将隐藏；
取消不调用原生分支，不修改会话可见性或草稿。顶部完整分支同样需要确认。
原生分支成功后在自有投影中记录父会话 SID，目录刷新保留此关系。
隐藏复用持久化的父会话显示偏好，可从分支链重新显示，不删除原生会话。
创建或打开失败不隐藏旧分支。`/fork` 命令仍复制完整会话。
未广告按消息分支能力时只保留完整分支；未知消息由原生报错，不降级为完整复制。
依据：[官方 ACP 迁移](https://kiro.dev/docs/cli/v3/acp-migration/)与
[rewind 语义](https://kiro.dev/docs/checkpoints/)，参数位置及整轮包含边界已核对
安装版 2.24.1 的 TUI 与 ACP fork 实现；浏览器合成验收见
[按消息分支](../tests/kiro_fork_browser.py)，不替代真实模型回合验收。

原生参考：[V3 ACP 迁移](https://kiro.dev/docs/cli/v3/acp-migration/)、
[CLI 命令](https://kiro.dev/docs/reference/cli-commands/)、
[认证方式](https://kiro.dev/docs/cli/authentication/)。

SessionDock 在发起消息回退前单独保存 `intent=rewind`。底层 `createdReason` 对两种菜单动作相同，原生历史中的这个值不足以把一个分支判为回退。 [会话元数据](metadata.md)
