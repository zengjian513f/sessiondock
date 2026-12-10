# Oh My Pi（OMP）CLI 接入合同

核对版本：`omp/19.4.11`（`/home/zj/.local/bin/omp`）。

## 原生存储与读模型

- 默认根目录：`~/.omp/agent/sessions`（由 `SESSIONDOCK_OMP_ROOT` 配置；设为空值禁用）。
- 目录结构：
  - 主会话：`<root>/<encoded-cwd>/<timestamp>_<uuid>.jsonl`
  - 子代理：`<root>/<encoded-cwd>/<timestamp>_<uuid>/<agent>.jsonl`（隐藏锁文件 `.*.lock.os` 与 `.project-move.lock` 跳过）。
- 读模型为只读增量文件索引（不修改原生文件），支持列表、历史分页、搜索、子代理只读查看与文件回收站删除。

## 原生记录类型与投影清单（omp 19.4.11 实测）

| 记录 `type` / `role` | 投影语义 | 说明 |
| --- | --- | --- |
| `title` / `title_change` | 行标题 | 优先取最新非空 `title_change`，其次 `title`，最后取首条用户消息 |
| `session` | 原生 `sid`、`cwd`、`parentSession` | 声明原生身份与分支/子代理归属 |
| `model_change` / `session_init` | 模型元数据 | 提取最新模型与子代理角色 |
| `thinking_level_change` / `label` / `credential_pin` / `model_usage` / `tts_rule` | 记账跳过 | 不产生气泡、不报未知警告 |
| `custom`（`session_activation`、`date-cwd-reminder`、`system-prompt-digest`、`tool_execution_start`、`tool_execution_end`） | 记账跳过 | 其他带文本的 `custom` 保留为 `system` |
| `compaction` / `compactionSummary` | `event`（`event_kind: compact`） | 保留在普通历史，SDK 视图不重复渲染 |
| `branch_summary` / `custom_message` | `system` | 保留 `native_type` |
| `message` (`user`) | `user` | 开启 `turn_id`；保留 `steering` 标记 |
| `message` (`assistant`) | `thinking` / `assistant` / `tool` | `thinking` 块投影为思考，`text` 按末尾区分 `progress`/`final`，`toolCall` 投影为工具调用；`stopReason=aborted` 标中断，`stopReason=error`/`errorMessage` 投影系统错误 |
| `message` (`toolResult`) | `tool_result` | 按 `toolCallId` 关联调用并保留 `isError` |
| `message` (`bashExecution`) | `tool` + `tool_result` | 还原原生 shell 执行命令与输出 |
| 未知类型 | `system` | 保留原始 JSON 与 `native_type` 并记入跳过提示 |

## 生命周期、模型与 CLI 终端

- 新建启动类型：`new_assigned`（启动前生成小写 UUID v4，传入 `--session-id {session_id}`）。
- 恢复参数：`--resume {sid}`；空 SDK 会话转 CLI 时复用 `--session-id {sid}`。
- 模型与强度参数：`--model <provider/model>`、`--thinking <level>`。
- 模型目录：在 profile 环境中执行 `omp models --json`（后台缓存），默认模型读取 `PI_CODING_AGENT_DIR/config.yml`（或 `~/.omp/agent/config.yml`）的 `modelRoles.default`。
- 客户端版本与更新：`omp --version`（解析 `omp/19.4.11`）、`omp update --check`、`omp update`。
- 终端编辑区识别（`omp 19.4.11` 实测）：识别位于 `π ... ──` 状态栏下方、以 `╰─ `（或 `❯ `/`› `/> `）开头的编辑区，忽略空编辑区右侧的 dim 提示（`⇧⇥ to change thinking effort`）；未识别布局或菜单弹层保持 `unknown`，安全回退到原生 PTY 终端。
- 进程归属：通过 `omp` 命令名、`--session-id`/`--resume` 参数以及打开的 `~/.omp/agent/sessions/` 会话/锁文件识别运行态与冲突。
