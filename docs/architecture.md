# 架构边界

## 当前可运行链路

| 从哪里开始 | 请求经过什么 | 详细合同 |
| --- | --- | --- |
| [浏览器](../web/) | 原生 JS 无构建步骤。服务启动时加载静态资源快照，向 HTML 注入模式、版本和能力。 | [能力](capabilities.md) · [前端入口](frontend-migration-surfaces.md) |
| [Axum API](../crates/sessiondock/src/api/) | 会话列表读取索引，打开详情才解析记录，增量经 SSE 返回。 | [路由](route-ledger.md) · [读模型](read-model.md) |
| [搜索](../web/search-controller.js) | 控制器管理输入防抖、请求代际和取消，按 NDJSON 展示进度与命中。 | [搜索语义](read-model.md#搜索) |
| [SDK](native-sdk.md) | Codex 使用 app-server，其他来源按适配器连接各自的原生协议。 | [来源差异](sdk-feature-audit.md) · [SDK 视图](sdk-ui.md) |
| [终端](terminal-ownership.md) | 配置私有宿主目录后，认领和 WebSocket 通过 `ptyhost-client` 访问独立的 `ptyhost`。 | [启动](lifecycle-http.md) · [发送](conversation.md) |

## 后端与宿主

- **启动**　[生命周期服务](lifecycle-integration.md) 持久化 Prepared 和 Starting，
  各阶段只发一次授权。中途崩溃后 Starting 恢复为 Uncertain。Web 退出不杀宿主。
  宿主为每个客户端单独排队，慢读者互不阻塞。
- **绑定**　无原生身份时用 `LaunchTarget` 验证启动实例。宿主只允许绑定一次，
  保留原始元数据。原生目录能证明记录身份，进程归属还需独立证据。认领时重新检查
  唯一关联，固定实例后使用 guarded attach。证据缺失或冲突时保留 unknown。
  详见[绑定意图与恢复](lifecycle-binding.md)。
- **取消**　先保存意图、撤销输入租约，再对核实的实例执行一次 guarded kill。
  待绑定租约不会自动升级，后续原生租约仍受持久取消约束。4002 只表示租约终止，
  未确认进程退出时仍为 Uncertain。

异步请求由 `SESSIONDOCK_ASYNC_WORKERS` 控制的 Tokio 线程处理。
读工作池 `SESSIONDOCK_READ_WORKERS`（默认 `clamp(核数/2, 8, 32)`）个 blocking
worker；请求排队直到取得许可或自身取消。探测、
历史页/媒体/文件写/生命周期响应池按比例派生（表见
[environment.md](environment.md)）；搜索不占读池。
同一文件版本复用解析结果。`/api/meta` 声明 `stage:"replacement"`、
`read_only:false`；前端不显示常驻只读横幅。
`observe::WatchHub` 为每个 `(uid,agent)` 共享一次500ms版本读取，最多2个后台
工作准入；Tokio watch只保留最新不可变快照，每个浏览器按自己的checkpoint
生成增量，慢读者不堆积旧版本。首次并发订阅合并、最后订阅回收、错误重试
使用代际标识防止旧任务清理新任务。共享槽的语义见
[Tokio watch](https://docs.rs/tokio/latest/tokio/sync/watch/index.html)。
完整checkpoint与原始前缀digest按视图缓存；追加从上次已提交偏移续读，较早
checkpoint仍核对投影。

## 历史读模型

设计以 [read-model.md](read-model.md) 为准（惰性索引 + 按需视图）：

- `sessions/index`：目录遍历、`stat` 与每文件摘要按 stamp 缓存并行读取。头窗口
  96 KiB（Claude ≤ 40 条、Codex ≤ 120 条），尾窗口 512 KiB；Codex 模型、轮次和
  用户活动时间按独立标量扫描补全，不受头尾窗口限制，也不构造消息视图。
  没有启动时的完整历史投影，没有会话数/总字节上限，单个文件变化只影响自身。
- `sessions/views`：只在打开会话时经 `records`/`native_input`/`providers` 流式
  解析这一个文件，增量续读，进有界 LRU；游标、锚点、pin、原生输入证据等每视图
  契约不变（[history-pages.md](history-pages.md)、[native-input.md](native-input.md)）。
- `providers/` 只投影传入的原生记录，不打开文件；`index/graph.rs` 的归属图从
  摘要推导父/子关系，请求的 `agent` 和记录中的父 ID 从不拼接成任意磁盘路径。
- `sessions/mod.rs` 的 `SessionStore` 只是门面：列表 = 索引行 + 元数据装饰 +
  重签名（打开会话不改变 `sig`）；打开 = 从索引取候选文件，经 `views` 打开；
  运行时目录、回收站文件集、续接身份都取自索引，不解析文件。
- 普通读取不改原生数据。跨机移动保留原生 ID，显示的关系树和实际迁移集合可以不同。
  文件操作见[选择会话](session-move.md)、[事务恢复](session-clone.md)及[回收站](trash.md)。

## 搜索与工具展示

- 搜索对完整语义正文匹配（按 `updated` 倒序），不对原始 JSONL 匹配；正文来自
  按文件版本持久化的搜索文本缓存（[read-model.md](read-model.md#搜索)：
  显式 `SESSIONDOCK_SEARCH_CACHE_DIR`，LRU 上限），只有版本变了的会话才重新投影，
  投影不留驻；不可读视图产生显式部分失败（并按版本缓存），不能把跳过的会话算作
  完整搜索成功。
- 搜索请求等待自己的准入许可和解析 worker
  （`SESSIONDOCK_SEARCH_WORKERS`，不占普通读池）；
  取消响应会取消工作并释放阻塞发送，blocking permit保持到实际工作结束。JSON大对象
  序列化也在worker。
- 字面搜索按空白拆词、双引号保留短语，默认 AND（整个会话内全部词出现），
  `mode=any` 选择 OR。每个词用字面匹配器和 Unicode 全词边界（汉字、假名、谚文与其它字母之间断开），复用缓存预筛，
  不合成为回溯正则；前端搜索框内的 AND / OR 按钮切换“全部词 / 任一词”，
  与大小写、全词、正则按钮保持单排布局。
  `regex=1` 不拆词、忽略 `mode`，由 `fancy-regex` 支持 lookaround/backreference。
  详见 [read-model.md](read-model.md#搜索)。
- 工具changes是原生参数的纯投影，不读取被编辑文件。完整Write/片段Edit和
  patch保持原有before/after可信程度；生成差异超预算时保留原始参数并解释原因。

## 文件与元数据

文件读取由当前会话引用或已签发路径引用确定目标；兼容配置中的 file roots
不充当授权边界。路径解析保留目录能力句柄，读响应保留已检查文件；按 HTTP 消费者
需求每次只在blocking任务读取64KiB。未轮询Body不开始读，取消后尚未结束的
读取继续持有permit，避免慢下载挤占普通历史worker。目录浏览、文件管理及独立预览由
[FileDock](files.md) 提供；SessionDock 只保留会话引用文件的读取和附件写入。

可选的 `MetadataStore`：每次操作重读当前文件，并以原子替换持久化。
列表、详情、搜索和 SSE 从同一元数据版本装饰读模型；偏好变化不修改消息 anchor。
legacy 增量中的元数据变化只更新缓存和标题栏，不重绘已有消息正文。
子代理名称通过 SSE 更新，无需刷新列表或重新加载页面。

1. HTTP / SSE / WebSocket 是传输层，不承担 CLI 历史解释或发送确认逻辑。
2. 接口 DTO 和业务状态分开；缺失字段与显式 null 必须有明确含义。
3. 消息同步、队列确认、重复/乱序处理由独立服务管理，以实际浏览器事件路径验证。
4. 前端视图与同步、缓存和终端协议分开管理；发送确认与同步不放在视图回调里。
5. 终端渲染器和 WebSocket 的生命周期由终端管理模块负责。终端字节不经过
   全局深层响应式状态；切换视图不等于销毁连接。
6. ptyhost 继续每会话一个独立进程。Web 服务重启不得终止 CLI 会话。
7. Rust 浏览器接口可与前端一起演化；旧 Hub 兼容性需要单独的
   适配层和契约测试，当前健康检查的版本字段不代表旧节点协议兼容。

当前实现合同以本文件及相应模块文档为准；未完成工作只记录在根目录
[TODO.md](../TODO.md)，路由清单见 [route-ledger.md](route-ledger.md)。
