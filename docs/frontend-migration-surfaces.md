# 现有前端用户可见功能清单

## 怎么用这份清单

按页面查找入口、默认值、异常提示和相关浏览器套件。函数名用于定位
[前端源码](../web/)，验收范围见[验证手册](validation.md)。
设置页由 [app.js](../web/app.js) 驱动，见[设置回归](../tests/frontend_framework_browser.py)。

能力开关来自页面上的 `<meta name="sessiondock-capabilities">`，解析在 [`web/capabilities.js`](../web/capabilities.js)。没有这张标签时 `declared:false`，行为保持放开，存储前缀仍是 `sessiondock.`。标签存在但 JSON 不是对象时失败关闭：`read_only`、关掉 live/outbox/audit/search/files，并显示「能力配置无效，请检查服务配置。」（`#backend-notice`，[`app.js` `configuration_error` 分支](../web/app.js)）。健康页面没有常驻横幅。`allows(name)` 的含义是 `config[name] !== false`，缺键仍允许。完整旗标表见 [`docs/capabilities.md`](capabilities.md)。

存储前缀：节点 `sessiondock.`；Hub 为能力里的 `storage_namespace`，缺省时页面用 `sessiondock.hub.` 加上当前 `location.pathname`。读写只使用 `sessiondock.*`。Hub 模式由 `<meta name="sessiondock-mode">` 为 `hub` 决定。

---

## 1. 页面壳、设置、机器

主页面是 [`web/index.html`](../web/index.html)。标签页默认显示「会话管理」，选中会话或子代理后显示对应标题，重命名时同步更新。语言 `zh-CN`。视口带 `interactive-widget=resizes-content`。首屏样式加载前就根据 `theme` 设置 `documentElement.dataset.theme`，避免闪色。窄屏（≤720px）若 URL 带 `sid`，或上次 `mobilePage === 'detail'` 且有 `sel`，则 `data-boot-page=detail`，直接从会话页起步；列表恢复失败再退回列表（`leaveBootDetail`）。

### 顶栏

从左到右：

| 控件 | 行为 |
| --- | --- |
| `#side-toggle` | 收起/展开左栏。`setSideCollapsed`，键 `sideCollapsed`，默认展开 |
| `#session-scope` | 「只显示活跃会话」/「显示全部会话」。计数在 `#session-active`、`#session-total`。`selectSessionScope`；`activeOnly` 默认关，且 `live` 能力为 false 时不按空集合筛选 |
| `#nest` | 子会话三档：按需展开、层叠、平铺；保存 `childMode`，兼容已有 `nest` 偏好，默认按需展开。 |
| `#view` | 时间轴 `date`（默认）、目录聚合 `directory`、会话分组 `group`、项目树 `tree`。`renderView` |
| `#node-chips` | 仅 Hub。见第 2 节 |
| `#chips` | Codex / Kiro / Agy / Grok / Claude / OpenCode / SSH 筛选 |
| `#new-session` | 新建。`terminal_create` 未开时保持隐藏 |
| `#directory-filter` | 筛选左栏显示的文件夹，窄屏可从 ⋯ 打开 |
| `#page-reload` | 刷新页面。独立应用模式等条件下才出现，见 `syncPageReload` |
| `#transfer-tasks` | Hub 的「迁移任务」默认位于 ⋯ 内。最近一小时有迁移活动且空间足够时，在栏上显示图标。有未完成任务时显示计数。见第 5 节 |
| `#trash` | 回收站 |
| `#report-bug` | 报告问题 |
| `#settings` | 设置 |
| `#header-more` | 空间不够时，右侧按钮从末尾折进「更多操作」 |

`layoutHeader` 的折叠顺序：先收 Agent / 组织方式 / 分层的文字标签，再收主机标题，再把机器 chip 收成首字母（撞车用前两个字母，[`nodeAbbrs`](../web/nodes.js)），最后把右侧按钮折进 ⋯。放得下就按相反顺序展开。隐藏的能力按钮不会被折进菜单。窄屏、中屏（≤1199）、宽屏三级，与 `style.css` 断点一致（`layoutTier`）。

左栏被收起，或手机正打开会话详情时，新建、设置，以及独立应用下的刷新，会挪到会话标题栏。展开列表后回到顶栏。[`tests/session_global_actions_browser.py`](../tests/session_global_actions_browser.py)。

空详情：「从左侧选择一个会话」。打开会话时在正文显示「正在读取会话…」。

DELTA（BUG-20261020-222858-6b521a）：切换会话在等待 SDK／CLI 归属查询前，
同步撤下旧标题、消息和操作，显示目标会话标题与加载提示，再展开手机详情页。
缓存重开也遵循此顺序；迟到响应不能覆盖随后选择的会话。新建会话的自动跟随
仍保留当前标题与输入框。[模式切换回归](../tests/session_switch_browser.py)覆盖节点六来源及 Hub 已声明 SDK 能力的五来源、
冷打开与缓存重开，阻塞归属响应时检查实际页面。

DELTA（BUG-20261016-062246-2dd5c5）：普通打开、缓存重绘、分页及后台更新不启动
右上角全局下载／渲染提示，避免覆盖会话标题栏操作；读取失败与重试仍在正文显示。
仅主动「载入完整历史」保留 `#prog` 进度条（`progress` / `progressDone`）。
[`tests/history_loading_browser.py`](../tests/history_loading_browser.py) 覆盖延迟读取、缓存重开、
分批渲染、失败重试与完整历史操作，包含宽窄屏和明暗主题。

DELTA（BUG-20261012-023202-d4294d）：新建会话自动接续到原生历史属于当前页面的后台同步，
读取和分批渲染不启动全局下载／渲染浮层。原生历史到达前保留等待页标题栏与输入框，
每个标题栏绑定自己的会话 UID，后台刷新不能把新 UID 的操作状态写进旧标题栏。
启动记录因已绑定而离开侧栏，不代表进程已停止，不把运行按钮短暂改成「启动」。
等待页的删除操作与正式会话一致留在更多菜单里；历史到达后一次切换为正式标题栏。
错误与重试行为保持原约定。
[`tests/new_session_follow_browser.py`](../tests/new_session_follow_browser.py) 通过假 CLI 的首条 SEND
及启动通知触发接续，延迟历史响应跨过后台轮询，检查标题栏、草稿、焦点、菜单及终端。

### 外观

设置对话框 `#settings-dialog`，三个标签：外观、功能、机器。上次标签在 `settingsTab`，默认 `appearance`（`showSettingsTab` / `openSettings`）。副标题：「界面偏好保存在浏览器」。DELTA：Tab 进入已选标签；左右方向键、Home 和 End 移动焦点，Enter 或空格激活。机器名称框中，输入法确认候选字时保留焦点，普通 Enter 完成编辑。

外观（`applyTheme`、`applyFont`、`applyInterfaceScale`）：

- 界面缩放 `interfaceScale`：50–150，步长 1，默认 100。滑块、重置、主页面双指捏合共用同一数值。旧的 30–49 读出来按 50。捏合开始派发 `sessiondock-pinch-start`，取消进行中的终端选区且不复制。单指滚动保持浏览器原生。`#app` 使用 `touch-action: pan-x pan-y`。带 `data-pinch-owner` 的区域页面不接管。浏览器自己的页面缩放（`visualViewport.scale !== 1`）不当成键盘，也不因此改 PTY 行列。手势期间 `#scale-indicator` 显示百分比，松手后淡出，不挡输入。设置对话框尺寸不跟着滑块变。
- 等宽字体 `font`：`ubuntu`（默认，Ubuntu Sans Mono）、`cascadia`、`system`、`consolas`。终端和工具输出共用。字体文件在 `web/fonts/`。`typography.js` 的 `apply` 在样式表之后执行。
- 颜色 `theme`：`system`（默认，跟随 `prefers-color-scheme`）、`light`、`dark`。系统主题变化时若选择仍是 `system`，`applyTheme('system')` 再刷一次。浅色终端在渲染层转换深色前景/背景，不修改 PTY 字节或 CLI 配置；见[终端主题](terminal-grid.md)。
- 「安装到桌面」按钮。见第 8 节。

### 功能

- 自动休眠 `sleepMinutes`：0、5、15、30、60（默认）、120、240。见第 8 节。
- 历史缓存 `cacheMb`：64 / 128 / 256（默认）/ 512 / 1024 / 0（不限制）。当前打开的会话固定驻留，不计入上限。改完立刻 `trimCache`。
- 停止并发 `stopConcurrency`：1、2、4、6（默认）、8、12、16。非法值回到 6。下一次批量停止才采样，不改已经在跑的一批（`sessionStopConcurrency`）。
- 清扫未更新天数 `cleanupDays`：默认 2，可输入任意正整数天数，保存在当前浏览器的偏好命名空间。打开清扫弹窗时采样，并在说明与候选提示中显示；同一批预览及停止前复查使用同一天数。
- 控制台粘贴文件 `consolePasteFiles`：默认关。见第 6 节。

[`tests/frontend_framework_browser.py`](../tests/frontend_framework_browser.py)、[`tests/prefs_migration_browser.py`](../tests/prefs_migration_browser.py)、[`tests/metadata_browser.py`](../tests/metadata_browser.py)、[`tests/page_sleep_browser.py`](../tests/page_sleep_browser.py)。双指捏合的触摸路由在能力说明里有 Chromium 触摸仿真；完整手势覆盖待逐项核对。

### 机器

机器名称、颜色、启用和顺序存在中央服务端，不进本机 `localStorage`。接入和移除机器仍是服务器操作，页面不提供。

Hub 每一行（`machineRow` / `renderMachineSettings`）：

- 拖动手柄或 ↑↓ 调顺序，`POST api/nodes/order`（`saveMachineOrder`）。筛选条和新建会话下拉都按这个顺序。
- 勾选启用。取消后这台机器不显示、不检查。`saveMachine`。
- 名称输入，最长 80，回车失焦后保存。
- 颜色：默认、蓝、紫、琥珀、青、玫红、青柠、天蓝、品红（`MACHINE_COLORS`）。

**DELTA（AI 客户端矩阵）** 打开「机器」时，页面向每台已启用的机器读取 `api/clients`，包括 Hub 上次标记为离线的机器。首次读取失败时整行显示「离线」或「读取失败」，悬停可看原因。矩阵只列至少一台机器可用的客户端。「无」表示这台机器未配置或版本探测失败。

升级箭头只比较目标机该客户端的已装版本和本渠道的 `latest`。查询中、失败或缺少版本时保持未知，即使缓存里有上次的结果。其他机器使用 Grok `unified` 渠道的版本号不会触发 `stable` 渠道的升级提示。

