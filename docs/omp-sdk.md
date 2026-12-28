# Oh My Pi（OMP）原生 SDK 模式

`omp_sdk::Bridge` 使用 OMP 原生持久化 RPC 协议（`omp --mode rpc`，行分隔 NDJSON stdio），
统一由 `sdkhost` 独立宿主持有子进程与标准流，节点重启后复接原进程（同 PID/SID），
不通过 PTY 模拟输入，不直接写入原生 JSONL 会话文件。

核对版本：`omp/19.4.11`。

## 启动与会话身份

- 新建：通过 `sdkhost` 启动 `omp --mode rpc --session-id <uuid>`（携带显式 `--model` 与 `--thinking`），
  等待 `ready` 事件后调用 `get_state` 读取 OMP 实际计算的 `sessionFile`（包含时间戳前缀），
  以此路径计算与读模型一致的 `uid`，确保首条消息落盘后与列表行无缝合并。
  OMP 首次落盘时可能记录与启动请求不同的工作目录。已匹配 UID 和 SID 的会话继续
  连接原进程，并采用原生记录的目录作为后续启动参数。
- 打开/恢复：若原生 JSONL 已落盘则启动 `omp --mode rpc --resume <session_path>`，
  否则复用 `--session-id <sid>`；启动前经 Linux `/proc` 检查同一 SID、会话文件或 `.lock.os`
  的外部进程占用（`shared_tui: false`）。
- 若 profile 未显式设置 `PI_CODING_AGENT_DIR` 且 `SESSIONDOCK_OMP_ROOT` 以 `/sessions` 结尾，
  桥接向子进程传入其父目录作为 `PI_CODING_AGENT_DIR`。
- 停止释放 SDK 运行时并保留未落盘的创建回执。丢弃已释放的回执在节点重启后仍可用，
  无需启动 OMP，原生会话文件保持原状。

## 能力与协议映射

| 能力 | 原生 RPC 命令 / 事件 |
| --- | --- |
| 发送（`turn`） | `{"type":"prompt","message":...}`；持久化 FIFO 队列由 `native_sdk_queue` 管理，用户消息回显通过 `message_start`（`role:"user"`）核对 |
| 引导（`steer` / `queue_steer`） | `{"type":"steer","message":...}`；运行中支持 `Ctrl+Enter`、按住 `Ctrl` 点击发送及排队气泡“立即引导” |
| 中断（`interrupt`） | `{"type":"abort"}`；保留当前进程与上下文 |
| 审批与问答（`respond`） | `extension_ui_request`（仅交互方法 `select`/`confirm`/`input`/`editor`）投影为审批/问题卡片，回复 `extension_ui_response`；非交互通知（`setWidget`/`notify` 等）忽略不阻塞 |
| 在线设置（`settings`） | `set_model`（`provider` + `modelId`）、`set_thinking_level`（`level`）、`set_fast_mode`（`enabled`） |
| 模型目录（`models`） | `omp models --json`（因全量模型超过 1 MiB RPC 帧上限，使用 CLI JSON 目录并缓存） |
| 改名（`rename`） | `set_session_name` |
| 压缩（`compact`） | `compact`；监听 `manual_compaction_*` / `auto_compaction_*` 更新状态栏 |
| 分支（`fork`） | `fork` 或 `branch`（带 `entryId`） |
| 用量（`usage`） | `get_session_stats`（累计 token、费用与 `contextUsage`）+ 每轮 `message_end.usage` |
| Shell（`shell`） | `bash`；唯一入口是输入框 `!命令`（`/shell` 等价），结果投影为一行命令/输出工具卡 |
| 流式输出 | `agent_start`/`agent_end`、`turn_start`/`turn_end`、`message_update`（`thinking_*`/`text_*`/`toolcall_*`）、`tool_execution_start`/`update`/`end` |
| 子代理 | `subagents: false`；原生子代理 JSONL 通过读模型只读查看 |
