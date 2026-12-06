# 跨机器操作会话的 SessionDock CLI

在任一装有 `sessiondock` 的机器上指定可访问的 Hub。先用 `nodes` 找到目标节点，再用该节点的名称或 ID 创建会话。`--source` 指定 agent，创建时也可写 `--agent`，默认是 Codex。`--cwd` 是目标机器上的目录。`--json` 供脚本读取，后续命令可直接使用创建或列表返回的完整 UID，其中包含节点身份。

```sh
export SESSIONDOCK_URL='https://hub.example.invalid/sessiondock'
sessiondock nodes
sessiondock list --node build-node --since 7d
sessiondock --json create --node build-node --source codex --cwd /work/demo \
  --mode sdk --prompt '列出这个仓库的测试入口' --request-id inspect-demo-01
```

节点部署目录中的 `bin/sessiondock` 同时提供 CLI。仅安装了 Hub 的机器可用 `sessiondock-hub operator ...` 执行同一组命令。也可用 `--hub URL` 指定单次调用的入口。使用带认证的代理时，可从环境变量 `SESSIONDOCK_AUTHORIZATION` 或 `SESSIONDOCK_COOKIE` 提供该代理要求的请求头。Hub 到节点的连接沿用现有注册和鉴权配置。[Hub 配置](hub.md)

## 新建及首次派活

新建默认使用 SDK。步骤少、输入和交付物明确，只需要最终结果时，选无痕 `create exec --ephemeral`。例如按给定要求一次改写文档，或并行处理一批互相独立的字段提取任务。预计会追问、分轮审稿、回查操作过程或恢复会话时，选 SDK。批量任务也按每项工作的性质选择模式。各模式的参数可用 `sessiondock create --help` 或 `sessiondock create exec --help` 查看。

| 写法 | 行为 | 返回后可做什么 |
| --- | --- | --- |
| `create --mode sdk` | 创建 SDK 会话。省略模式时默认选 SDK。提供 prompt 时提交首轮 | 用返回的 UID 查看历史、追加任务或处理交互请求 |
| `create --mode cli` | 通过目标节点配置的启动器打开交互式 CLI。可选 prompt 通过 SessionDock 会话输入方式提交 | 查看生命周期回执，原生历史出现后可进入会话或终端 |
| `create --mode exec` | 在目标节点调用 Codex 或 Claude 一次性执行给定 prompt，默认等待结果 | 加 `--detach` 可先取 `job_id`，随后用 `status` 或 `wait` 查询 |
| `create --mode exec --ephemeral` | Codex 使用 `exec --ephemeral`，Claude 使用 `--print --no-session-persistence`。提供方不保存可恢复会话，SessionDock 只在内存中暂存输出 | 完成后可用 `wait` 读取输出，客户端确认读取后释放正文。任务完成后，尚未读取的输出最多保留五分钟 |

`create sdk`、`create cli`、`create exec` 是对应 `--mode` 写法的简写。SDK 和交互式 CLI 均可省略 prompt，只新建会话。需要在目标机新建工作目录时加 `--create-cwd`。exec 需要已有目录及非空 prompt。可用 `--model` 和 `--effort` 指定目标来源支持的模型和推理强度。无痕模式针对会话记录和输出，任务自身写入工作目录的文件仍会保留，终端或调用脚本也可以保存已读取的结果。目标版本不支持无痕参数时会报错。

```sh
sessiondock create --mode cli --node build-node --source claude --cwd /work/demo \
  --prompt-file ./task.txt --request-id review-demo-01
printf '%s' '根据 README 提取构建命令' | sessiondock create --mode exec \
  --source codex --node build-node --cwd /work/demo --ephemeral --prompt-file -
sessiondock create --mode exec --source codex --node build-node --cwd /work/demo \
  --detach -p '给出测试摘要'
sessiondock status --node build-node --job-id "$job_id"
sessiondock wait --node build-node --job-id "$job_id"
```

`--prompt` 可简写为 `-p`。`--prompt-file FILE` 读取**调用端**的 UTF-8 文件，`--prompt-file -` 读取标准输入并保留换行。`send` 也接受单个位置参数作正文。一次调用只用一种输入方式。重试同一项派活时沿用同一节点、`--request-id` 和原参数，以免重复创建或重复投递。任务变化时换一个请求 ID。对 exec，已有 ID 只能用于同一来源及同一种持久化模式。更换来源或切换无痕模式时重用 ID，节点会返回 `409 exec_request_conflict`。

