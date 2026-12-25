# 文档索引

| 要做的事 | 从这里开始 | 需要核对时 |
| --- | --- | --- |
| 新建或接续会话 | [CLI 用法](session-cli.md) | [跨节点父子关系](session-cli.md#父子关系) · [HTTP 身份字段](metadata.md#创建时指定父会话) |
| 接入 SDK | [来源与协议](native-sdk.md) | [能力差异](sdk-feature-audit.md) · [公共界面](sdk-ui.md) |
| 查消息、历史或文件 | [读模型](read-model.md) | [分页](history-pages.md) · [附件与路径](files.md) |
| 定位故障 | [缺陷报告](bug-report.md) | [日志](logging.md) · [HTTP 接口](route-ledger.md) |
| 开发与交付 | [仓库规则](../AGENTS.md) · [开发手册](runbook-dev.md) | [选择验证](validation.md) · [部署](deployment.md) |

专题合同记录当前行为，[TODO](../TODO.md) 跟踪未完成工作。历史资料只供追溯。
新增或改名后更新 `tests/docs_index.py` 中的分组，运行 `python3 tests/docs_index.py --write`。

## 入门与开发

- [开发入门](onboarding.md)
- [Local developer runbook](runbook-dev.md)
- [架构边界](architecture.md)
- [Glossary](glossary.md)
- [接入新的 AI CLI](adding-a-cli.md)
- [委派独立文件任务](delegation.md)
- [Choosing and running validation](validation.md)
- [Validation suite directory](validation-suites.md)

## 操作会话与派发任务

- [跨机器操作会话的 SessionDock CLI](session-cli.md)
- [Session metadata and relationships](metadata.md)
- [会话 CLI 状态对象](cli-state.md)
- [会话草稿与 SEND](conversation.md)
- [对话输入就绪](composer-input.md)
- [Trusted native scope selection](delivery-scope.md)

## SDK 接入与交互

- [多来源 SDK 模式](native-sdk.md)
- [SDK 能力对照](sdk-feature-audit.md)
- [SDK 与对话状态栏](sdk-ui.md)
- [独立 SDK 进程宿主](sdkhost.md)
- [Codex 命令与原生回显](codex-commands.md)
- [Agent 用量与额度](quotas.md)

## 各来源的记录与协议

- [Agy（Antigravity CLI）](agy.md)
- [Agy 原生 SDK 模式](agy-sdk.md)
- [Claude 原生 SDK 桥接](claude-sdk.md)
- [CodeBuddy 会话](codebuddy.md)
- [CodeBuddy 原生 SDK 桥接](codebuddy-sdk.md)
- [Codex name metadata](codex-names.md)
- [Codex SDK mode](codex-sdk.md)
- [Droid SDK 与原生会话](droid-sdk.md)
- [Grok native metadata compatibility](grok-metadata.md)
- [Grok 原生 SDK 桥接](grok-sdk.md)
- [Kiro sessions](kiro.md)
- [Kiro 原生 SDK 桥接](kiro-sdk.md)
- [Oh My Pi（OMP）CLI 接入合同](omp.md)
- [Oh My Pi（OMP）原生 SDK 模式](omp-sdk.md)
- [OpenCode sessions](opencode.md)
- [OpenCode 原生 SDK 桥接](opencode-sdk.md)

## 会话树与迁移

- [选择会话并跨机迁移](session-move.md)
- [迁移事务与已有记录恢复](session-clone.md)
- [会话迁移传输层](session-transport.md)
- [会话迁移的离线计划与暂存工具](session-transfer-tool.md)
- [Session recycle bin](trash.md)

## 历史、文件与媒体

- [读模型设计：惰性索引 + 按需视图](read-model.md)
- [Native input and structural scanning](native-input.md)
- [Native history tag envelopes](native-tags.md)
- [Reusing native JSON records on append](append-cache.md)
- [Session list, views and finite history pages](history-pages.md)
- [Native media](media.md)
- [Media continuation and history pagination](media-pagination-design.md)
- [Files and FileDock](files.md)
- [External links](external-links.md)

## 启动与绑定

- [Controlled creation: integration contract](lifecycle-integration.md)
- [Explicit local creation and pending consoles](lifecycle-http.md)
- [Lifecycle launcher](lifecycle-launcher.md)
- [Bounded lifecycle coordinator](lifecycle-service.md)
- [Private lifecycle creation receipts](lifecycle-store.md)
- [Explicit operator native binding](lifecycle-binding.md)
- [Host launch identity envelope](host-launch-identity.md)
- [One-time host native binding](host-native-binding.md)

## 终端与进程

- [ptyhost 开发说明](session-host.md)
- [Instance-bound terminal protocol](terminal-identity.md)
- [Browser terminal ownership](terminal-ownership.md)
- [Raw terminal input over HTTP](terminal-input.md)
- [Host attachment output](host-output.md)
- [Server-side terminal grid](terminal-grid.md)
- [Terminal final screen](terminal-final-screen.md)
- [Login-shell environment](shell-env.md)
- [Controlled process observations](processes.md)
- [External CLI liveness: the `/proc` scan](liveness.md)
- [Shared process attribution and session resource accounting](process-links.md)
- [Optional Linux resource collector](resource-agent.md)

## 服务与排障

- [Hub：注册表、健康监控、节点客户端、命名空间、聚合、代理与 `sessiondock-hub`](hub.md)
- [Capability flags](capabilities.md)
- [SessionDock trust boundaries](security-model.md)
- [Bug reports and their workers](bug-report.md)
- [Browser diagnostics](diagnostics.md)
- [Server log](logging.md)

## 界面验收

- [现有前端用户可见功能清单](frontend-migration-surfaces.md)
- [附属关系核验范围](nesting-regression-audit.md)
- [活动题卡核验范围](question-card-regression-audit.md)

## 构建与部署

- [Release package and CI](release.md)
- [舰队部署工具 `deploy/deploy.py`](deployment.md)
- [运维：节点身份与网络边界](network-topology.md)
- [部署 `sessiondock-hub`（多机 Hub，仅样例）](deploy-hub.md)
- [macOS 节点原生构建与 launchd 部署](deploy-macos.md)
- [Windows 节点原生构建与滚动部署](deploy-windows.md)
- [运行与回退清单](replacement-checklist.md)
- [Public source snapshots](public-release.md)

## 接口与源码速查

- [HTTP route ledger](route-ledger.md)
- [Environment variables](environment.md)
- [HTTP error codes](error-codes.md)
- [Module map](module-map.md)

## 历史资料（按需查阅）

- [历史事故与验收记录](history-incidents.md)
- [历史 SDK 对照与协议证据](sdk-feature-history.md)
- [Performance measurement methodology](perf-methodology.md)
- [历史性能记录：真实读根与合成规模](performance.md)
- [外部程序启动与资源释放审计（2026-10-07）](process-launch-audit.md)
