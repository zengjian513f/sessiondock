# SDK 能力对照

先查目标节点的 `native_sdks` 和会话返回的 `capabilities`。同一来源的版本、账号、消息身份和运行状态也会影响可用操作。
[协议入口与 HTTP 方法](native-sdk.md) · [界面合同](sdk-ui.md) · [历史版本审计](sdk-feature-history.md)

## 按来源选择操作

| 来源 | 运行中补充输入 | 分支和回退 | 其他差异 |
| --- | --- | --- | --- |
| [Codex](codex-sdk.md) | 直接引导或操作排队消息 | `fork`、`revert`，按原生回合定位 | 走独立的 `/api/codex-sdk/` 路由 |
| [Agy](agy-sdk.md) | 直接引导或将排队消息转为引导，等待原生步骤消费 | 按原生步骤分支或就地回退对话 | 运行实例支持 Connect 压缩，headless 无审批回答接口 |
| [Claude](claude-sdk.md) | 流式输入引导或将排队消息转为引导 | 按 UUID 边界分支，`revert` 保留 SID | 压缩由原生 `/compact` 驱动 |
| [CodeBuddy](codebuddy-sdk.md) | 通过原生 steer 控制引导或将排队消息转为引导 | 原生分支和对话回退取决于检查点 | 桥接未开放改名和压缩 |
| [Droid](droid-sdk.md) | 直接引导或将排队消息转为引导 | `fork` 或 `rewind` 创建会话，留意文件恢复选择 | 压缩也会创建会话 |
| [Grok](grok-sdk.md) | ACP 广告能力时直接引导或将排队消息转为引导 | 原生分支，`rewind_points` 选择仅对话回退点 | 方法可用性以实际协商为准 |
| [Kiro](kiro.md) | [运行中引导](kiro-sdk.md#运行中引导)只支持文字 | 分支保留所选整轮，回退在该条之前新建，打开成功后隐藏原分支 | 按消息操作需要原生 message ID 和对应能力 |
| [OMP](omp-sdk.md) | 直接引导或将排队消息转为引导 | `fork` 或按 `entryId` 分支 | RPC 的交互式扩展请求可回答 |
| [OpenCode](opencode-sdk.md) | 直接引导或修改原生 inbox 的未投递项 | 原生分支，暂存回退后可撤销或提交 | 回退固定 `files:false` |

## 交互与呈现审阅

- [查看与启动](sdk-ui.md#查看启动与停止)分开验证。已存在的 SDK 创建回执只提供身份，运行证据来自当前实例。
- [草稿与附件](conversation.md)由各视图共享。验证普通发送、运行中排队、撤回编辑和拒绝后的草稿，分别记录准入、原生消费和回合结果。
- [消息操作](sdk-ui.md#消息顶部信息与操作)要同时看历史与实时消息。缺少原生边界时保留限制，操作取消后检查历史、草稿及工作区。
- 审批与问答按原生请求键验证，普通终端的[题卡识别](question-card-regression-audit.md)另行覆盖。
- 真实 CLI 与合成 Chromium 结果分开记录。套件选择见[验证手册](validation.md)，待核实能力见 [TODO](../TODO.md)。
