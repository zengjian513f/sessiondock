# 跨机器操作会话的 SessionDock CLI

在任一装有 `sessiondock` 的机器上指定可访问的 Hub。先用 `nodes` 找到目标节点，再用该节点的名称或 ID 创建会话。`--source` 指定 agent，创建时也可写 `--agent`，默认是 Codex。`--cwd` 是目标机器上的目录。`--json` 供脚本读取，创建回执的 `sid` 可直接传给后续命令。列表和搜索返回 `node_id`、`source`、原生 `sid` 和可选的 `record`。跨节点调用可用 `--node` 限定机器。

```sh
export SESSIONDOCK_URL='https://hub.example.invalid/sessiondock'
sessiondock nodes
sessiondock list --node build-node --since 7d
sessiondock --json create --node build-node --source codex --cwd /work/demo \
  --mode sdk --prompt '列出这个仓库的测试入口' --request-id inspect-demo-01
```

节点部署目录中的 `bin/sessiondock` 同时提供 CLI。仅安装了 Hub 的机器可用 `sessiondock-hub operator ...` 执行同一组命令。也可用 `--hub URL` 指定单次调用的入口。使用带认证的代理时，可从环境变量 `SESSIONDOCK_AUTHORIZATION` 或 `SESSIONDOCK_COOKIE` 提供该代理要求的请求头。Hub 到节点的连接沿用现有注册和鉴权配置。[Hub 配置](hub.md)

旧的记录 UID、旧网页链接及环境变量 `SESSIONDOCK_SESSION_UID` 仍可作为输入。回退后，普通历史和发送使用已确认的接续会话。需要查看旧记录时使用 `resolve --exact` 或 `history --exact`。同一节点有两份独立文件使用相同 SID 时，`resolve` 返回候选的 `record`，可用 `--record PATH` 或候选的会话链接选择。终端、审批、队列和分页游标始终核对原记录或实例。CLI 启动回执的 `launch_ref` 可用于原生历史出现前查询状态、打开终端、冻结、解冻和停止该实例。

读取旧版 JSON 字段的脚本可在迁移期间设置 `SESSIONDOCK_IDENTITY=legacy`。它保留旧字段和取值；新版命令默认输出 SID。

## 新建及首次派活

新建默认使用 SDK。步骤少、输入和交付物明确，只需要最终结果时，选无痕 `create exec --ephemeral`。例如按给定要求一次改写文档，或并行处理一批互相独立的字段提取任务。预计会追问、分轮审稿、回查操作过程或恢复会话时，选 SDK。批量任务也按每项工作的性质选择模式。各模式的参数可用 `sessiondock create --help` 或 `sessiondock create exec --help` 查看。

| 写法 | 行为 | 返回后可做什么 |
| --- | --- | --- |
| `create --mode sdk` | 创建 SDK 会话。省略模式时默认选 SDK。提供 prompt 时提交首轮 | 用返回的 SID 查看历史、追加任务或处理交互请求 |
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

`--prompt` 可简写为 `-p`。`--prompt-file FILE` 读取**调用端**的 UTF-8 文件，`--prompt-file -` 读取标准输入并保留换行。`send` 也接受单个位置参数作正文。一次调用只用一种输入方式。重试同一项派活时沿用同一节点、`--request-id` 和原参数，以免重复创建或重复投递。任务变化时换一个请求 ID。SDK 消息的 ID 已对应不同正文、附件、引用或模型选项时返回 `409 request_conflict`。已省略原始输入的旧 Codex 回执可用 `status` 或 `wait` 查询。对 exec，已有 ID 只能用于同一来源及同一种持久化模式。更换来源或切换无痕模式时重用 ID，节点会返回 `409 exec_request_conflict`。

## 父子关系

`create` 和 `continue` 可用 `--parent` 显式指定父会话。`send` 向已有会话投递消息，不建立父子关系。

**跨节点指定父会话需要连接 Hub**。`--hub URL` 和 `SESSIONDOCK_URL` 只选择服务地址。用 `GET /api/meta` 核对入口，`mode` 应为 `hub`。`local` 表示单节点服务。遇到“需要连接 Hub”时，保留父会话参数，改连 Hub。也可通过 SSH 到能访问 Hub 的机器上运行 CLI。

例如，父会话在 `review-node`，其 Agy 原生 ID 为 `$parent_native_sid`。用 `--node` 选择子节点，`--parent` 可传 `节点名/来源:原生SID` 或完整 Hub SID。

```sh
sessiondock --hub "$SESSIONDOCK_URL" --json create sdk \
  --node build-node --source codex --cwd /work/demo \
  --parent "review-node/agy:$parent_native_sid" --request-id review-demo-02 \
  -p '整理测试清单'
```

