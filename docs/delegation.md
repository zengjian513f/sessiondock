# 委派独立文件任务

适用范围见[仓库规则](../AGENTS.md#delegation)。Grok 可起草一个职责明确、能独立验证的脚本、夹具或文档。
发送账本、授权、原生语义、ptyhost 协议和交付由主审负责。任务不得接触生产服务、外部源码、凭据和运行数据。

## 派发

任务书写明唯一可改的文件、输入输出、边界条件和允许执行的验证命令。禁止自行构建、提交、发布或联网。
按共享规则 `references/grok-cli.md`，通过 [SessionDock CLI](session-cli.md#新建及首次派活) 派发，显式指定模型和强度。

```sh
sessiondock --hub "$SESSIONDOCK_URL" --json create sdk --node "$local_node" --source grok --cwd "$PWD" \
  --model grok-4.7 --effort high --request-id "$request_id" --prompt-file task.md
```

`SESSIONDOCK_URL` 指向 Hub，`local_node` 指向本机，`request_id` 标识这次任务。保存回执的 `sid`，用 `history` 或 `status` 跟踪结果。
跨节点父级见[父子关系](session-cli.md#父子关系)。真实 CLI 浏览器测试另按[测试隔离要求](validation.md#prerequisites)使用 low。

## 审阅

1. 用 `git status --short` 核对范围，保留其他会话的改动。
2. 通读交付文件，检查权限、路径、依赖、外部调用和错误处理。
3. 执行约定的验证及[受影响范围的检查](validation.md#when-to-run-which-tier)。
4. 在提交或 PR 说明记录实际模型、运行方式、产出范围、主审修正和验证结果。仓库约定的标记为“grok-4.7 headless 产出，人工审阅”，按实际使用的模型填写。