点击 ↑ 向目标机提交 `api/clients/update`。页面区分「更新未提交」和「未确认是否受理」。已受理或已有任务运行时每 2 秒查询一次，暂时读不到结果会提示正在重试。节点重启后任务中断或恢复连接后记录丢失时显示「更新结果未知」。`#machine-note` 显示最新提示，「最近更新」可按机器和客户端展开各自的输出，更新后版本探测失败也能查看。记录保存和命令退出状态见[客户端更新合同](lifecycle-launcher.md#client-versions-and-manual-updates)。

[`tests/client_update_browser.py`](../tests/client_update_browser.py) 覆盖本机与 Hub 更新、不同渠道、提交失败、轮询中断和节点重启后的结果。[`tests/hub_browser.py`](../tests/hub_browser.py) 覆盖改名、启用/停用、拖动及方向键排序。调色板和保存失败回退另做迁移验收。

Hub 顶栏另有机器 chip，见第 2 节。节点离线、列表/运行状态/终端列表失败时，chip 上有原因（`nodeChipReason`、`nodeOfflineReason`），不弹自定义浮层。

### 登录环境提示

后端比对登录 shell 环境变化后，页面按机器列一张表（`renderShellEnvNotice`）：变量名、重启、忽略，以及「全部重启」。重启 `POST api/shell-env/restart`，最多等约 120 秒看启动时间是否变化。忽略只对当前页（`shellEnvIgnored`），不写入存储。[`tests/shell_env_browser.py`](../tests/shell_env_browser.py) 覆盖这张表的忽略、重启和 Hub 操作。

### 弹窗外观

`appAlert` / `appConfirm`（[`web/popup.js`](../web/popup.js)）用与新建会话、回收站相同的居中 `dialog.app-dialog`。消息含空行时第一行当标题。Esc 或 × 等于取消。带操作按钮的浮动卡（版本更新、登录环境、登录失效、缺陷报告回执、链接候选选择）进 `#float-stack`，不抢焦点。[`tests/popup_browser.py`](../tests/popup_browser.py)。
DELTA（BUG-20261019-112505-a272c2）：浮动提示卡按内容收缩，最大 440px 且不超出容器；短回执不再固定占满宽卡，长文继续换行。实际提交回执覆盖见 [`tests/optional_report_browser.py`](../tests/optional_report_browser.py)。

DELTA（BUG-20261016-083529-776b9e）：浮动卡宽度受缩放后的容器约束，高度按界面缩放折算；多个卡片超出可用高度时可滚动访问，顶部不裁切。窄卡片的环境变化表将机器名独占一行，长变量名换行。长错误确认框的正文与操作区可滚动访问；报告对话框的移动端高度约束不能覆盖缩放补偿，新建／报告的 CLI 选项在极窄表单中换行。会话操作／视图菜单按缩放折算可用高度；右键、文件、分组与工具栏子菜单统一在视口坐标中限位，再换算为 CSS 坐标；子菜单左右放不下时改放上下方，保持触发按钮可点击。[`tests/overlay_layout_browser.py`](../tests/overlay_layout_browser.py) 覆盖明暗主题、手机／横屏／桌面、50–150% 缩放及对话框、模型菜单、重启进度和叠放提示。

---

## 2. 侧栏：嵌套、筛选、分组、多选、未读、深链、资源

渲染入口是 `renderSide` / `patchSide` / `groupBy`。列表数据来自 `GET api/sessions`，增量签名 `GET api/sessions?sig=`，能力 `list_delta` 时走 [`web/list-sync.js`](../web/list-sync.js) 的 `expand`。`ui_events` 时用 `EventSource api/events`（`startUiEvents`），页面隐藏会停。空闲页不拉未选中会话的正文。[`tests/list_delta_browser.py`](../tests/list_delta_browser.py)、[`tests/ui_events_browser.py`](../tests/ui_events_browser.py)。收到列表失效（`sessions`）或连接基线（`initial`）时派发页面事件 `sessiondock-ui-sessions`，分组和迁移任务据此刷新。选中会话的正文订阅之外，SSE 正常时仍每 20 秒兜底对账一次（`tickSync` / `BACKUP_MS`）：正文订阅可能静默停滞而 `readyState` 仍为 open，这一兜底不是冗余，保留不变。空闲请求预算：[`tests/idle_requests_browser.py`](../tests/idle_requests_browser.py)。

页面首次读取使用普通会话列表请求，带 `sid` 的刷新也复用节点的会话索引缓存。
左栏在拿到会话目录前保留加载提示，计数显示占位。目录和已到达的终端、SDK 启动记录一起进入列表。
深链目标缺失时才强制读取完整目录，以查找刚落盘的会话或按需模式省略的子会话。
[`tests/hub_browser.py`](../tests/hub_browser.py) 在终端列表先返回时阻塞会话目录，验证刷新、深链恢复和计数。

DELTA：主会话和子代理标题可用 Tab 聚焦、Enter 打开；星标与展开按钮保持独立。

同源项目嵌入通过 `project` 让会话、终端列表及事件流使用同一工作目录范围。范围包含目录
本身和子目录，列表增量基线按范围保存。目录变化、节点状态和连接恢复继续触发相应刷新。
DELTA（Windows 项目）浏览器与后端按目录段匹配盘符和 UNC 路径，忽略大小写及正反斜杠差异。
例如 `C:\Work\app` 包含 `c:/work/APP/src`，不包含 `C:\Work\app2`。新建会话沿用项目路径的原始写法。
[项目嵌入浏览器套件](../tests/project_view_browser.py)覆盖 Hub、旧节点兼容及目录前缀边界。

### 四种列表

- **项目树**：按机器与目录分组。路径过长时 `fitTimelineDirectories` 压缩。目录颜色见下文“目录配色”。
- **按目录聚合**（DELTA）：只按完整工作目录路径分组，不同机器的相同路径放在一起；同名但路径不同的目录仍分开。组内沿用活动时间排序、筛选、折叠和嵌套，每行复用已有机器标识与目录样式。所选视图持久化。[`tests/hub_browser.py`](../tests/hub_browser.py)。
- **时间轴**（默认）：按时间分组。
- **会话分组**：只有 `metadata` 能力允许时，工具栏及列表视图菜单才提供会话分组。否则若存的是 `group` 会退回 `tree`。见下文分组。

**DELTA：顶栏选项可自选常驻。** 新用户默认按需展开、时间轴及全部 Agent（BUG-20261110-154950-b63f40）；已有视图、折叠与筛选、常驻偏好继续生效。「⋯」始终可用，含「列表视图」「Agent 类型」「折叠方式」二级菜单。菜单复用工具栏的图标、选中状态与来源计数；点击选项执行原有切换或筛选，勾选框只控制是否显示在顶栏，取消勾选的选项仍可从二级菜单使用。视图默认常驻时间轴和目录聚合；工具栏与菜单顺序为时间轴、目录聚合、会话分组、项目树（机器×目录）。Agent 默认全部常驻，来源筛选默认全部开启；折叠方式默认三项均常驻，也可逐项取消。常驻偏好与当前视图、来源筛选和子会话模式分别持久化；全部取消时隐藏该分段，仍能通过菜单使用。来源菜单保留零会话不可用原因、右键/长按单选与恢复、当前机器和会话范围计数；能力未声明的会话分组不出现在任何入口。二级菜单支持方向键、Home/End、Escape 返回上级和点击外部关闭，窄屏保持菜单边界与选项文字可读。[`tests/toolbar_options_browser.py`](../tests/toolbar_options_browser.py)。

分组头可折叠。普通浏览的折叠在 `closed`（持久）。搜索态用另一套 `searchClosed`，不写回 `closed`。[`tests/search_no_fold_browser.py`](../tests/search_no_fold_browser.py)。大量同名目录下点击折叠和筛选：[`tests/sidebar_path_performance_browser.py`](../tests/sidebar_path_performance_browser.py)。

### 大列表可见区渲染

全部展开后行数超过 400（`SIDE_WINDOW_MIN`）时，每个展开组的 `.glist` 只放视口及上下各 600px 内的行，其余由首尾两个 `aria-hidden` 占位块（`.glist-spacer`）撑住高度；组标题全部保留。滚动和尺寸变化时 `layoutSidebarWindow` 只增删进出窗口的行，未变化的行沿用原元素（`placeSidebarRows`，与全量渲染同一套签名对账，离开窗口的行先删，保留下来的行不移动）。行高按行键记住实测值，未渲染过的行用同类行均值估计；`#side` 关闭了 `overflow-anchor`，窗口更新后按视口顶部的那一行补偿滚动位置。

时间轴路径必须先完成缩写，再测量并缓存行高；否则长路径的临时换行高度会被当成实际行高，滚动时只渲染少量行并露出占位空白。窄屏和跨日期分组滚动由 [`tests/sidebar_flat_scroll_browser.py`](../tests/sidebar_flat_scroll_browser.py) 覆盖。

窗口范围、顶部行滚动补偿及深链定位统一使用未缩放的布局坐标；屏幕坐标须先除以界面缩放比例。行高估算更新时，即使某组的渲染行范围未变化，也同步其占位高度，使最终布局与窗口计算一致。缩放 50–150%、宽窄屏、明暗主题、项目树／时间轴／目录聚合／会话分组、六来源及嵌套行的滚动和深链定位由 [`tests/sidebar_zoom_browser.py`](../tests/sidebar_zoom_browser.py) 覆盖。

目录配色（DELTA，原行为是全量会话里会话数前 8 且至少 2 个会话的目录才上色，其余为灰）：

- 侧栏视口（上下各多算 1/3 屏，滚入前就上好色）内的不同目录颜色互不相同；目录留在屏上期间颜色不变，滚动、筛选和刷新都不改它。`(未知)` 不上色。
- 只染最后一级目录。同屏另有同名最后一级但路径不同的目录时，向上多染若干级直到能区分；缩写成 `…` 的部分若落在这一段内也一起染色。
- DELTA（Windows 目录）盘符和 UNC 路径按目录段缩写、区分同名目录并着色。显示统一用反斜杠，文件操作仍使用原始工作目录。
- 内置 32 色，明暗主题各一组，对白底、暗底和选中底色的对比度都不低于 4.5:1。前 16 色色相相互拉开，平时只从这里取；后 16 色是前者的柔和近邻，只在前 16 色都已同屏占用时才启用；32 色都占满时，选同色行离得最远的颜色复用。
- DELTA：在“设置 → 外观 → 列表路径”中选择“完整路径”或“只显示上色部分”。单击行内目录沿用会话行的打开行为，不改变显示方式。“只显示上色部分”用完整路径计算上色段，不出现 `…`，完整路径仍在悬停提示里。设置存为本地偏好 `timelineDirectoryTintOnly`，行高缓存按该模式分开。
- 会话标题栏（标题后的简要元信息和 ⋯ 菜单里的元信息）中的目录始终显示完整路径，不受列表路径选项影响；颜色和上色段与左栏同一目录相同。配置 FileDock 时单击该目录在新标签页打开 FileDock（见 [files](files.md)），未配置时不是链接。左栏没显示该目录时用它的首选色，没有首选色就当场分配一个。元信息按基线对齐，数字使用等宽数字；路径和会话 ID 用左栏路径的字体，不再加底色块。
- 新上屏的目录先取首选色（存储的 `timelineDirectoryColors`）；首选色已被同屏目录占用时，取最久没上屏的空闲色，作为临时色，不覆盖首选色。首次上色的颜色即首选色，刷新页面后沿用。
- [`tests/sidebar_directory_colors_browser.py`](../tests/sidebar_directory_colors_browser.py) 覆盖同屏不重复、同名目录多染一级、滚动保色、回到顶部和刷新恢复、设置中切换路径显示及其持久化、单击目录不改变显示方式、标题栏目录与左栏同色且显示完整路径、明暗主题与后 16 色启用条件。

逻辑行序始终是每组的 `group._rows`，不依赖 DOM：多选拖选的范围按 `sidebarPickOrder` 计算，可以跨过未渲染的行；整组勾选、全选、计数照旧。深链、父会话链「显示」和选中都走 `sidebarRowNode(uid, agent, true)`，按估计位置滚过去再渲染并 `scrollIntoView`。侧栏里有文字选区或焦点时，所在行在滚动中保留在窗口内，选区不丢。层叠三角在窗口模式下只改 `group._rows` 再重排窗口。行数不超过阈值时仍全部渲染。[`tests/sidebar_scale_browser.py`](../tests/sidebar_scale_browser.py)。

左栏宽度 `width`，默认 340，最小 200。拖 `#drag`，双击回到默认。

DELTA：会话模式复用 SDK 的底部状态／用量样式；处理中、待回答、失败等状态移出消息列表。窗口名称统一为“5小时 / 7天”，Agy 按模型额度组区分，不将不同组的同周期额度混为一项。用量只读当前节点的额度快照，无数据时明确显示暂无数据，不启动 SDK 会话。浏览器覆盖：[`tests/conversation_status_browser.py`](../tests/conversation_status_browser.py)。

会话用量同时展示快照中的金币余额与重置卡数量，保留零值和无限额度；缺失字段不伪装为零，悬停可见记录时间和最近到期时间。底栏单行、超宽用量内部滚动，PTY 输入提示不覆盖用量；见[共用状态栏](sdk-ui.md)。

DELTA：SDK／普通会话的状态栏与 composer 始终显示，通过状态右侧的“启动”按钮启动当前模式，输入框点击只编辑草稿，不可用的发送与设置控件置灰；普通子代理不载入父会话草稿。终端全屏在所有屏宽隐藏 composer。切换视图及停止后保留草稿，见 [`tests/conversation_composer_visibility_browser.py`](../tests/conversation_composer_visibility_browser.py)。

### 行上能看见的东西

每一行：来源图标、运行/冻结角标、标题、目录、可选星标、可选分组名、可选资源格。子代理行文案是「子代理 · 类型 · 时间」（`agentMeta`）。「按需展开」默认仅主会话，保留箭头，点击后临时加载下一层子会话；子代理在平铺和层叠模式下都挂在所属会话下面；三角折叠的是子代理行或整棵子树，分层开关只决定「由会话发起的会话」是否缩进。打开子代理深链不会因此打开分层。[`docs/external-links.md`](external-links.md)、[`tests/session_deep_link_browser.py`](../tests/session_deep_link_browser.py)、[`tests/nest_tree_browser.py`](../tests/nest_tree_browser.py)。

运行角标：`paintItemStatus` / `paintStatusMarker`。冻结用暂停图标。有未读时显示数字；等待回答时是 `?`，标题带「等待回答」。颜色按当前 tmux/运行态现算，不把旧计数的颜色写进存储。后台命令的呼吸点：[`tests/process_activity_browser.py`](../tests/process_activity_browser.py)。

DELTA（BUG-20261110-141013-958813）：所有来源的主会话与子代理标题统一使用普通字重，运行状态变化不再加粗标题；运行状态继续由图标角标表示。[`tests/sidebar_title_browser.py`](../tests/sidebar_title_browser.py) 覆盖来源筛选、活跃筛选、目录与时间轴、状态更新和刷新，以及宽窄屏明暗主题。

星标：`toggleSessionStar` → `POST api/session/star`。忙碌时不重复发，避免多页面乱序。需要 `metadata`。父会话可见性：`POST api/sessions/fork-visibility`。Codex 回退后的父会话默认从左栏隐藏，标题栏有父会话链菜单（`renderForkChainMenu`）：打开、显示、隐藏。记录不存在时显示「记录已不存在」。

点已选中的行不改它的子树折叠；只有三角切换折叠。刷新后恢复选中的父行，保留它自己的折叠。深链定位左栏时，只展开能看见目标的祖先，并清掉挡住目标的来源、机器和活跃筛选。

### 筛选

DELTA（BUG-20261126-095139-fa70df、BUG-20261209-073400-b32c7d）：左栏搜索框旁的「筛选文件夹」从已载入的会话列表提取完整工作目录。Hub 上相同路径的目录使用同一个勾选项。打开时按各目录最近一条会话的更新时间倒排，选项及顺序保持到关闭。「筛选目录路径」输入框按不区分大小写的子串即时筛选目录选项，重新打开时清空输入。勾选立即更新左栏，和来源、机器、活跃状态及搜索共同生效。偏好存在当前浏览器。「全选」显示所有目录并自动包含新目录，「全不选」清空列表，两者作用于全部目录。被筛掉的会话仍可通过链接打开详情，目录筛选保持原样。[工具栏浏览器套件](../tests/toolbar_options_browser.py)、[Hub 浏览器套件](../tests/hub_browser.py)。

DELTA（BUG-20261127-001614-e8bf3d）：文件夹筛选将 `/tmp` 及其子目录合为 `/tmp/...`，Hub 上跨机器共用此项，排序取其中最新的会话。勾选后，新载入的临时目录会话也自动纳入。旧偏好选过任意一个临时目录时，对应的当前选择或上次多选视为选中该项。会话路径和左栏的按目录聚合继续使用实际目录。

来源 chip 和「Agent 类型」二级菜单：点击切换。当前机器上数量为 0 时 `aria-disabled`，原因是「在当前选择的机器上没有会话」，仍可聚焦，操作不改变筛选。不弹自定义 toast。

Hub 机器 chip：点击切换。`app.js` 的交互层拦截双击直选回调。离线不可选，原因来自 `nodeOfflineReason`。Hub 的机器或来源筛选变化后若正在全文搜索，会重跑 `runSearch`。

DELTA（BUG-20261126-094636-c012e0、BUG-20261126-120632-907ad1）：右键或触屏长按机器、来源或文件夹只选该项；对当前唯一选中项再次操作，恢复最近一次多选。只选另一项时保留原有多选记录。三种筛选分别保存组合，刷新后也可恢复；没有可恢复的多选时保持单选。恢复到文件夹「全选」时，新目录继续自动纳入。[Hub 浏览器套件](../tests/hub_browser.py)和[工具栏浏览器套件](../tests/toolbar_options_browser.py)覆盖筛选与恢复。

活跃/全部是单选分段，不是 chip。分层列表在「活跃」模式下，展开父会话会提示被活跃筛选隐藏的直接子会话数量（「有 X 个不活跃会话」）；所有子会话都已退出时仍保留折叠入口。计数遵守来源、机器、分组及隐藏父会话筛选，不计入分组数量或多选；搜索、平铺和会话分组视图不显示此提示，切回「全部」则展示实际子会话。

DELTA（2026-10-08）：机器和 Agent chip 的数量跟随「活跃 / 全部」范围，进程启停也刷新数量；Agent 数量继续按已选机器统计。机器、Agent 和顶部计数使用相同的可列出会话池，包括待落盘行。

### 清扫过期活跃会话

DELTA（2026-10-08）：顶栏清扫按钮（窄屏收进「更多操作」）读取完整会话目录及新鲜运行状态，列出最后更新时间距今超过设置天数的活跃会话（默认 2 天，即 48 小时）。范围包含所有已启用机器和 Agent、隐藏父会话及未展开的子会话，不受搜索、机器、Agent、分组筛选影响。未落盘启动没有可靠的最后更新时间，不纳入清扫；缺少更新时间、已退出、离线或状态读取失败的会话也不纳入。

DELTA（2026-10-08）：服务启动后及每隔 3 小时重新统计，关闭网页后仍运行。按钮显示最近一次数量，超过 30 个黄色、超过 100 个红色（30 个保持普通色，100 个仍为黄色）。只在内存保留按未更新天数汇总的数字与检查时间，不保存候选名单、不新增磁盘或浏览器持久缓存。天数设置变化立即重新汇总数字；悬停说明上次检查时间及部分机器不可读情况。首次未完成或首次失败显示 `?`，后续失败保留上次数量并注明错误。

网页首次加载及统计到期只读轻量 `GET /api/sessions/cleanup-counts`，不会触发新扫描。首次后台统计尚未结束时，每 5 秒读一次数字状态，完成后按下一次检查时间读取；页面休眠时暂停读取，恢复后补读。进入清扫弹窗时实时读取完整目录与运行状态并更新按钮；旧的后台统计不能覆盖较新的弹窗检查。停止时按钮同步逐项减少，复核发现仍在运行则恢复计数；关闭弹窗释放候选行。后台与弹窗检查均复用目录摘要和进程探测，不读取所有会话全文，也不调用模型。

用户在清扫弹窗点击「停止这些会话」后，再读目录和运行状态，只停止预览中仍符合条件的会话；取消不发送停止请求。复用普通批量停止的并发设置、请求标识和停止接口，保留会话记录及草稿。弹窗显示已停止、失败、未确认与复查跳过的数量，以及各项错误；离线机器明确显示为跳过，不报告为全部清扫成功。后台统计、打开弹窗和停止前复查均使用 Hub 的 `online_only=1` 范围：已知离线机器不进入候选读取，不下载或搜索其离线列表快照；范围由服务端当前健康状态决定。

停止过程中保留候选行及其 DOM，显示「等待停止 / 正在停止 / 正在确认是否退出」，每个确认停止的会话单独移除。状态固定显示在每行右侧，预览时也预留该列；桌面和手机均保持单行及稳定高度。长标题和原因省略显示，完整内容保留在悬停提示及文本中。失败和未确认项保留机器、Agent、标题及原因，不把整张列表替换成错误字符串。HTTP 200 且 `stopped:false` 只表示请求完成，不能计入已停止；批量结束时使用新的运行快照复核，仍在运行的项显示「停止后复查仍在运行」。没有可靠运行状态时保持未确认；真正已退出的无操作结果可在复核后计入完成。全部完成显示明确空态，刷新失败保留可读原因，不自动重试停止。

[`tests/session_cleanup_browser.py`](../tests/session_cleanup_browser.py) 覆盖活跃计数、筛选与折叠范围、取消、复查更新、逐项缩减与保留行身份、Hub 节点路由、部分失败、未确认、停止返回与运行状态不一致，以及手机入口。

### 嵌套与附属

`#nest` 用同组按钮选择「按需展开 / 层叠 / 平铺」，当前项使用 `aria-pressed`。偏好 `childMode` 保存所选档位（首档沿用 `hidden` 值）；旧 `nest` 偏好继续生效，首次默认按需展开。按需模式初次仅加载主会话与 `child_count`，保留展开箭头；点击后用 `expanded` 父身份列表请求各展开分支的直接子会话与子代理，更深层仍折叠且未下载。展开态只存本页 `lazyOpen`，收起释放该分支及后代，刷新页面或重入首档恢复全收起。轮询和重新扫描保留本页展开的分支，失败保留列表和重试箭头，过期响应不能重新打开已收起分支。切回其他模式重新加载完整列表；已打开的子会话详情仍可继续使用。

`S.nest` 默认关。层叠时，由会话发起的会话缩进在发起者下（`nestParentOf` / `nestTree`）。手动收起的发起者在 `nestClosed`（持久）。搜索态用 `searchNestClosed`，不写回。

附属会话详情的「更多会话操作」提供「上级会话」。能从目录识别时显示上级标题，否则显示来源和原生会话号。操作按 `nest_parent` 的节点、来源和原生会话号打开上级，会话显示方式仍按当前偏好。原生子代理继续通过主会话／子代理菜单切换。

上下文菜单和多选条有「附属到…」「解除附属」。点选父会话期间 `S.nestAttach` 不持久，Esc 取消。`POST api/session/nest`。成功且当前未开分层时会打开分层。跨节点手动嵌套：[`tests/hub_nest_browser.py`](../tests/hub_nest_browser.py)。Codex exec 扇出初始化 `nest_parent` 且选择在扫描/重启后仍在：[`tests/codex_exec_nest_browser.py`](../tests/codex_exec_nest_browser.py)。OpenCode 由工具 shell 发起的会话挂到发起者下：[`tests/opencode_spawn_browser.py`](../tests/opencode_spawn_browser.py)。

### 分组

[`web/groups.js`](../web/groups.js)，需要 `metadata`。

- `GET/POST api/groups`：创建、删除。分组集合在收到 `sessiondock-ui-sessions`、回到前台和休眠恢复时重读；事件通道正常时定时重读放慢到约 60 秒（兜底 Hub 合并节点页面直接改过的集合），断开时保持 10 秒；休眠、隐藏或编辑中不读。删除确认就是按钮本身，没有第二套确认框。离线节点时状态是「已创建/已删除；离线节点恢复连接后同步。」
- 分组视图底部「＋ 新建分组」，Esc 退出编辑并焦点回到按钮。
- 单选和多选行菜单的「分组 ›」打开 `#session-group-menu`：未分组或某个组名，单选勾。`POST api/session/group`。悬停（鼠标）展开，→ 打开，← 或 Esc 关闭。
- 分组菜单末尾「＋ 新建分组」就地输入名称，回车创建并将当前会话或多选会话归入新组；Esc 取消输入并回到「新建分组」，关闭菜单丢弃草稿。空名称不提交，创建失败保留名称和焦点以便重试。
- 行上显示「分组：名称」。目录里没有的组名不当成当前组。
- 待落盘的新建行不能分组。

[`tests/groups_browser.py`](../tests/groups_browser.py)。

### 多选

`S.picking` 不持久，刷新回到普通浏览。从行菜单「多选…」进入，点击行勾选，或用无修饰的主键拖选（`pickDragTo`）。

顶部选择栏仅有已选数量、全选／全不选和取消。多选态右键或长按会话行打开「所选会话操作」（`#pick-menu`），对当前勾选执行复制会话标识、分组、附属到…、停止或删除。打开菜单不改变勾选。Esc 先关闭菜单，再退出多选。

- 复制会话标识（BUG-20261206-032635-c3b9df）：一次写入选中会话的标识，每条沿用行菜单的机器、目录、Agent、原生 UUID 格式，以空行分隔。跳过没有原生 UUID 的行，没有可复制项时按钮禁用。复制后保留多选。
- 停止：只对选中的运行中会话，并发数用 `stopConcurrency`。选择栏下方显示停止进度，可展开查看失败、未确认和状态刷新错误。
- 删除：见第 5 节。Hub 上一次多选附属和慢批量删除：[`tests/hub_bulk_browser.py`](../tests/hub_bulk_browser.py)。

长按开行菜单时，若用户正在选侧栏文字，会取消长按（`sidebarTextSelectionProtected`），避免抢走选择。

行菜单（`#item-menu`，`openItemMenu`）按固定顺序分三段：复制会话标识、多选；分组、附属到…、解除附属、移动/复制整组…、隐藏父会话；停止会话、删除会话。段间使用现有边框色的分隔线。不可用项保持可聚焦并带 `aria-disabled` 与原因，点击不发请求。复制标识成功后静默完成，不显示 toast，也不覆盖已有停止结果；失败仍显示错误。复制标识：[`tests/session_identity_browser.py`](../tests/session_identity_browser.py)。

DELTA（BUG-20261031-074340-d55bcb）：第三段首项「停止会话树」只在有挂载子会话（`nest_parent` 附属，不含子代理）的行显示；按需模式收起的分支按 `child_count - agents` 判断。点击时读完整目录与运行状态，范围是此会话及全部挂载下级，不受筛选与折叠影响，复用多选停止的并发、确认（全部空闲时不确认）和复查规则；成功不提示，失败或未确认用「知道了」框列出原因，树中没有运行会话时说明并不发请求。分层或平铺下整树都没在运行时项目带原因置灰；停止或删除进行中也置灰。[`tests/session_tree_stop_browser.py`](../tests/session_tree_stop_browser.py)。

### 未读

未选中的会话用未读摘要，不拉已缓存的消息正文。`POST api/sessions/unread`（Hub 为 `api/nodes/{id}/api/sessions/unread`），`fetchUnreadSummary` / `flushUnreadBatch`。只计代理产生的新内容。主会话与各子代理分别以 `viewKey(uid, agent)` 存储未读，数字显示在各自的侧栏角标上。折叠后仍保留已跟踪的子代理计数，展开时显示。打开详情只清除当前视图的未读。已有主会话计数继续读取，打开主会话时清除。

[`tests/sidebar_unread_browser.py`](../tests/sidebar_unread_browser.py) 覆盖节点和 Hub。

### 深链与地址栏

`?sid=` 最长取 128 字符。形式：

- `source:nativeId`
- 裸 native id 或旧的内部 uid（旧链仍能落到那一行，新分享不用 uid）
- `source:ownerNativeId/agent:agentId`
- 单独的子代理 native id，经 `agent_items` 打开所属根会话下的那个子代理
- 可选 `node=`，用来区分多机副本

同一 native id 有多行时，只有它们经同一机器、同一来源的 `continued_in` 收敛到一行才打开；独立副本、断链或环保持不确定，不随便挑。深链优先于上次 `sel`。`openSession` 用 `push` 或 `replace` 更新地址栏；子代理写成 `?sid=source:owner/agent:id`。Back/Forward 走 `popstate` → `routeSession`。其它查询参数和反代前缀保留。

DELTA：从目录打开会话时保留目录的浏览器历史项。浏览器后退回到该项时，手机显示原目录，
桌面重新展开已收起的侧栏。同页往返保留列表视图、筛选与折叠状态，前进可重新打开会话。
手机用标题栏返回列表时新增不含 `sid`/`node` 的列表历史项，保留其它查询参数、hash 和上次会话选择。
列表刷新仍停在列表；外部会话深链优先于保存的列表偏好。
[`tests/session_link_reveal_browser.py`](../tests/session_link_reveal_browser.py) 覆盖节点与 Hub、
普通会话和子代理、浏览器／应用刷新、Back/Forward 及宽窄屏明暗主题。

Boot 时若上次 `sel` 是 `tmux:` 前缀的新建会话，会等 `api/term/list` 再打开（`openPendingSession`），避免列表先回来把导航冲掉。

已确认原生绑定的启动记录不再显示「新建会话 / 等待首条消息」。按需目录没加载所属分支，
不代表原生记录尚未生成；关闭分支或宿主退出也不撤销已确认的关联。原生会话遵守正常的
子会话折叠规则，展开所属分支后显示它的真实标题；尚未确认的启动仍保留等待行。
[`tests/child_modes_browser.py`](../tests/child_modes_browser.py) 覆盖桌面和手机的模式切换、
真实历史打开、折叠、已退出绑定及未确认绑定。

### 会话资源

DELTA：侧栏资源列及旧偏好已移除；会话资源从右侧「资源」tab 进入。

磁盘图标以硬盘为参照：读取箭头向上离开硬盘，写入箭头向下进入硬盘；两者使用相同的硬盘轮廓。读写字段、顺序与数值不因图标改变而互换。

[`tests/sidebar_toggle_browser.py`](../tests/sidebar_toggle_browser.py)。

会话资源对话框居中，四边保留间距，内容超过视口时内部滚动；由 [`web/session-resources.js`](../web/session-resources.js) 现建：标题「会话资源」，范围「仅当前会话」/「包含子会话」（默认 inclusive），刷新，关闭。合计说明：只加当前会话相关机器的已知数，缺失不是零，同一进程只计一次。子代理若没有可识别进程归属，不会被拆进共享 CLI。`GET api/session/resources?uid&scope`。404 文案：「此服务尚未提供资源统计，请更新服务端。」

抽屉打开且约 60 秒内有可信操作、页面未休眠时，`POST api/session/resources/probe` 申请短租约；关闭、休眠或空闲会释放。状态：未探测 / 启动中 / 探测中 / 失败 / 关闭。探测失败按节点列在对话框里。

[`tests/session_resources_browser.py`](../tests/session_resources_browser.py)、[`tests/resource_probe_browser.py`](../tests/resource_probe_browser.py)、[`tests/process_links_browser.py`](../tests/process_links_browser.py)。

### 侧栏缺口

以下操作的覆盖尚需逐项核对：星标与父会话链的全部菜单路径（星标/可见性在 metadata 套件里有一部分）。不据套件名称判断这些操作是否已有覆盖。

---

## 3. 搜索

输入框 `#q`，占位：「快速筛选… Enter 搜正文」。无需回车即筛选标题、UUID/UID、目录、机器名、Agent 名和模型名。空格分词，双引号是短语。

打字：`cancelSearch()` 退出全文结果，120ms 后 `renderSide` 做本地筛选（`matchesSearch` / `searchTerms`）。Esc 清空并退出。DELTA：组字期间的 Enter 与 Esc 交给输入法。大小写、全词、正则、AND/OR 存在 `opts`，默认全关、`mode: 'all'`（按钮显示 AND）。

- AND：全部词，可以落在不同消息。OR：任一词。
- 正则：整段输入当一个表达式，不拆词，AND/OR 按钮禁用。本地先 `reTerm`，无效则「正则无效」，不发全盘请求。正则匹配在 worker（[`web/regex-worker.js`](../web/regex-worker.js)）里，可取消。[`tests/conversation_performance_browser.py`](../tests/conversation_performance_browser.py)。
- 改选项：若已经在全文结果里，立刻重搜；否则只刷新本地筛选。

按 Enter 或点击「搜正文」发起全文搜索（`runSearch` → `GET api/search`，NDJSON）。DELTA（BUG-20261130-105325-73eed3）：有查询词时，筛选结果栏提供「搜正文」，包括筛选为零条的情况；手机键盘提示搜索。进度条 `#search-progress` 显示已扫描会话数、百分比、每台机器的准备中/扫描中/离线跳过/搜索失败/达到上限/已完成，以及「取消」。结果边到边画进左栏（约 50ms 合并一次），并给键盘一个任务间隙，使 Backspace/Esc 能中止。完成后左栏是命中列表，带「退出搜索 ×」。全文搜索切到全部会话，避免活跃筛选隐藏历史命中；默认返回全部命中，显式请求上限时仍提示截断。部分节点离线或失败会写进 `#stat`，不把不完整结果说成完整。

`search` 能力为 false 时不发 NDJSON，状态是「当前只能筛选标题和目录。」

提交全文搜索时换左栏结果并更新正文标注，保持已打开会话的滚动和展开状态。搜索态的分组折叠和嵌套折叠与平时分开，开始时是展开的。[`tests/search_no_fold_browser.py`](../tests/search_no_fold_browser.py)、[`tests/search_uuid_browser.py`](../tests/search_uuid_browser.py)。

**DELTA（BUG-20261208-034901-dd8052）：** 点击有正文命中的会话或子代理结果后，在打开的对话或 SDK 历史中滚到第一处匹配，标为当前命中。首尾窗口之间有历史缺口时，按时间顺序补页到首个命中页，保留实时读取游标。「正在定位匹配」允许中止补页，修改查询或离开当前会话也结束此次定位。验收见 [搜索](../tests/search_browser.py)和 [搜索高亮](../tests/search_highlight_browser.py)。

**DELTA（BUG-20261010-093039-38d9b1）：按需模式同样展开全文命中的子会话。**
全文结果里的独立子会话和子代理直接可见，主会话仅作为子代理的结构行时不显示命中摘要。
搜索里的箭头只折叠本轮结果，不请求普通目录的未命中分支，也不修改 `lazyOpen`；
下一轮搜索重新展开，退出搜索恢复原来的按需展开状态。本地标题筛选仍只筛已加载的分支。

会话内高亮：全文词也会标到已打开的消息上（`markMatches` / `markRegexMatches`）。标题栏出现上一处/下一处（`jumpMark`）和计数。高亮数量达到上限时，导航停在当前面板已标出的范围内。自动展开按查询和消息面板计算额度。

**DELTA（BUG-20261030-073051-f84944）：** 普通对话与SDK 的历史、实时消息共用
关键词高亮，计数与跳转使用当前视图，高亮预算按消息面板计算。修改查询或匹配选项
只更新标注，保留正文节点、滚动与手动展开状态；清空查询同时清除高亮和命中边框。
同一查询在面板增量刷新或复用历史节点后继续使用原有额度。短消息和始终完整显示的回答
不消耗自动展开额度。黄色边框／圆点只提示因额度用完仍折叠的长消息或过程，手动展开后显示关键词高亮。
验收：[搜索高亮](../tests/search_highlight_browser.py)。

右侧正文搜索与左栏全文是两条路径。审阅到的脚本覆盖了 UUID/UID 回车导航、搜索折叠隔离、可取消正则。AND/OR、大小写、全词在会话正文里的逐项点击，脚本头里尚需逐项核对。

---

## 4. 消息、工具、媒体、历史、分页

打开会话：`openSession` → `fetchMessages` `GET api/messages/{uid}`，可选 `start`/`head`/`agent`。随后 `EventSource api/watch`。增量对不上时 `scheduleDiffRecovery`，而不是沿用旧偏移重连。迁移读失败有可见重试（`renderMigrationReadFailure` / `retryMigrationRead`），不静默清空。

DELTA（重复点选）：在详情仍加载时再次点选同一会话或子代理，沿用在途的运行状态和历史读取。
导航或恢复取代旧读取时，SDK 丢弃已取消的结果。会话切换覆盖见
[`tests/session_switch_browser.py`](../tests/session_switch_browser.py)。

DELTA（弱网恢复）：首次正文读取和后续同步统一使用 12 秒无进展期限，收到响应头或正文分块重置计时。首次读取超时沿用可见错误与自动重试。前台所选会话的增量读取停滞时自动恢复连接，保留已加载内容。断网或正文同步失败时提示内容可能过期。通知流断开时立即通过普通请求补读列表、运行状态和终端状态，重连期间继续轮询。补读失败时提示，成功补读或收到并应用新连接的基线后清除提示。仅收到开头几帧就再次断开的连接继续退避。提示中的「刷新页面」执行浏览器整页刷新，沿用[未保存草稿的离页保护](conversation.md)。取消信号贯穿响应体，不在收到响应头时失效。
DELTA（重连合并）：自动恢复与 online 通知共用在途操作。开始恢复时取消当前在途的增量历史读取，
立即从已接受游标重读；同时重新订阅当前已连接 SDK 的浏览器事件流，获取最新快照，
不额外请求 SDK open、不重启任务。普通对话重建 watch，未运行／只读 SDK 不因重连而启动。
操作结束后允许再次恢复；保留草稿与历史，不自动发送输入。
覆盖见 [`tests/network_recovery_browser.py`](../tests/network_recovery_browser.py) 和项目嵌入窗口的 [`tests/project_view_browser.py`](../tests/project_view_browser.py)。

渲染：`renderSession` → `planTurns` / `appendMessages` / `msgNode`。角色包括 `user`、`user·subagent`、`assistant`、`assistant·subagent`、`thinking`、`tool`、`tool_result`、`question`、`answer`、`command`，以及事件行（`eventNode`）。子代理视图从标题栏下拉进入（`sessionViewRows`：主会话在前，运行中的子代理靠前并带绿点）。

### 回合与工具

`compactTurns` 默认开：已完成回合只留过程合集和最终结论。标题栏按钮在「展开所有过程」和「折叠已完成过程」之间切换，并写回存储。进行中的尾段保持展开，后面出现普通对话或任务结束后再封口（`sealTurnTail`）。

DELTA（BUG-20261111-113726-0d1e21）：本轮过程摘要采用中性色边框；调用错误只以
“调用报错 N”记录数量，不提升为整轮失败，也不推断已恢复或成功。展开后保留每次
失败调用的状态、退出码及原始输出；任务失败／中断继续由运行状态与中断标记表达，
不从历史调用错误推导。普通对话、SDK 历史与实时回放共用此规则。
验收见 [SDK 回合折叠](../tests/sdk_turns_browser.py)。

连续工具并成一组（`groupNode`），单条调用也使用 `×1` 摘要。执行期间也默认显示调用数量、前三条摘要与其余项数；只有整个消息流以工具调用结束时，该调用才在摘要下独立显示，与完成/失败状态无关；后面出现任何新消息便并入摘要。普通对话和SDK 使用同一摘要样式。用户打开过的组，后续追加仍保持打开。[`tests/tool_group_fold_browser.py`](../tests/tool_group_fold_browser.py)。大组默认折叠，只为消息流末尾露出的工具建立 DOM，其余展开才建立；再折叠再打开内容还在。[`tests/conversation_performance_browser.py`](../tests/conversation_performance_browser.py)。单组不必再包一层过程外壳。

DELTA（BUG-20261022-070639-43d4b2）：普通会话和SDK 共用工具行（`toolEntry`）。
连续组默认收起；仅整个消息流最末尾的工具留在摘要外，后续文字、思考、用户输入或其它消息都会结束该例外。
工具组顶部摘要及按钮在展开后保留原位，同一按钮再次点击收起，切换时保持滚动位置；不提供底部长条收起按钮。
展开组后按原有工具样式显示全部条目，不再逐条折成一行；参数按钮仅切换原始参数，
结果超过 8 行或 1,600 字时默认收为约 8 行高度的内部滚动区，首次显示及收起时定位末尾；
展开全文后完整铺开，不限制高度、不保留内部纵向滚动条。文件差异保留高度预览和显示选项。
本页手动展开组、参数和结果的选择在增量更新中保留，重新加载恢复默认。
实时更新复用工具组及未变化的摘要行；数量、错误标志和新增摘要按需更新，避免重复高亮造成闪烁。
DELTA：SDK 实时工具组收起时可见摘要和尾调用照常高亮。折叠卡片的待处理高亮延迟到
展开或成为可见尾调用时，使用该卡片的最新文本；已经高亮的原文在收起时保留。
回合外层规则不变，审批/问答卡不折进工具组。
[`tests/tool_progress_browser.py`](../tests/tool_progress_browser.py) 覆盖节点/Hub、普通对话与 SDK 的结果到达、手动查看、后续调用和后续非工具消息。
[`tests/sdk_turns_browser.py`](../tests/sdk_turns_browser.py) 和
[`tests/rich_tools_browser.py`](../tests/rich_tools_browser.py) 覆盖实时更新与历史操作。
DELTA（BUG-20261115-043012-a301cc）：工具参数、输出、Markdown 代码块和文件差异默认自动换行；
参数与输出共用“保持原行／自动换行”按钮，diff 保留已有切换按钮。原文不变，
流式更新保留用户选择。气泡包含当前文本光标或完整选区时才开放内部纵向滚动，
其它时候纵向滚轮及触摸拖动滚动外层会话，程序定位末尾仍有效。
DELTA（BUG-20261119-140920-82c6be）：内容超出宽度时，气泡始终可横向滚动。
点击其它气泡或聚焦输入框关闭内部纵向滚动。正文始终只读，不通过 `contenteditable`
制造光标，不主动开启浏览器的光标浏览模式；原有选字、复制和输入焦点行为保留。
用户正文、思考、工具输出和文件差异的收起预览统一保留全文，首次显示与再次收起时定位末尾，
不再以截掉 4,000 字后的内容充当预览；展开后完整铺开。气泡不显示蓝色轮廓，
点击正文、悬停工具标题或聚焦展开按钮均不改变气泡边框。
DELTA（BUG-20261115-160737-2a51fa）：长正文、思考、排队正文、工具参数／输出、文件差异及事件详情的上下留白位于滚动视口外；定位末尾、内部滚动和展开／收起后仍保留间距，不改变滚动启用条件或原文。
DELTA（BUG-20261120-125152-47b539）：气泡内还有正文被纵向裁切时，仅在对应的上缘或下缘渐隐。
滚到端点即恢复该侧的完整对比度，全文铺开和无需纵向滚动的内容保持清晰。
验收见 [气泡间距](../tests/bubble_spacing_browser.py)、[工具输出](../tests/tool_output_browser.py)、
[SDK 共用界面](../tests/sdk_shared_ui_browser.py) 与
[普通会话](../tests/remaining_ui_conversation_browser.py)。

DELTA：节点和 Hub 在本机的 `POST /api/syntax/highlight` 中使用[嵌入式语法规则](../crates/sessiondock/src/syntax/render.js)识别语言并生成高亮 HTML。普通对话、SDK 历史和实时输出先显示原文，再按批发送需要着色的正文、命令、工具输出或 diff 行。请求数组每项含 `kind`（`code`、`command` 或 `tool`）、`source` 及可选 `language`、`path`。返回数组按原顺序给出高亮 HTML、语言和检测状态，纯文本项为 `null`。支持分段显示的页面发送 `chunked: true`。对长结果，服务端返回独立的着色片段和原文 UTF-16 结束位置；跨段注释、字符串的语法状态延续。长围栏按行分组显示原文，高亮返回时复用行组，只给视口内的片段建立着色节点。原文或语言已经改变的气泡丢弃迟到结果，请求失败时原文仍可读。[`tests/render_assets_browser.py`](../tests/render_assets_browser.py)。Diff 行着色（`paintToolOutputDiff`）。带 `changes` 的文件修改走左右/行内 diff（`fileDiffMarkup` / `paintInlineFileDiff`），可切换换行。围栏图保持终端列宽，不因中文等宽字体挤乱。[`tests/code_diagram_browser.py`](../tests/code_diagram_browser.py)。

DELTA（Codex 执行中命令输出）：命令栏用 shell 规则。工具卡按 `outputDelta` 就地追加原文，
高亮端点的 `kind: stream` 只接收新增完整行，最后一个未完行即时显示原文，完成时补色。
返回的 UTF-16 字符范围标注词元颜色，`continuation` 延续跨行字符串、注释及代码块语言。
页面分段保留原文，在支持 CSS Custom Highlight 的浏览器里只对可见文本范围注册颜色。
单文件 `cat` 的字面量路径提示输出语言，多个操作数、管道和重定向不据首个文件推定
整段输出。混合 stdout 使用明确标注的代码围栏、命令提示符和代码特征切分。
已有 diff 只更新未完成的末行及新行。完整回执改写 stdout 或断线取得新快照时以
服务端文本重建，解析状态被回收后按原文重新建立一次。
[工具增量浏览器验收](../tests/tool_progress_browser.py)。


DELTA（2026-10-18 按气泡类型收缩）：助手正文（包括过程说明、计划、最终回答）
完整展示，不按字数或高度裁切。用户输入、思考等辅助正文除 4,000 字阈值外，
也按实际渲染高度提供 340 px 预览；短字数、多行或窄屏折行的内容同样有“展开全文/收起”，搜索命中仍沿用
原来的自动展开规则。文件差异默认显示路径、增删统计和 340 px 高度预览，可展开全部差异；切换并排、统一和换行保持显示。
Agy 设置通知默认收为旧值 → 新值的一行摘要，完整说明按需展开；已识别的命令/文件
结果头收进“原始记录”，有效输出使用同一末尾滚动预览和全文展开。回归见
[`tests/agy_message_presentation_browser.py`](../tests/agy_message_presentation_browser.py)。

DELTA（BUG-20261126-135117-0033ca）：普通对话和 SDK 的正文气泡按内容收缩，顶部时间和操作栏独立排布。
用户输入、命令和回答靠右，助手正文靠左。验收见[消息顶部栏](../tests/message_headers_browser.py)。

Markdown（`md` / `blocks` / `inline`）和公式（`renderFormulae`，按需加载 KaTeX）。公式库失败时正文仍在。审阅到的脚本头没有单独点名 KaTeX 渲染，标为缺口。原生标签族：[`tests/native_tags_browser.py`](../tests/native_tags_browser.py)、[`tests/history_browser.py`](../tests/history_browser.py)。

DELTA（BUG-20261203-113113-1bcddd）：普通对话、SDK 历史及实时消息共用公式定界规则。单美元公式的起始符后及结束符前必须紧贴正文，结束符后不能紧跟数字。`$$…$$`、`\[…\]` 和 `\(…\)` 仍可标记公式。美元金额保留原文与正文字体。验收见[渲染资源](../tests/render_assets_browser.py)和[SDK 会话切换](../tests/sdk_switch_browser.py)。

DELTA（BUG-20261126-135344-8db5d6）：普通对话和 SDK 共用的 Markdown 使用随前端分发的 Mermaid Tiny 按需渲染闭合的 `mermaid` 围栏。长节点标签先换行再测量，流程图按分组标题的高度为标题和首排节点留出间距。图表使用对话可用宽度，按方向和复杂度预留高度。默认阅读缩放为 90–100%，每次加减 10 个百分点，可点「整图」缩到适合视口，或打开「放大查看」。内嵌和放大窗口都可开启「拖动」，直接按住图表平移，再点一次即可选择 SVG 文字。节点、连线和分组颜色随页面主题切换。全文搜索命中时优先显示高亮源码，仍可手动切回图形。库加载失败、语法错误或不支持的图形时显示源码。节点与 Hub 的 Chromium 验收见 [Mermaid 围栏](../tests/mermaid_browser.py)。

DELTA（BUG-20261126-063413-4c1ccb）：用户输入、命令与回答的绿色气泡在明暗主题中各用同色系行内代码衬底，文件路径和普通链接使用对应主题的链接颜色。代码围栏沿用面板底色。宽窄屏、节点／Hub 的普通对话与 SDK 历史见[气泡间距](../tests/bubble_spacing_browser.py)。

DELTA（BUG-20261020-081844-534008）：正文增量更新保留同位置、同内容及语言的代码围栏
节点、高亮、语言标签和滚动位置；后续文字增长不再使已完成代码反复退回纯文本。
代码内容或语言改变时重新渲染。沿用按内容收缩的气泡宽度，不固定生成中的气泡大小。
SDK 的增量事件、宽窄屏及明暗主题覆盖见
[`tests/sdk_shared_ui_browser.py`](../tests/sdk_shared_ui_browser.py)。

DELTA（BUG-20261012-054602-f0bb43）：Markdown 同类列表条目之间的空行不再切断列表，
有序列表按首项编号连续计数（包括原文每项都写 `1.` 的形式），保留非 1 的起始编号。
普通段落、标题、代码围栏或有序/无序类型切换仍结束列表；不跨消息续号。
沿用现有列表样式。宽窄屏、明暗主题及重载回归见
[`tests/render_assets_browser.py`](../tests/render_assets_browser.py)。

DELTA（BUG-20261105-075749-d52ddc）：时间统一显示在每条消息上方，
移除原先按 5 分钟空档／20 分钟周期插入的分块时间条，包括展开的过程内部。
时间来源与操作见 [SDK 界面合同](sdk-ui.md#消息顶部信息与操作)。

活动行 `renderActivity`：`working` / `waiting`。旧进程的 working 在 CLI 已不在时不显示。等待回答参与侧栏 `?`。

中断回合有单独标记（`markInterruptedTurn`）。Codex 侧线程在终端里可见时，对话页说明仍跟随 main thread，并提示终端里 Ctrl+/ 可切回（`renderTerminalThreadNotice`）。[`tests/legacy_browser.py`](../tests/legacy_browser.py) 覆盖提示出现和清除。

### 媒体

图片类型：PNG、JPEG、GIF、WebP、AVIF、BMP。无法识别的候选略过，周围文字仍在。消息 JSON 不带原始历史字节。

`imageHtml`：懒加载、`no-referrer`、固定宽高（若有）、失败显示「图片不可用」并可诊断重试（`mediaImageFailed` / `diagnoseMedia` / `reloadMediaSession`）。外链 HTTP(S) 由浏览器直接拉，页面不代理。本地引用走会话文件服务。

一条消息先显示有限张，其余是「还有 N 张图片，加载下一批」（`mediaMoreHtml`）。游标不可用时按钮禁用：「还有 N 张图片暂不可加载」。续页 `GET api/messages/{uid}/media-page`，校验不过则「图片分页响应与当前消息不匹配；请重新载入当前会话。」续页不推进实时 checkpoint。

[`tests/media_browser.py`](../tests/media_browser.py)、[`tests/media_files_browser.py`](../tests/media_files_browser.py)、[`tests/media_continuation_browser.py`](../tests/media_continuation_browser.py)。

### 历史分页

能力 `history_pages` 时，长会话中间是缺口按钮：「加载中间 N 条消息」（`historyGapNode`）。点击 `loadHistoryPage`，默认连翻直到填满（`HISTORY_PAGE_CHAIN`）；再点中止。按钮上能看到进度。没有该能力时，同一按钮走 `loadFullHistory`。

`GET api/messages/{uid}?window=1` 先给头部少量加尾部一窗。`GET api/messages/{uid}/page?cursor=` 把中间插到已有尾部之前，不推进、不回滚实时尾，也不停 watch。响应和当前缺口对不上时保留已有历史，提示重新载入，不静默清空，也不改去拉无界全文。授权丢失时用 `partial.resume` 再要一页。[`tests/history_pages_resume_browser.py`](../tests/history_pages_resume_browser.py)。合同在 [`docs/history-pages.md`](history-pages.md)。

滚动：贴底跟随（`stickBottom`），用户上翻后不抢。增量插入尽量保住当前消息锚点（`mutateKeepingMessageAnchor`）。打开会话、搜索跳转用 `jumpWithinConversation`。

### 文件引用

消息里的路径、`file://`、带行号的引用变成链接（`referenceLink`）。右键 `#file-menu`：复制完整路径、复制所在目录、下载、复制链接、在新标签页打开。解析在点击时 `POST api/session/resolve-files`，不在每次 SSE 上做。网页链接另走「复制链接 / 在新标签页打开」。`files` 能力关闭时菜单会说明当前不能解析。

DELTA（BUG-20261129-155419-ed3999、BUG-20261206-095632-2af8bd、BUG-20261209-075939-5da111）：启用 Labdesk 集成时，普通对话和 SDK 消息（含展开的思考记录）中的实验号及步骤引用可在新标签页打开 Labdesk。页面首次出现候选编号时异步读取 Labdesk `/api/overview`。有前缀的编号按项目简称解析。无前缀的编号按会话工作目录匹配登记的项目目录（`dir`，缺省时用项目键）。匹配按完整目录段，优先最近的项目目录，同层优先更具体的路径。前缀仅在链接目标中补全，链接文字沿用消息原文。例如 `m2` 及其子目录中的 `E011` 显示为 `E011`，点击打开 `M2-E011`。目录或简称未知、有歧义时按原文显示。页面可见且仍有候选编号时约每分钟刷新，刷新失败保留上次成功的数据。正文和行内代码均支持 `N16-E006/S001`、`N16-E006 / S001` 和对应的无前缀写法。显式网址、文件路径和代码块沿用各自的处理。

左键打开 `file.html?...&open=1`，再跳到 FileDock。见第 7 节。[`tests/files_browser.py`](../tests/files_browser.py)。

### Claude 时间线固定

Claude 在终端里双 Esc 回滚后，对话跟着显示到回滚点，标题下通知「已同步终端里的回滚，显示到回滚点为止」，没有取消按钮；下一条原生输入后通知消失。页面上没有发起回滚或固定显示的入口。

[`tests/rewind_cli_browser.py`](../tests/rewind_cli_browser.py) 覆盖 CLI 自己回滚后对话跟着变。

---

## 5. 输入、草稿、问题、审批、动作、新建、克隆、移动、回收站、反馈

输入区 `#composer`。SSH/纯 PTY 会话没有对话归档：终端在输入框上方，输入框只有文字和发送，没有附件和 Esc。Agent 会话默认对话页，终端可切换。

**DELTA（外部运行状态）** 直连使用本机能力，Hub 使用 `api/term/list` 中会话所在节点的能力。节点明确声明 `live:false` 或 `live_partial:true` 时，已识别的运行实例仍按实际状态显示。Windows 通过对应文件识别 ChatGPT Desktop 已打开的 Codex 会话，只允许查看。对于已落盘且没有运行证据的主会话，本节点已成功完成部分扫描时，CLI 和 SDK 输入区显示「未检测到外部 CLI」。扫描不可用、失败或尚未确认时显示「外部状态未知」，更具体的告警优先。两者都保留启动和删除确认。点击「启动」时提示先检查原窗口，取消不发起启动，确认只继续启动所选模式。已识别的外部 CLI 仍走单独的接管确认。SDK 接管只有收到明确的停止成功结果才继续打开会话。单条或批量删除涉及尚未排除外部运行的会话时，确认框会提醒先核对外部 CLI 已退出。旧节点缺少这些字段时保留原有行为。见[接管浏览器套件](../tests/composer_takeover_browser.py)。

### 草稿与发送

服务端每个逻辑会话一份草稿：文字、引用、附件元数据、提交 ID、修订号。`GET/POST api/session/conversation`。浏览器里的旧 `composerDraft.*` 和 IndexedDB `composer-drafts` 只在导入时读一次（`importLegacyComposer`），成功后删掉本地副本。

行为（[`docs/conversation.md`](conversation.md)，实现在 [`web/term.js`](../web/term.js) 的 `composerDraft` / `persistComposerDraft` / `submitComposer`）：

- 打开或切换会话只读草稿，不立刻保存。输入框在第一次读取返回前禁用。
- 正在编辑的页面赢；空闲页面跟随服务端修订。不做字段级合并。保存冲突重读再写，最多两次，仍失败才显示错误。
- 每次编辑立刻标未保存，150ms 合并后写入。刷新只能恢复服务端已确认的内容。未保存文字或未上传完的附件会触发离页提醒。
- 附件先暂存再在发送时发布到会话目录 `sessiondock_attachments`。选择时和上传时都按 512 MiB 检查。每个草稿最多两路并发上传，卡片有排队、进度、取消、失败重试。图片预览超过 32 MiB 或读不回时用类型图标。
- 一次粘贴超过 5 个文件或合计超过 50 MB，先确认（输入框、报告、控制台同一规则，`confirmPastedFiles`）。取消则不暂存。文件夹不能直接粘贴，提示先压缩；若同时有普通文件，确认那些文件后再提示文件夹。只有 `text/csv`、没有 File 时，做成一个 csv 附件。带文件的粘贴会吃掉同剪贴板的 text/plain，避免贴两次。
- 拖放文件到输入区（`bindFileDrop`）。
- 引用：附件菜单「引用文字」，或对话里选中的文字（最多 16000 字）带进引用卡。
- 桌面 Enter 发送，Shift+Enter 换行。窄屏 Enter 只换行，只能点「发送」。IME 组字期间不发送。
- 输入框为空时 ↑ 打开本会话输入历史（`openComposerHistory`），↑↓ 选择，Enter 填入，Esc 关闭。`GET api/session/input-history`。
- 发送按钮以服务端 `input` 为准（`renderComposerInputStatus`）。非 ready 的原因显示在输入框旁，草稿仍可编辑。恢复 ready 后启用发送，不自动提交。受阻时按 Enter 不弹「发送失败」。CHECK 超过 5 秒显示超时并继续轮询。纯终端或输入框被藏起时停止 CHECK。
- 发送中按钮显示「上传 i/n」「发送中」。失败：「发送失败，输入保留：…」，焦点回到输入框（若用户没去点别处）。成功后已发送内容从草稿清掉。
- 排队气泡在对话末尾：「已发送，等待 CLI 处理」，随后可变成「已进入 CLI 队列，当前步骤结束后处理」。可关闭一条排队记录（`POST api/session/conversation/queued/dismiss`），不重发。原生记录对上后气泡消失，没有成功 toast。Codex 内置命令发送成功后不进这个等待队列。Esc 退回编辑区的那条会标成「已被 Esc 退回终端输入框，CLI 未处理」。
- 版本过期时发送和添加附件禁用，草稿仍可编辑保存。见第 8 节。

[`tests/send_browser.py`](../tests/send_browser.py)、[`tests/send_codex_attachments_browser.py`](../tests/send_codex_attachments_browser.py)、[`tests/send_native_codex_browser.py`](../tests/send_native_codex_browser.py)、[`tests/grok_send_echo_browser.py`](../tests/grok_send_echo_browser.py)、[`tests/hub_draft_recovery_browser.py`](../tests/hub_draft_recovery_browser.py)。Hub 启动时按节点发现保留草稿：成功节点本页只读一次，失败节点退避，离线跳过，上线再试；当前会话的修订同步不受这个发现缓存影响。

输入历史的 ↑ 面板、512 MiB 边界提示、离页提醒的文案，审阅到的脚本头尚需逐项核对。

### 问题、信任、审批、屏幕菜单

历史里的问题渲染成题卡（`questionNode`）。正在问的卡可以点。单选题：Claude 用方向键把光标夹到真实选项再按数字；Codex 用数字直选；审批用选项上的助记键，不用数字菜单（[`web/cli.js`](../web/cli.js)）。Grok、OpenCode 走基类，基类不猜测按键。多题单选（Claude）在网页上每题选一项再「提交答案」，按键分组发送，组间约 50ms。多选或无法直答时文案是「多选或多题请在原生终端回答」，并提供「打开终端」和「取消」。

画面菜单（`kind: screen_menu`）复用同一张卡，另外有：多选同步勾选、当前页文字、下一页/返回/提交等 `actions`、取消（仅当给了 `cancel_keys`）。文字草稿存在页面内存（`screenMenuTextDrafts`），轮询不把正在打的字清掉。点击前重新 CHECK 同一语义 ID，再按新画面算按键。菜单消失、换了会话或选项变了，就不写。密钥类字段不在网页里填。

目录信任：Codex 预启动文件夹信任走对话区题卡。[`tests/startup_question_browser.py`](../tests/startup_question_browser.py)。Claude 工作区信任在 hook/历史之前，同一套卡。[`tests/startup_claude_browser.py`](../tests/startup_claude_browser.py)。Claude 题卡点到正确原生选项：[``tests/question_browser.py``](../tests/question_browser.py)。四个 CLI 的源码菜单清单在 Chromium 里点：[``tests/cli_menus_browser.py``](../tests/cli_menus_browser.py)。

发送在 `cli_question` 时被拒绝，输入保留。回答走终端按键，不走 SEND 正文。

Esc 按钮 `#cesc`：`sendComposerEscape`。Claude/Codex 在忙碌或输入非空时，Esc 是中断或取消，不是回滚。空输入 650ms 内第二次 Esc 才打开原生 TUI 的回滚/编辑（`revealNativeTerminal`）。Grok/OpenCode 的基类不把双 Esc 当成回滚。

用户主动打开终端后，当前这张题卡记为已看过；后台刷新终端列表不能再因为它把终端关掉。新的问题 ID 仍可自动把对话拉回来。

### 标题栏动作

DELTA：四联视图之后按星标／过程折叠／搜索、运行控制（启动停止、暂停恢复、接续）、迁移／报告的顺序排列；运行控制整组折叠并与两侧操作分隔。左右会话菜单均移除重复的「会话信息」，只保留四联「信息」入口。

`head` 里可见：

- 手机返回列表。
- 有子代理时，标题旁的独立箭头打开主会话／子代理菜单。标题文字在已连接且支持改名的 SDK 主会话中打开[改名弹窗](sdk-ui.md#会话改名)，其余状态显示为静态文字。
- 父会话链或子会话菜单。
- 四联视图入口按「对话、终端、信息、资源」排列，复用顶栏分段按钮。对话与终端是明确选择，重复点击终端不会切回对话；信息与资源统一占满会话标题栏下方的内容区，保留侧栏和四联切换入口；切回对话或终端不丢弃会话状态。信息复用既有信息页的嵌入模式，资源复用统计视图并在离开时释放探测租约。DELTA（2026-10-15）：四联入口不再跳转整页或弹出模态框；侧栏资源格只显示摘要，不启动探测。待落盘或能力未开放时保留信息入口并解释不可用原因。DELTA（BUG-20261015-122122-e6a37e）：替代原单一控制台切换按钮及资源右侧抽屉。控制台连接（`bindConsoleButton`）不可用时用原生 tooltip 和 `aria-description` 说明原因，不弹浮层、不打开空终端。Hub 上按节点能力灰掉。
- 星标、展开/折叠过程、搜索导航。
- 冻结现场 / 恢复运行（`renderSessionFreeze`）。需要 `session_freeze`、已加载的终端列表、以及可验证的 `instance_id`。否则按钮在，但是不可用，原因分别是：正在读取、当前节点不支持、状态已失效、没有可验证实例。成功后会话区覆盖「会话已暂停」和恢复按钮，不放进全局浮层。`POST api/session/freeze`。[`tests/session_freeze_browser.py`](../tests/session_freeze_browser.py)。
- 报告当前会话问题。
- 迁移会话树。顶栏需要 `session_clone_local_codex === true`。DELTA：入口打开可勾选树，不支持来源或运行中会话也可作为树的上下文；其选框置灰，支持且停止的成员默认全选。跨机归属关系保留，原生依赖联动选择；没有复制或生成新 ID 的选项。待落盘行沿用不可用提示。
- 停止和删除是独立动作；运行中的会话先停止，再删除。删除父会话会标记待删除并进入回收站，父会话链仍保留显示/隐藏入口。待删除、恢复和级联彻底删除遵守[回收站合同](trash.md)。尚未被对话占用的新建启动是删除这次启动。

停止：`POST api/session/stop`。成功只更新运行状态；失败及结果不确定使用 `appAlert` 的「知道了」框，停止失败保留会话。

删除确认见下。

更窄时这些动作收进会话头的 ⋯（`bindSessionActions` / `layoutSessionHead`）。Esc 关菜单。
标题栏批量测量候选动作，再按原优先级保留可容纳的前缀，其余放回菜单；
不为每个动作交替修改 DOM 与读取尺寸。菜单专属操作不参与平铺。

DELTA（BUG-20261014-151938-1ad4cb）：后台能力/迁移任务刷新不得关闭已展开的会话菜单。
菜单展开期间继续同步动作状态，但延后标题栏折叠重排，保留菜单项焦点和元信息选区；
用户关闭菜单后按最新状态排版。点击外部、Esc、执行菜单动作和窗口变化仍按原规则关闭。
[`tests/session_menu_refresh_browser.py`](../tests/session_menu_refresh_browser.py) 通过真实 Hub
迁移任务 HTTP 刷新验证 675/390/1280 px、明暗主题下的菜单保持、焦点与关闭/导航操作。

DELTA（BUG-20261015-135638-c5bbf6）：信息页根文档允许垂直滚动，嵌入时内容在固定会话标题栏下滚动。
资源页沿用现有滚动容器。两个视图的长内容必须能用实际鼠标滚轮到达底部；不得仅以
`focus` 或程序滚动验证可达性。宽窄屏、明暗、缩放、来回切换与读取失败后刷新由
[`tests/content_scroll_browser.py`](../tests/content_scroll_browser.py) 覆盖。

### 新建会话

DELTA（BUG-20261025-064641-d33d0e）新建和报告初始选择 Codex，保留已保存的显式选择。
[新建表单](../web/index.html)按 Codex、Kiro、CodeBuddy、Droid、OMP、Agy、Grok、
Claude、OpenCode、SSH 排列。来源按机器能力隐藏或禁用，接续时隐藏 SSH。

DELTA（SDK 默认模式）：启用 SDK 的节点上，新建 Codex 直接使用 app-server
`thread/start`，先显示未落盘创建回执，首条消息才由 Codex 写原生历史；UID 不变。
Codex 主会话默认打开 SDK，旧对话和终端视图保留为退役过渡入口。机器能力、回执和
模型来源见 [codex-sdk.md](codex-sdk.md)，验收见
[`tests/codex_sdk_create_browser.py`](../tests/codex_sdk_create_browser.py)。

`#new-session-dialog` 由 [new-session.js](../web/new-session.js) 的
`openNewSessionDialog` 打开，`createNewSession` 提交。

- **模型**　`createModelPicker` 按来源读取 `POST api/native-sdk/models`、
  `GET api/codex-sdk/models` 或 `GET api/term/models`。超过 10 项可搜索。
  浏览器记住模型和推理强度。模型目录缓存于内存和状态目录下的 `models/*.json`，
  `#new-model-refresh` 触发探测，失败保留旧列表。
- **启动回执**　侧栏用 `pendingStageMessage` 和 `workerStatusMessage` 显示待落盘进度。
  记录缺失时 `pendingRecordMissing` 给出提示。支持停止、删除或丢弃。
  Hub 列表暂缺行时仍按真实退出证据处理。单个来源根目录缺失不影响其他来源。
- **验收**　[模型](../tests/new_session_model_browser.py)、
  [跟随新会话](../tests/new_session_follow_browser.py)、[丢弃](../tests/pending_create_discard_browser.py)、
  [CLI](../tests/lifecycle_cli_browser.py)、[缺少根目录](../tests/missing_roots_browser.py)。

#### 新建机器与目录

DELTA（新建默认目录、推荐目录打开跳变、BUG-20261014-151919-677616、
BUG-20261015-153714-49d7c5）由 [nodes.js](../web/nodes.js) 和
[new-session.js](../web/new-session.js) 处理，见 [Hub 回归](../tests/hub_pending_state_browser.py)。

1. Hub 优先选当前会话所在机器，其次是唯一筛选的机器或上次选择。首选不可用时选第一台可用机器。
   项目视图用项目目录。普通新建继承当前会话目录（含待落盘会话），无当前会话时留空。
2. 普通新建在打开或换机时检查去掉首尾空白的路径，确认可用则保留原输入，否则清空。
   目录框空时显示「输入或选择目录」，提交提示「请选择启动目录」。
   「×」清空后保留焦点并显示最近目录，Tab 通过 `GET api/term/complete-dir` 补全。
3. 推荐目录合并保存的最近 8 条（`newDirs` 或 `newDirs.<nodeId>`）、常用目录和可用的主目录。
   附属会话和原生子代理不参与统计。继承目录不置顶。Hub 跨机候选去重后由目标机
   `POST api/term/check-dirs` 批量确认，无法确认的候选不加入。
4. 加载期间推荐区保持高度，显示「正在读取目录…」，完成后一次呈现排序结果。
   默认显示最近使用，用户输入后才按文本匹配。新输入、换机或重开后，旧请求不能覆盖当前选择。

DELTA（Windows 新建目录）最近目录、常用目录和 Tab 补全支持盘符绝对路径与 UNC 共享路径。
候选匹配和去重忽略大小写及正反斜杠差异，保留输入的路径写法。打开对话框或切换机器时，
按原路径向目标节点请求 `api/term/check-dirs`，盘符根目录和共享目录无需列举父目录。
补全接受 `~\` 和 `~/`，详见[工作目录](lifecycle-launcher.md#working-directories)。

### 迁移会话树

`cloneSessionGroup` 创建“迁移会话树”对话框。源机器只读，目标选择另一台在线机器。
DELTA（节点能力）Hub 在全局开关之外检查源端和目标端各自的 `session_transfer`。
明确为 `false` 时禁用对应入口或目标选项并显示原因。节点的 `session_clone_local_codex` 只描述本地克隆，
跨机迁移能力缺省时沿用原有开关和后端预检。
树按已有父子关系缩进，每行有复选框、来源和可迁移状态；支持且停止的源端成员默认全选，
不支持来源、运行中和其他机器成员置灰并显示原因。全选框显示半选状态；父子可独立勾选，
真正的原生历史依赖联动选择。选框和目标变化后重新预检，失败或尚未完成时不可确认。
切换目标时通过 `POST api/term/check-dirs` 批量读取工作目录是否存在。缺目录的会话及其原生依赖
置灰并从本次选择移除，切换到目录可用的目标时重新应用原有勾选。迟到的响应只适用于原目标。
没有复制模式或新 ID 开关；按钮为“迁移所选会话”。

读取树 `POST api/session/transfer/tree` 不创建事务；选择预检 `api/session/clone/plan`
只接受移动及保留 ID。执行、取消、进度和重启恢复沿用[迁移协议](session-move.md#当前接口)。
计划只检查实际选择，灰色来源不阻止其他独立成员迁移。

部分迁移后保留跨机 `nest_parent`：父子一起迁移仍同机，留下的一端指向另一端的新位置。
第三节点的父引用按持久迁移记录解析，详情、列表、搜索及实时元数据一致。
“迁移任务”按最近一次执行活动计算一小时的展示窗口，到期自动收回当前栏的 ⋯ 菜单。
关闭迁移窗口后仍可查找任务。未完成任务恢复同一事务；执行结果不确定时不能改选择或另发新操作。
已结束任务显示结果和失败原因，并提供打开对应会话的入口。

[`tests/session_selected_move_browser.py`](../tests/session_selected_move_browser.py)、
[`tests/session_transfer_sources_browser.py`](../tests/session_transfer_sources_browser.py)、
[`tests/agy_history_browser.py`](../tests/agy_history_browser.py)。

### 回收站与删除

DELTA（删除会话树）Hub 同时检查全局开关和当前节点的 `session_delete_tree`、`session_delete_tree_sources`。
节点明确关闭，或其支持列表未包含当前来源时，入口置灰并说明原因。旧节点未上报这些字段时沿用原有判断。
单条删除和多选删除独立处理。

删除确认（`del` / `deleteSessions`）说明：

- 一般会话：「文件会移入服务端回收站，不会永久删除。」
- OpenCode：「会从 OpenCode 直接删除（连同子会话），不进回收站，无法恢复。」删除后空状态是「会话已从 OpenCode 删除」。
- 未落盘的新建：停止并丢弃，未发送草稿清除；若已经生成记录，记录保留。未落盘项可以不经确认直接丢弃；只要选择里有已记录会话，仍弹确认。
- 运行中的已记录会话会被跳过，需要先停止。
- 外部状态未知时，请先在原窗口确认对应 CLI 已退出。移入回收站的记录保留删除时的运行状态。

成功后详情显示回收站路径和「打开回收站」。`DELETE api/session/{uid}`，批量 `POST api/sessions/delete`。

回收站对话框：列表、恢复、彻底删除、刷新、清空、完成。副标题含数量、大小、目录；有 `next_cursor` 时说明只显示最近若干条。不能恢复的行显示原因并禁用恢复。彻底删除和清空都要再确认，文案写明不可恢复。`GET api/trash`，`POST api/trash/restore`，`POST api/trash/purge`。Hub 列表和清空带当前选中的 `nodes`。恢复后退出搜索并刷新左栏。

[`docs/trash.md`](trash.md)。审阅到的 `*browser.py` 头没有名为回收站的套件。恢复、清空等点击路径的覆盖尚需逐项核对。批量删除的一部分在 [`tests/hub_bulk_browser.py`](../tests/hub_bulk_browser.py)。

### 报告问题

`#bug-report-dialog`（`openBugReportDialog`）。每次打开均选中「缺陷报告」，类型按「缺陷报告、功能需求」排列；重开保留描述与附件草稿。来源默认 Codex（`bugReportSource`），可选 Codex/Kiro/Agy/Grok/Claude/OpenCode，无 SSH。Hub 上选处理节点。模型与推理强度用同一套选择器。描述最多 50000 字。附件：图片、视频、音频、文件，无「引用文字」。草稿用临时身份 `BUG_REPORT_DRAFT_UID`，提交后绑到处理会话。可附带当前会话和终端上下文（`captureBugReportContext`）。发送按钮「提交并启动处理会话」。失败保留草稿。已退出且未绑定的处理会话可以重新启动。提交后浮动条指向该会话（`showBugReportToast`）。

节点记忆：`bugReportNode`、`bugReportDraftNode`、`reportDraftId.<node>`。

报告窗口使用半透明遮罩，避免在长会话上键入时反复合成全屏模糊背景。[`tests/message_input_performance_browser.py`](../tests/message_input_performance_browser.py) 覆盖长 Agy 历史上的报告输入和草稿保存。[`tests/bug_report_upload_browser.py`](../tests/bug_report_upload_browser.py) 覆盖丢失回复后的补传，不重复上传或启动。合同 [`docs/bug-report.md`](bug-report.md)。

---

## 6. 终端：归属、网格、键盘、触摸、剪贴板、录制

实现在 [`web/term.js`](../web/term.js)，菜单在 [`web/term-menu.js`](../web/term-menu.js)。网格外观层 [`web/grid/facade.js`](../web/grid/facade.js) 导出 `GridTerm`，由 `index.html` 在 `term.js` 之前挂到 `globalThis.GridTerm`。

### 打开方式与布局

会话跑在 tmux 里，关页面或重启服务不打断它。`T.mode`：`full` 纯终端（默认）、`collapsed` 对话加输入、`normal` 手动分屏。旧存储若把 `normal` 当默认，只迁移一次到 `full`（`termLayoutPolicyVersion` 2）。此后 `normal` 只由拖 `#tgrip` 产生，并按 tmux 名记在 `termviews`（含高度 `termh`，默认 320）。顶栏控制台按钮只在纯对话和纯终端之间切（`toggleTermPane`）。桌面新打开且没有保存过布局时用 `full`。SSH 的 PTY 在输入框上方（`sessionTerminalFirst`）。

吸附高度为 0 时保留对象和连接，但不 fit、不新连，避免把 tmux 压成很小。字体就绪后再 fit，连接前先定尺寸。

浅色主题由网格渲染器按主题配色绘制。[`tests/terminal_grid_theme_browser.py`](../tests/terminal_grid_theme_browser.py)。

### 渲染器

控制台只用服务端网格，页面不带 xterm.js。`ensureTerm` 创建 `GridTerm` 并在连接里加 `mode=grid`。运行中的旧宿主报 `grid:false` 时不打开控制台，说明「此会话的终端宿主不支持网格显示，重新启动会话后即可打开控制台。」；已结束的行照常回放录制或给出说明。

网格在主控制台右侧留 12px 滚动条。拖动或点击轨道只改本地视口，不把滚轮发给 PTY。焦点在滚动条上时可用方向键、PgUp/PgDn、Home/End。新输出不抢走已上翻的位置；回到底部再跟随。备用屏幕上滚动条隐藏。[`tests/terminal_scrollback_browser.py`](../tests/terminal_scrollback_browser.py)。

连接时的快照只带最近 2000 行历史，宿主最多留 10_000 行。滚轮、拖动滚动条或滚动条按键把视口滚到离本地最旧一行 40 行以内时，`loadOlderTermHistory` 用本页租约 `GET api/term/grid/history` 往前取 500 行，插到最前面，画面不跳；接缝按重叠行比对，对不上就停止分页而不插错行。浏览器回滚上限 100_000 行。只在活的连接上取：录制回放、已结束、被接管时不发请求；令牌过期（409）或其它失败时本次连接安静地停止分页，重连后重新开始。空闲时不发请求。[`tests/terminal_history_paging_browser.py`](../tests/terminal_history_paging_browser.py)。

网格只在主控制台里使用。[`tests/terminal_grid_browser.py`](../tests/terminal_grid_browser.py) 在主控制台里点控制台按钮连接网格，覆盖输入、PTY 尺寸与视口缩放跟随、剪贴板粘贴和第二个页面确认后接管。

### 归属与连接

`POST api/term/claim`，然后 WebSocket `api/term/attach`。页面级 `TERM_PAGE_ID` 不进存储，复制标签页不复制归属。连接超时约 15 秒，心跳 3 秒，10 秒无心跳则恢复，且不重放含义不明的输入。[`tests/terminal_heartbeat_browser.py`](../tests/terminal_heartbeat_browser.py)。Claim 超时约 20 秒。

别人拿着终端时，按钮是接管（`takeover` / `renderTakeoverBtn`）。被收回时说明是谁、从哪（`handleTermRevoked` / `describeTermTaker`），并给输出通知（`renderTermOutputNotice`）。只有用户主动进入 PTY 且终端在别的页面手上，才问是否接管。对话页的 CHECK、SEND 和答题不抢已打开的终端。

同一会话可有关联终端（`linkedTermSession` / `toggleLinkedTermSession`）。列表不确定时合并上次行，不把整表清空（`mergeUnavailableTermRows`）。宿主退出记在 `recordHostExit`，结束后可进录制回放。

[`tests/managed_terminal_browser.py`](../tests/managed_terminal_browser.py)、[`tests/terminal_diagnostics_browser.py`](../tests/terminal_diagnostics_browser.py)、[`tests/terminal_exit_browser.py`](../tests/terminal_exit_browser.py)、[`tests/terminal_input_browser.py`](../tests/terminal_input_browser.py)。

原始输入也可以走 `POST api/term/send`，滚动 `POST api/term/scroll`。合同 [`docs/terminal-input.md`](terminal-input.md)、[`docs/terminal-ownership.md`](terminal-ownership.md)。

### 键盘、触摸、剪贴板

桌面：键落到当前终端。Ctrl+V / ⌘V 在允许时把选区贴回 PTY。右 Ctrl 只修饰下一次输入（`setTermCtrl`）。

窄屏底栏：Ctrl、Alt、Shift、Esc、Tab、方向键、PgUp、PgDn。Ctrl/Alt 是「下一键」，Shift 锁住本地选字、绕过 CLI 鼠标捕获，再点关闭。状态 `#term-ctrl-lock` 显示「Ctrl（下一键）」。Alt 的物理键字节在两种渲染器里都进 PTY。[`tests/terminal_alt_browser.py`](../tests/terminal_alt_browser.py)。

软键盘只压缩页面可视高度，不向 PTY 发 SIGWINCH。行列按键盘收起时的布局量；键盘开着时改界面缩放，行列仍会跟着变。[`tests/terminal_keyboard_browser.py`](../tests/terminal_keyboard_browser.py)。

选字与复制：鼠标拖选、双击单词。CLI 开了鼠标捕获时，Shift 拖选走本地。OSC 52 写入剪贴板（`handleOsc52Clipboard`）。复制失败时菜单提示聚焦后 Ctrl+V（macOS ⌘V）。触摸选区：`installTermTouchSelection`。两种渲染器：[`tests/terminal_selection_browser.py`](../tests/terminal_selection_browser.py)。

上下文菜单和「⋯」：复制、粘贴、全选、查找已加载输出（上一个/下一个/关闭）。输出在查找过程中变了，状态是「输出已变化，请重试查找」，不无限重开。Ctrl/⌘+点击网格上的 OSC 8 链接，新标签打开。

控制台粘贴文件默认关。打开后，粘贴的图片或文件存进会话目录 `sessiondock_attachments`，路径写入终端（`consolePasteFiles` / `publishConsolePaste`）。大批粘贴先确认。审阅到的脚本头没有单独覆盖这个开关打开后的粘贴，标为缺口。

Codex 侧线程：终端视口里出现 side thread 时记下状态（`setCodexSideThreadState`）。用户用 Ctrl+/ 在 CLI 里切回 main。页面不替用户发送这个切换。

### 最终画面

SSH 会话结束后，主控制台原地只读显示宿主退出时留下的最终画面（`startShellFinalScreen` / `showFinalScreen`，`GET api/term/final`），含回滚历史；终端下方一行状态写明退出码。不 claim、不发输入、不建 WebSocket。刷新或从别处打开已结束的行也显示它，直到删除。具体合同见 [terminal-final-screen.md](terminal-final-screen.md)。

[`tests/terminal_final_screen_browser.py`](../tests/terminal_final_screen_browser.py) 覆盖：退出后原地切换、新页面经节点和 Hub 打开、只读、窄窗口适配。

---

## 7. 辅助页：文件

文件入口和主站共用主题前缀与字体，采用独立 HTML。终端网格与只读最终画面位于主控制台（第 6 节）。

### 文件入口 `file.html` 与 `files.html`

两页标记相同，都加载 [`web/file.js`](../web/file.js)。配置 `SESSIONDOCK_FILEDOCK_URL` 时解析后跳到 FileDock；默认使用会话文件 API 预览单文件、下载或复制路径，目录显示未配置提示。

- 有 `node` 和绝对 `path`：已配置时 `location.replace` 到 `SESSIONDOCK_FILEDOCK_URL` 加 `?node&path`，并带上原来的 hash。
- 只有会话 `uid` 和 `ref`：先 `POST api/session/resolve-files`。相对名先对当前 cwd，不行再看记录里的路径和这些目录的直接子项。多个不同目标保持不确定。
- 失败停在本页：标题「无法打开文件」，正文是实际错误，按钮「刷新」。未登录时：「请登录后刷新页面」。

目录浏览与文件管理属于可选 FileDock；单文件预览、下载仍在本仓库。对话侧仍负责识别引用、行内媒体、附件上传和控制台粘贴。

[`tests/files_browser.py`](../tests/files_browser.py) 覆盖对话链接、node/path、解析失败和直接目录入口，含桌面和手机。FileDock 自己的套件不在本文范围。

---

## 8. PWA、更新、休眠、审计

### 安装与更新

[`web/manifest.webmanifest`](../web/manifest.webmanifest)：名称 SessionDock，`display: standalone`，`start_url`/`scope` 为 `./`，图标 192 与 512。`theme-color` `#245de8`。

[`web/pwa-install.js`](../web/pwa-install.js) 接 `beforeinstallprompt`。按钮文案：「安装到桌面」；已是独立窗口或已安装时「已安装」并禁用；浏览器还没给安装事件时禁用，标题「浏览器尚未提供安装能力」。脚本标签上有 `data-storage-key="sessiondock.pwa-install-dismissed"`，当前这个脚本不读、不写该键。没有单独的「以后再说」存储。

页面不注册 Service Worker。`index.html` 末尾会注销已有 registration，并删掉名前缀 `sessiondock-shell-` 的 Cache Storage。页面不提供离线壳。

版本：每 30 秒 `GET api/meta`。`build` 与页面 `sessiondock-build` 不一致时 `markStaleBuild`：暂停自动同步，浮动卡「SessionDock 已更新」，「仍可编辑并自动保存草稿；发送前请重新加载。」「重新加载」直接 `location.reload()`；未保存输入或未上传 File 由浏览器离页确认提供留下/继续选择，不再由页面取消刷新，见[版本刷新 DELTA](conversation.md)。「稍后」只藏起卡片，发送和添加附件保持禁用，回到前台再显示。

[`tests/popup_browser.py`](../tests/popup_browser.py) 覆盖版本卡片、「稍后」与实际重新加载，[`tests/draft_sync_browser.py`](../tests/draft_sync_browser.py) 覆盖读取失败不拦刷新、未保存输入/附件的离页选择和已保存草稿恢复。PWA 安装流程覆盖待核对。设置页按钮的禁用态随 `frontend_framework_browser` 的外观页一起存在，但那不是安装流程。

### 休眠

[`web/page-sleep.js`](../web/page-sleep.js)。无可信操作达到 `sleepMinutes`（默认 60，0 为不休眠）后，全屏对话框「页面已休眠」，只有 Resume。`SessionDockNetwork.pause('idle')`。回到标签、焦点、`pageshow` 只重新检查时间，不关掉对话框。休眠期间点对话框以外的地方会被吞掉，避免点到旧按钮。鼠标移动、按键、滚轮、触摸、输入都算活动，且必须是 `isTrusted`。其它标签改了 `sleepMinutes` 时，本页 `storage` 事件跟着变。休眠不停止后端 CLI。

[`tests/page_sleep_browser.py`](../tests/page_sleep_browser.py)。

### 审计

`audit` 能力开时，页面把 UI 事件排队，`POST api/audit/browser`，离开时 `sendBeacon`。约 5 秒或满批（约 48KB / 100 条）再发。单条内容有上限。失败会退避，不阻断操作。事件包括长帧、控制台按钮状态、详情渲染、终端面板开关、头部布局、冻结、构建过期、HTTP 开始等（`browserAuditEvent`）。页面 ID 与终端页 ID 相同，不持久。

[`tests/audit_browser.py`](../tests/audit_browser.py)、[`tests/renderer_fd_browser.py`](../tests/renderer_fd_browser.py)。审计是现有诊断，不是迁移要新加的检查。

### 其它现有浏览器锚点

其他共用脚本：

- [`tests/legacy_browser.py`](../tests/legacy_browser.py)：现有页面垂直切片。
- [`tests/hub_browser.py`](../tests/hub_browser.py)：Hub 与多节点。
- [`tests/sessions_visibility_browser.py`](../tests/sessions_visibility_browser.py)：过时的测试注册表/URL 不藏起普通会话。
- [`tests/opencode_mirror_browser.py`](../tests/opencode_mirror_browser.py)：OpenCode 镜像在真实页面上的交互。

---

## 存储键与默认值

前缀见文首。值经 `store.set` 的是 JSON。下表是页面会读的键，不是建议新键。

| 键 | 默认 | 谁写 |
| --- | --- | --- |
| `theme` | `system` | 外观 |
| `font` | `ubuntu` | 外观 |
| `interfaceScale` | `100`（读到 30–49 时按 50） | 滑块、捏合 |
| `settingsTab` | `appearance` | 设置标签 |
| `sleepMinutes` | `60` | 功能；合法值 0/5/15/30/60/120/240 |
| `cacheMb` | `256`；`0` 不限制 | 功能 |
| `stopConcurrency` | `6` | 功能 |
| `cleanupDays` | `2` | 功能；正整数天数 |
| `consolePasteFiles` | `false` | 功能 |
| `view` | `tree` | 顶栏 |
| `toolbarPins.view` | `[directory, date]` | 常驻列表视图 |
| `toolbarPins.sources` | `[codex, claude, grok]` | 常驻 Agent 类型 |
| `toolbarPins.nest` | `[hidden, nested, flat]` | 常驻折叠方式 |
| `nest` | `false` | 顶栏 |
| `childMode` | 未设置 | 子会话显示方式；旧偏好回退到 `nest` |
| `nestClosed` | `[]` | 分层折叠；搜索态不写 |
| `closed` | `[]` | 分组折叠；搜索态不写 |
| `off` | `[]` | 来源筛选 |
| `off.lastMultiple` | 未设置 | 最近一次多选的来源排除项 |
| `visibleDirectories` | `null`（所有目录） | 文件夹筛选，数组保存已勾选的完整路径 |
| `visibleDirectories.lastMultiple` | 未设置 | 最近一次文件夹多选，`null` 表示全选 |
| `nodesOff` | `[]` | Hub 机器筛选 |
| `nodesOff.lastMultiple` | 未设置 | 最近一次多选的机器排除项 |
| `activeOnly` | `false` | 活跃/全部 |
| `compactTurns` | `true` | 会话头 |
| `unread` | `[]` | 未读；0 不保留 |
| `width` | `340` | 左栏宽度 |
| `sideCollapsed` | `false` | 左栏 |
| `mobilePage` | `list` | 窄屏列表/详情 |
| `sel` / `agent` | 无 | 上次会话 |
| `opts` | case/word/regex 关，`mode: all` | 搜索 |
| `termh` | `320` | 分屏高度 |
| `termmode` | `full` | 终端布局 |
| `termviews` | `[]` | 按 tmux 名记 mode/height |
| `termLayoutPolicyVersion` | 迁到 `2` | 一次性 |
| `timelineDirectoryColors` | `[]` | 目录首选颜色 `[path, color]`，最多 256 条 |
| `timelineDirectoryTintOnly` | `false` | 目录只显示上色部分（单击目录位置切换） |
| `newDirs` 或 `newDirs.<node>` | `[]` | 最近工作目录，最多 8 |
| `newNode` | `''` | Hub 新建默认机器 |
| `bugReportSource` | `codex` | 报告 |
| `bugReportNode` / `bugReportDraftNode` | `''` | 报告节点 |
| `reportDraftId.<node>` | 新 UUID | 报告提交身份 |
| 模型与 effort | 按 CLI 键 | 新建和报告的选择器 |

一次性导入后删除：`queuedMessages`、`composerDraft.<uid>`、`composerDraftUids`，以及 IndexedDB `<prefix>composer-drafts`。当前草稿在服务端。

`sessiondock.pwa-install-dismissed` 出现在安装脚本的属性上，当前 `pwa-install.js` 不使用它。

终端归属、审计页面 ID 不进 localStorage / sessionStorage。

## 页面会调用的路径

只列现有前端实际请求的路径。Hub 对节点的转发是 `api/nodes/{id}/api/...`。搜索和回收站在 Hub 上附加当前选中的 `nodes`。

会话与列表：`api/meta`、`api/sessions`、`api/sessions?sig=`、`api/sessions/unread`、`api/sessions/delete`、`api/sessions/fork-visibility`、`api/events`、`api/live`、`api/watch`、`api/messages/{uid}`、`api/messages/{uid}/page`、`api/messages/{uid}/media-page`、`api/search`、`api/session/star`、`api/session/nest`、`api/session/stop`、`api/session/freeze`、`api/session/{uid}` DELETE、`api/session/file`、`api/session/resolve-files`、`api/groups`、`api/session/group`。

对话：`api/session/conversation`、`.../attachment`、`.../attachment/discard`、`.../check`、`.../send`、`.../queued/dismiss`、`.../restart`、`api/session/input-history`、`api/session/conversation/drafts`。

终端：`api/term/list`、`api/term/claim`、`api/term/attach`、`api/term/send`、`api/term/scroll`、`api/term/models`、`api/term/complete-dir`、`api/term/grid/history`、`api/term/final`。

转移与回收站：`api/session/clone/plan`、`api/session/clone`、`api/session/clone/progress`、`api/session/clone/cancel`、`api/session/transfer/clone`、`api/session/transfer/progress`、`api/session/transfer/cancel`、`api/session/transfers`、`api/trash`、`api/trash/restore`、`api/trash/purge`。

机器与其它：`api/nodes`、`api/nodes/order`、`api/clients`、`api/clients/update`、`api/shell-env`、`api/shell-env/restart`、`api/session/resources`、`api/session/resources/probe`、`api/audit/browser`、`api/bug-report`。

文件跳转目标来自 `SESSIONDOCK_FILEDOCK_URL`，未配置时使用单文件预览或目录未配置提示，见[文件合同](files.md)。

## 入口与验收边界

前端只有 `web/`，按提交原样发布。

视觉复用现有 `style.css`、`typography.css`、
`session-resources.css`；不引入像素补偿。验收锚点为本文中的浏览器操作与临时 loopback，
不增加单元测试或产品检查。FileDock、ptyhost 线协议及迁移时的原生身份和字节保留
继续按各自合同执行。

### DELTA：纯文字反馈呈现

按用户要求，正常 CLI 退出（含 Ctrl+D）、停止成功、此前已退出、迁移完成只更新原界面。停止／冻结／恢复／启动失败、单次停止结果不确定、主动打开／接管终端失败用现有 `appAlert` 确认框；后台自动重连不弹框。批量停止继续用按钮旁的进度和展开错误详情。

控制台结构性不可用和筛选不可用复用原生 tooltip。终端连接状态、输出错误、文件粘贴进度放在终端内 `#term-output-notice`，按终端视图隔离；禁用文件粘贴和剪贴板读取失败显示四秒，上传完成或连接恢复后清除相应状态。输入就绪说明按[输入提示条件](composer-input.md#delta输入状态提示)显示，不盖正文、终端和发送按钮。普通会话未运行或已结束时保留 composer，说明阻塞发送的原因并禁用发送；点击输入框沿用现有启动条件开启 CLI，保留对话视图和草稿，不自动发送。

无按钮的链接异常／移动／副本说明在详情标题下显示，切换会话清除；有候选按钮时保留全局浮层。版本更新、登录环境变化、登录失效、缺陷报告回执、冻结／休眠的恢复交互保持原样。

DELTA（BUG-20261019-065056-5a1004）：SDK 与普通对话底栏始终单行，状态摘要最多 6 字，仅有额外信息或截断时开放详情；条件见[共用状态栏](sdk-ui.md)。状态优先，其次用量，其余控件空间不足时收进 ⋯；超宽用量只在自身区域横向滚动。浏览器覆盖见 [`tests/codex_sdk_layout_browser.py`](../tests/codex_sdk_layout_browser.py)、[`tests/native_sdk_footer_browser.py`](../tests/native_sdk_footer_browser.py) 和 [`tests/conversation_status_browser.py`](../tests/conversation_status_browser.py)。
