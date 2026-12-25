# SessionDock

独立演进的 Rust 会话服务，包含本地节点、多机 Hub、受管终端、可靠发送、文件与
媒体能力。前端位于 `web/`（`/sessiondock/`），是按提交原样发布的纯 JS 静态资源。

[操作会话](docs/session-cli.md) · [文档索引](docs/README.md) · [开发入门](docs/onboarding.md) · [待办](TODO.md)

## 目录

```text
crates/
  sessiondock/    Axum / Tokio、配置/API、原生会话读模型、共享SSE和搜索
  process-links/    共享进程归属协议与关联库
  resource-agent/   独立 Linux 资源采集服务
  ptyhost-client/    独立异步 host 客户端，显式开发目录才接入传输
  ptyhost/           独立 Rust PTY host，保留旧协议并增加可选实例校验
  ptyhost-screen/    服务端终端画面模型
  sdkhost/           独立 SDK 宿主
  sdkhost-client/    SDK 宿主的本地通道客户端
web/                 前端（纯 JS 静态资源，无构建步骤）
reference/
  legacy-web/        原前端的冻结快照，仅作迁移参考
tests/               Chromium 浏览器套件、共享夹具与静态检查工具
docs/                当前架构、协议、运维和验证合同
```

## 开发

从仓库根目录用支持 Rust 2024 的工具链构建。以下 POSIX 示例清空继承的配置，只读仓库内的合成记录。

```sh
cargo build --locked -p sessiondock
env -i PATH="$PATH" \
  SESSIONDOCK_CODEX_APP_SERVER=off SESSIONDOCK_NATIVE_SDKS=off \
  SESSIONDOCK_CLAUDE_ROOT=crates/sessiondock/tests/fixtures/claude \
  SESSIONDOCK_CODEX_ROOT=crates/sessiondock/tests/fixtures/codex \
  SESSIONDOCK_GROK_ROOT=crates/sessiondock/tests/fixtures/grok \
  ./target/debug/sessiondock
```

打开 <http://127.0.0.1:8741>。直接启动会继承环境。Kiro、CodeBuddy、Droid 和 OMP
可能按 `HOME` 选择[默认读取目录](docs/read-model.md#读取目录与默认值)。测试写入前先把样例复制到私有临时目录。

普通监听只允许 loopback。对外提供服务时使用已鉴权反代并配置 `SESSIONDOCK_PUBLIC_HOSTS`。
子路径和访问控制见[安全边界](docs/security-model.md)。

服务不自动读取 `.env`。常用配置见下表，其他变量见 [environment.md](docs/environment.md)：

| 变量 | 默认值 | 含义 |
| --- | --- | --- |
| `SESSIONDOCK_BIND` | `127.0.0.1:8741` | 只允许 loopback，不允许公网/局域网绑定 |
| `SESSIONDOCK_WEB_DIR` | `web` | 工作前端目录，相对服务启动目录 |
| `SESSIONDOCK_CLAUDE_ROOT` | 无 | `项目/*.jsonl`，及 `项目/会话/subagents/agent-*.{jsonl,meta.json}` |
| `SESSIONDOCK_CODEX_ROOT` | 无 | 显式的 sessions 形状目录，递归 JSONL |
| `SESSIONDOCK_CODEX_INDEX` | 所配置 Codex 根父目录的 `session_index.jsonl` | 只读名称索引；显式设置可覆盖默认位置 |
| `SESSIONDOCK_GROK_ROOT` | 无 | `项目/会话/{summary.json,chat_history.jsonl}` |
| `SESSIONDOCK_OPENCODE_DB` / `SESSIONDOCK_OPENCODE_ROOT` | 无 | 成对配置原生只读数据库与私有投影目录；见 [OpenCode](docs/opencode.md) |
| `SESSIONDOCK_STATE_DIR` | 无 | 元数据与草稿等私有状态，提供已存在的目录 |
| `SESSIONDOCK_PTYHOST_DIR` | 无 | 已存在的私有 host 目录，启用精确 UID/实例控制台和观察 |
| `SESSIONDOCK_FILE_ROOTS` | 无 | 兼容旧配置的目录列表，不授予或限制文件读取；POSIX 以冒号、Windows 以分号分隔 |

候选发现和符号链接行为见[读模型](docs/read-model.md#列表索引与摘要)。
更新静态资源后重启服务以加载新快照。保存偏好需配置 `SESSIONDOCK_STATE_DIR`，
未配置时元数据写入返回 501。读写与恢复规则见[元数据](docs/metadata.md)。
文件浏览与独立预览由 FileDock 提供；SessionDock 负责解析会话引用和附件等接口。
文件访问遵循 OS 权限，不以旧 file roots 或 cwd 作为授权边界。详见
[文件入口](docs/files.md) 和 [安全边界](docs/security-model.md)。

## 构建与检查

按[开发手册](docs/runbook-dev.md)准备本地环境。用[验证清单](docs/validation.md)选择覆盖改动的 Chromium 套件。

```sh
cargo build --workspace --release --locked
python3 tests/run_validation.py --list
python3 tests/run_validation.py --only history_browser,history_pages_browser --dry-run
```

## 能力边界

- [来源和协议](docs/native-sdk.md)按节点配置，支持的视图、消息操作和运行模式因来源而异。
- [能力声明](docs/capabilities.md)决定页面入口。受管终端、发送、文件、回收站与诊断各有配置条件。
- 普通读取不改原生文件。确认[跨机移动](docs/session-move.md)后仅迁移所选会话及其物理依赖，保留原生 ID。
  [事务恢复](docs/session-clone.md)说明旧记录的处理边界。[回收站](docs/trash.md)另有删除和恢复范围。

服务分层见[架构](docs/architecture.md)。[冻结前端](reference/README.md)与[性能记录](docs/performance.md)保留历史基线。