先核对 SDK 创建回执的 `session.nest_parent`。将回执的 `sid` 存入 `child_sid`，会话出现在 `sessiondock list` 后可用 `sessiondock parent "$child_sid"` 只读复核。列表更新前立即查询可能暂报“会话不存在”，不要因此重复创建。

经授权改挂已有会话时，使用 `parent CHILD_SID PARENT_SID`，跨节点父会话沿用上述写法。

`--no-parent` 明确关闭自动关联，与 `--parent` 互斥。两者都省略时，CLI 尝试识别发起会话。脚本可通过 `SESSIONDOCK_SESSION_SID` 提供完整 Hub SID。缺少可识别的身份或[进程证据](metadata.md#sidebar-parent)时，会话可能留在顶层。

有原生历史的普通 exec 完成后也可以关联到父会话。无痕 exec 仅在作业信息中记录 `nest_parent`。

## 已有会话

下表的 `SID` 可写成 `来源:原生标识`。Hub 返回的 `来源:节点ID~原生标识` 也可直接使用。`resume` 恢复原会话，`continue` 则在指定节点新建后继会话。模型、终端、交互、资源及归档能力取决于所选来源和目标节点。

| 用途 | 命令 |
| --- | --- |
| 查找与查看 | `nodes`、`models --node NODE --source SOURCE`、`list`、`search TEXT`、`resolve SID`、`history SID`、`status SID` |
| 接续会话 | `resume SID`、`continue SID --node NODE` |
| 派活及等待 | `send SID -p TEXT`、`steer SID -p TEXT --turn-id ID`、`watch SID`、`wait SID --request-id ID` |
| 队列与交互请求 | `queue SID`、`queue SID cancel ID`、`queue SID retry ID`、`queue SID steer ID`、`requests SID`、`respond SID KEY --result JSON` |
| 控制运行 | `interrupt SID`、`stop SID`、`stop SID --tree`、`freeze SID`、`thaw SID`、`terminal SID`（连接受控终端），`terminal SID --link`（显示网页入口） |
| 历史与结构 | `rename SID TITLE`、`fork SID`、`compact SID`、`rewind SID --before ID`、`tree SID`、`parent SID PARENT` |
| 整理与资源 | `group SID NAME`、`star SID`、`unstar SID`、`usage SID`、`resources SID` |
| 迁移与回收站 | `move SID --to NODE`、`delete SID`、`delete SID --tree`、`trash list --node NODE`、`trash restore ID --node NODE`、`trash purge ID --node NODE` |

`create cli -p TEXT --wait` 会等普通首条输入出现在原生历史中，`consumption: "observed"` 表示已看到用户输入。超过 `--timeout` 时保留原请求回执并以非零状态退出，可用原 `request_id` 继续等。Shell 输入和不产生原生历史的菜单命令只确认终端投递。

普通 `send` 根据会话状态立即发送或排队。`wait SID --request-id ID` 在 SDK 提供轮次或执行观察时等待该请求结算。原生执行报错时回执保留投递状态及错误，CLI 以非零状态退出。返回 `task_status: "unknown"` 表示轮次是否完成仍待确认。`queue SID` 和 `requests SID` 只读取当前状态。

要干预 Codex 当前回合，带着活动回合的 ID 调用 `steer` 并检查返回的投递状态。停止单个会话或用 `stop SID --tree` 停止整棵树时，若有忙碌或状态未知的实例，先返回 `confirm_required`。核实后加 `--confirm` 执行。[投递状态](conversation.md)

移动、回退及删除也先查看预览，再按回执确认。跨机移动可用 `move SID --to NODE --plan` 查看清单，再用 `move SID --to NODE --apply --operation-id ID` 执行同一清单。[会话移动](session-move.md)

`delete SID --tree` 预览该会话所在节点的整棵原生会话树。选中子会话时，清单也可能包含祖先、兄弟分支和隐藏的历史代次。其他节点的挂载会话保留在各自节点。核对预览中的 `members` 后，将完整 SID 用逗号连接，连同预览的 `request_id` 一起确认。节点会重新检查成员和运行状态。用同一请求 ID 查询结果或重试，完成后可从回收站恢复整棵树。[树删除合同](trash.md#whole-session-trees)

```sh
sessiondock delete "$sid" --tree
sessiondock delete "$sid" --tree --confirm --request-id "$request_id" --members "$members"
sessiondock delete "$sid" --tree --status --request-id "$request_id"
```

清空一个回收站条目时先用 `trash purge ID` 查看影响范围。若预览返回级联成员，用 `--members SID,SID` 和 `--confirm` 确认该清单。[回收站](trash.md)