## 父子关系

在已有会话内调用 `create` 新建会话时，SessionDock 默认记录调用会话为父会话，父子可以位于不同节点。自动化脚本可通过 `SESSIONDOCK_SESSION_UID` 传入调用会话的完整 Hub UID。`--parent UID` 显式指定父会话，`--no-parent` 创建独立会话，这两个选项互斥。有原生历史的普通 exec 完成后也可以关联到父会话。无痕 exec 仅在作业信息中记录 `nest_parent`。普通终端没有可识别的上游会话时，可直接创建独立会话。

```sh
sessiondock create sdk --node build-node --source codex --cwd /work/demo -p '整理测试清单'
sessiondock tree "$parent_uid"
sessiondock create cli --node build-node --source claude --cwd /work/demo --no-parent
```

## 已有会话

下表的 `UID` 指对应会话的完整 UID。`resume` 恢复原会话，`continue` 则在指定节点新建后继会话。模型、终端、交互、资源及归档能力取决于所选来源和目标节点。

| 用途 | 命令 |
| --- | --- |
| 查找与查看 | `nodes`、`models --node NODE --source SOURCE`、`list`、`search TEXT`、`resolve UID`、`history UID`、`status UID` |
| 接续会话 | `resume UID`、`continue UID --node NODE` |
| 派活及等待 | `send UID -p TEXT`、`steer UID -p TEXT --turn-id ID`、`watch UID`、`wait UID --request-id ID` |
| 队列与交互请求 | `queue UID`、`queue UID cancel ID`、`queue UID retry ID`、`queue UID steer ID`、`requests UID`、`respond UID KEY --result JSON` |
| 控制运行 | `interrupt UID`、`stop UID`、`stop UID --tree`、`freeze UID`、`thaw UID`、`terminal UID`（连接受控终端），`terminal UID --link`（显示网页入口） |
| 历史与结构 | `rename UID TITLE`、`fork UID`、`compact UID`、`rewind UID --before ID`、`tree UID`、`parent UID PARENT` |
| 整理与资源 | `group UID NAME`、`star UID`、`unstar UID`、`usage UID`、`resources UID` |
| 迁移与回收站 | `move UID --to NODE`、`delete UID`、`delete UID --tree`、`trash list --node NODE`、`trash restore ID --node NODE`、`trash purge ID --node NODE` |

普通 `send` 根据会话状态立即发送或排队。`wait UID --request-id ID` 根据来源返回已投递状态或可核实的轮次结果。返回 `task_status: "unknown"` 表示轮次是否完成仍待确认。`queue UID` 和 `requests UID` 只读取当前状态。

要干预 Codex 当前回合，带着活动回合的 ID 调用 `steer` 并检查返回的投递状态。停止单个会话或用 `stop UID --tree` 停止整棵树时，若有忙碌或状态未知的实例，先返回 `confirm_required`。核实后加 `--confirm` 执行。[投递状态](conversation.md)

移动、回退及删除也先查看预览，再按回执确认。跨机移动可用 `move UID --to NODE --plan` 查看清单，再用 `move UID --to NODE --apply --operation-id ID` 执行同一清单。[会话移动](session-move.md)

`delete UID --tree` 预览该会话所在节点的整棵原生会话树。选中子会话时，清单也可能包含祖先、兄弟分支和隐藏的历史代次。其他节点的挂载会话保留在各自节点。核对预览中的 `members` 后，将完整 UID 用逗号连接，连同预览的 `request_id` 一起确认。节点会重新检查成员和运行状态。用同一请求 ID 查询结果或重试，完成后可从回收站恢复整棵树。[树删除合同](trash.md#whole-session-trees)

```sh
sessiondock delete "$uid" --tree
sessiondock delete "$uid" --tree --confirm --request-id "$request_id" --members "$members"
sessiondock delete "$uid" --tree --status --request-id "$request_id"
```

清空一个回收站条目时先用 `trash purge ID` 查看影响范围。若预览返回级联成员，用 `--members UID,UID` 和 `--confirm` 确认该清单。[回收站](trash.md)
