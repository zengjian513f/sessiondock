//! Offline command help. The option list is also used to validate invocations.
use super::{Args, HELP, Result, args::command_options};
use std::io::{self, Write};

const MODE_CHOICE: &str = "新建默认用 SDK。步骤少、输入和交付物明确、只需最终结果时适合 create exec --ephemeral，例如一次性文档改写、对一批独立条目逐条提取字段。需要追问、分轮修改、回查过程或恢复会话时用 SDK。批量任务也按每项工作的性质选择模式。";
const PARENT: &str = "从可识别的会话发起时自动记录父会话。--parent SID 显式指定，--no-parent 关闭关联，两者互斥。无痕作业的父级只记在回执 nest_parent 中。";

struct Topic {
    usage: &'static str,
    modes: &'static str,
    detail: &'static str,
    example: &'static str,
}

fn topic(cmd: &str, sub: Option<&str>) -> Result<Topic> {
    let (usage, modes, detail, example) = match (cmd, sub) {
        ("nodes", _) => (
            "nodes",
            "节点目录，独立于会话模式。",
            "列出注册节点的名称与 ID。跨机新建时用 --node 选择目标。",
            "nodes",
        ),
        ("models", _) => (
            "models --source SOURCE [--mode sdk|cli] [--refresh]",
            "SDK（默认）或交互式 CLI。",
            "查询指定来源在目标节点公布的模型与设置。claude、grok、opencode、codebuddy 和 droid 的 SDK 可指定探测目录。",
            "models --node NODE --source claude --mode sdk",
        ),
        ("list", _) => (
            "list [--active] [--since TIME] [--project PATH]",
            "会话目录；有记录的会话可查。",
            "返回会话 SID 和元数据。--active 用当前活动清单过滤，--since 按更新时间过滤。",
            "list --node NODE --source codex --since 7d",
        ),
        ("search", _) => (
            "search QUERY",
            "可索引的会话历史，涵盖 SDK、CLI 与产生历史的普通 exec。",
            "在原文中搜索，返回命中片段及会话身份。用引号包住带空格的表达式。",
            "search '测试失败' --source codex --limit 20",
        ),
        ("resolve", _) => (
            "resolve SID | resolve --sid SID",
            "会话目录，与运行模式无关。",
            "把原生 SID 或 SID 解析为列表中的完整 SID。无法唯一定位时检查候选，用来源或节点缩小范围。",
            "resolve --sid SID --source codex --node NODE",
        ),
        ("create", None) => (
            "create [sdk|cli|exec] --cwd DIR [OPTIONS]",
            "SDK（默认）、交互式 CLI、一次性 exec、无痕 exec。",
            "sdk / cli 可空建，也可提交首条提示词。exec 需要已有目录及非空提示词，支持 Codex、Claude。通过 Hub 新建必须指定 --node。按模式查参数可用 create sdk --help、create cli --help 或 create exec --help。",
            "create --node NODE --cwd /work/demo -p '列出测试入口'",
        ),
        ("create", Some("sdk")) => (
            "create sdk --cwd DIR [OPTIONS]",
            "SDK，省略创建模式时使用。",
            "在目标节点打开可继续对话的 SDK 会话，返回 sid。提供提示词时另有 submission 回执。后续可用 send 发送、history 查看、requests 查交互请求。通过 Hub 创建须带 --node。",
            "create sdk --node NODE --cwd /work/demo --prompt-file task.txt --wait",
        ),
        ("create", Some("cli")) => (
            "create cli --cwd DIR [OPTIONS]",
            "交互式 CLI；目标节点需要已配置的启动器。",
            "启动受控终端。首条提示词只在节点识别到原生消息编辑区后投递。普通首条提示加 --wait 会等到原生历史确认用户输入，--timeout 超时会保留已投递回执并返回非零。原生菜单命令或 shell 只确认终端投递。登录、信任授权或选择界面需用户通过 terminal LAUNCH_REF 处理，之后用原 --request-id 和相同正文重试。绑定前返回的 launch_ref 可用于 status、terminal、freeze、thaw 和 stop。通过 Hub 创建须带 --node。",
            "create cli --node NODE --source claude --cwd /work/demo -p '检查构建'",
        ),
        ("create", Some("exec")) => (
            "create exec --cwd DIR (-p TEXT | --prompt-file FILE) [--ephemeral] [--detach]",
            "普通 exec 或无痕 exec，只支持 Codex 和 Claude。",
            "在目标节点已有的目录执行一次，默认等待退出并输出结果。普通 exec 可产生原生历史；无痕 exec 没有可恢复历史，任务写入工作目录的文件仍会保留。--detach 立即返回 job_ref；用 status --job-id 查状态，wait --job-id 取输出。无痕输出只在内存暂存，完成后最多五分钟，客户端成功输出并确认后释放。通过 Hub 创建须带 --node。更改来源或切换无痕模式须使用新的 --request-id。",
            "create exec --node NODE --source codex --cwd /work/demo --ephemeral --prompt-file task.txt --detach",
        ),
        ("resume", _) => (
            "resume SID [--mode sdk|cli] [-p TEXT]",
            "恢复已有历史为 SDK（默认）或交互式 CLI。",
            "沿用原会话身份。--request-id 只在同时投递提示词时使用。--mode cli 可能需要用户确认接管外部终端。可同时提交下一条提示词；用户停止的会话须由用户显式要求恢复。",
            "resume SID --mode sdk -p '继续分析' --wait",
        ),
        ("continue", _) => (
            "continue PREDECESSOR [--mode sdk|cli] [-p TEXT]",
            "新建 SDK（默认）或交互式 CLI 后继会话。",
            "以 PREDECESSOR 为前序，新建具有独立身份的后继。默认沿用前序来源和工作目录；可分别覆盖。通过 Hub 须指定新会话的 --node。前序关系和发起者的父子关系分开记录。",
            "continue PREDECESSOR --node NODE --cwd /work/demo --prompt-file task.txt",
        ),
        ("send", _) => (
            "send SID [TEXT | -p TEXT | --prompt-file FILE]",
            "运行中的 SDK 或交互式 CLI，默认根据运行状态选择。",
            "提交普通消息，按运行状态立即投递或排队。三种正文写法任选一种。逐轮 --model、--effort 和子代理 --agent 仅用于 SDK。相同 request_id 仅可重发相同输入。正文或选项冲突时返回 409；仅保留投递结果的旧 Codex 请求可用 status / wait 查询。向任务树外发送须用户主动提出或明确批准。",
            "send SID --prompt-file task.txt --request-id review-01 --wait",
        ),
        ("steer", _) => (
            "steer SID [TEXT | -p TEXT | --prompt-file FILE]",
            "仅 SDK，需要来源能引导当前活动轮次。",
            "把补充指令送入正在进行的轮次。Codex 主会话可自动取得活动轮次 ID；引导 Codex 子代理须同时给 --agent 和 --turn-id。其他来源由其引导能力决定，按 turn ID 定位仅限 Codex。",
            "steer SID -p '先检查测试输出' --turn-id TURN_ID",
        ),
        ("status", _) => (
            "status SID [--request-id ID] | status --job-id JOB_REF | status exec JOB_REF",
            "SDK、交互式 CLI；普通和无痕 exec 使用 job_ref。",
            "只读。SID 查询运行状态，tmux: 身份可查启动和绑定进度。带 --request-id 查投递回执；--mode、--agent 用于选择回执。exec 状态查询保留输出，取正文用 wait。",
            "status --job-id JOB_REF",
        ),
        ("history", _) => (
            "history SID [--start OFFSET | --limit N | --cursor CURSOR [--limit N]]",
            "有原生历史的会话；可在停止后读取。",
            "读取会话原文。--start 从原生偏移读取。单独指定 --limit 从最早一条开始分页，随后传 --cursor PAGE_NEXT 读取下一页，直到 page.next 为 null。--agent 选择有单独历史的子代理。无痕 exec 的输出用 wait 获取。",
            "history SID --start 0",
        ),
        ("watch", _) => (
            "watch SID [--mode sdk|cli] [--once] [--timeout SECONDS]",
            "SDK 事件或 CLI 会话历史变化，默认根据运行状态选择。",
            "只读跟随事件。--once 输出首个数据事件后退出。断线重连会报告 reconnecting，resync 表示可能存在重复或空缺。",
            "watch SID --once --timeout 15",
        ),
        ("wait", _) => (
            "wait SID (--request-id ID | --turn-id ID) | wait --job-id JOB_REF | wait exec JOB_REF",
            "SDK、交互式 CLI、普通及无痕 exec。按轮次等待仅限 Codex SDK。",
            "带 request_id 等本次投递。SDK 有关联轮次或执行观察时等待终态。原生执行错误会返回非零退出码；CLI 和仅有投递证据的来源返回 task_status=unknown。exec 等到进程退出并输出结果；读取无痕结果后确认释放输出。超时可带相同回执继续等。",
            "wait SID --request-id review-01 --timeout 120",
        ),
        ("queue", Some("cancel")) => (
            "queue SID cancel ITEM [--confirm]",
            "仅 SDK，条目须仍可撤销。",
            "用队列条目 ID 取消待投递输入。来源标记投递状态不明时可能要求 --confirm。处置他人的队列须用户授权。",
            "queue SID cancel ITEM",
        ),
        ("queue", Some("retry")) => (
            "queue SID retry ITEM [--confirm]",
            "仅 SDK，重试能力取决于来源及条目状态。",
            "用 queue SID 查条目状态。状态不明时有重复投递的可能，核实后按来源要求加 --confirm。",
            "queue SID retry ITEM",
        ),
        ("queue", Some("steer")) => (
            "queue SID steer ITEM",
            "仅 SDK，来源须支持把待投递项转为进行中轮次的引导。",
            "使用队列里的条目 ID，引导内容取自该条消息。",
            "queue SID steer ITEM",
        ),
        ("queue", None) => (
            "queue SID [cancel ITEM | retry ITEM | steer ITEM]",
            "仅 SDK；可执行的队列操作随来源及条目状态变化。",
            "只给 SID 读取当前队列。ITEM 取自队列返回的条目 ID。cancel 撤销待投递项，retry 重试，steer 将可引导的条目送入当前轮。取消或重试投递状态不明的 bridge: 队列项可能需要 --confirm。",
            "queue SID",
        ),
        ("requests", _) => (
            "requests SID",
            "仅 SDK，来源须支持待处理交互。",
            "读取当前 SDK 快照中的请求，列出供 respond 使用的 KEY 和请求内容。查看不会替用户答复。",
            "requests SID",
        ),
        ("respond", _) => (
            "respond SID KEY --result JSON",
            "仅 SDK，且指定请求仍在等待答复。",
            "KEY 来自 requests。按该请求描述构造 JSON 结果，提交会解除对应等待。权限审批的决定须由用户作出或明确授权。",
            "respond SID KEY --result \"$result_json\"",
        ),
        ("interrupt", _) => (
            "interrupt SID",
            "仅 SDK，需要正在运行且支持中断的轮次。",
            "请求中断当前轮次，会话保留。执行前须取得用户授权。",
            "interrupt SID",
        ),
        ("stop", _) => (
            "stop SID [--mode sdk|cli] [--confirm] | stop SID --tree [--confirm]",
            "SDK、交互式 CLI。exec 作业用 status 或 wait 查询。",
            "停止会话实例。终端启动回执 launch_ref 可用 stop LAUNCH_REF --mode cli --confirm 直接停止该实例。stop 不提供可重放的请求回执，不接受 --request-id。确认空闲时可立即停止；忙碌或状态不明时先返回确认提示。--tree 遍历可见挂载树，可能跨节点，不能同时指定 --mode。读树用 tree；执行 stop 前须取得用户授权。",
            "stop SID --tree",
        ),
        ("freeze", _) => (
            "freeze SID [--instance-id ID]",
            "支持冻结的受控终端实例。",
            "冻结当前终端进程，保留实例。也接受创建返回的 launch_ref，适用于尚无原生 SID 的受控进程。存在多个匹配项时须指定实例 ID。解冻用 thaw；该操作须用户授权。",
            "freeze SID --instance-id INSTANCE_ID",
        ),
        ("thaw", _) => (
            "thaw SID [--instance-id ID]",
            "支持冻结的受控终端实例。",
            "解冻并继续运行已有实例。也接受创建返回的 launch_ref。多个终端同时匹配时指定实例 ID。该操作须用户授权。",
            "thaw SID --instance-id INSTANCE_ID",
        ),
        ("terminal", _) => (
            "terminal SID [--link | --force]",
            "交互连接需要运行中的受控终端和本地 TTY。",
            "传入原生 SID 或创建回执的 launch_ref。默认申请终端控制权并连接。Ctrl+] 离开连接，会话继续运行。--link 或 --json 只返回浏览器入口。--force 会接管已有控制权，须用户授权。",
            "terminal SID --link",
        ),
        ("rename", _) => (
            "rename SID TITLE",
            "经 SDK 原生改名接口，需要来源支持。",
            "更改指定会话的标题。含空格的标题作为一个参数传入。",
            "rename SID '构建回归检查'",
        ),
        ("fork", _) => (
            "fork SID [--before POINT]",
            "经 SDK 原生分支接口，需要来源支持。",
            "从原会话创建有独立身份的分支。--before 选择来源接受的历史点，例如 Codex 的轮次 ID、Grok 的提示序号、Kiro 的消息 ID 或 OMP 的条目 ID。",
            "fork SID",
        ),
        ("compact", _) => (
            "compact SID",
            "仅有原生压缩能力的 SDK。",
            "请求来源压缩该会话的上下文，会改变后续轮次使用的历史。执行前须取得用户授权。",
            "compact SID",
        ),
        ("rewind", _) => (
            "rewind SID --before POINT [--last-seen UUID] [--confirm]",
            "经 SDK 操作，需要来源提供回退或分支能力。",
            "默认预览目标点，加 --confirm 执行。Codex 用轮次 ID，Grok 用提示序号，Claude 用消息 UUID，Kiro 从指定消息分支并调整原会话可见性。OMP 不支持回退，请用 fork --before <entry_id>。该操作须用户授权。",
            "rewind SID --before POINT",
        ),
        ("tree", _) => (
            "tree SID",
            "挂载会话目录，与启动模式无关。",
            "只读，列出以 SID 为根的可见挂载树和运行状态。partial 或节点错误表示结果可能不完整。整树删除使用的原生关系范围见 delete --help。",
            "tree SID",
        ),
        ("parent", _) => (
            "parent SID [PARENT_SID | --clear]",
            "会话挂载关系，与运行模式无关。",
            "只给 SID 读取父级。提供 PARENT_SID 重新挂载，--clear 解除挂载。跨机父级通过 Hub 指定，可用完整节点 SID 或 NODE/SOURCE:SID。改变或解除归属须用户授权。",
            "parent SID",
        ),
        ("group", _) => (
            "group SID [NAME | --clear]",
            "有目录记录的会话，与运行模式无关。",
            "只给 SID 读取当前分组；传名称设置分组，--clear 移出分组。",
            "group SID '回归检查'",
        ),
        ("star", _) => (
            "star SID",
            "会话目录，与运行模式无关。",
            "把会话标为星标，会更改目录元数据。",
            "star SID",
        ),
        ("unstar", _) => (
            "unstar SID",
            "会话目录，与运行模式无关。",
            "移除指定会话的星标。",
            "unstar SID",
        ),
        ("usage", _) => (
            "usage SID",
            "Codex 可查已记录的用量；其他来源走 SDK 的 usage 能力。",
            "读取已有的用量或配额数据，具体字段随来源变化。",
            "usage SID",
        ),
        ("resources", _) => (
            "resources SID [--scope direct|inclusive]",
            "有可观察资源的会话，与创建模式无关。",
            "读取会话的资源占用。direct 只取自身；inclusive（默认）计入关联范围。",
            "resources SID --scope direct",
        ),
        ("move", _) => (
            "move SID --to NODE [--plan [--members SID,SID] | (--apply | --status | --cancel) --operation-id ID]",
            "跨机 Hub 操作，支持已停止的 Claude、Codex、旧版目录格式的 Grok、Droid 和 Agy 会话。Grok Unified 的 SQLite 会话暂不支持迁移。",
            "默认准备迁移计划并登记操作。--members 选择源节点成员。Kiro、OpenCode、CodeBuddy 和 OMP 无可选迁移成员时，预览会拒绝。未提交的预览连续 60 秒无活动会被回收，--status 可刷新有效期。过期后重新 --plan 并核对清单。查询或重试时沿用预览的源会话 SID 或记录链接、--to 和 --operation-id，迁移完成后也可查询。目标节点保留原生 SID。准备或执行迁移须用户授权。",
            "move SID --to NODE --status --operation-id OP_ID",
        ),
        ("delete", _) => (
            "delete SID [--confirm] | delete SID --tree [--confirm --members SID,SID | --status] [--request-id ID]",
            "有记录的会话；单项删除效果取决于来源。",
            "默认预览。单项删除时，OpenCode 永久删除并包含原生子会话，Agy/Kiro 永久删除，Claude、Codex、Grok、Droid、CodeBuddy 和 OMP 移入回收站。Grok Unified 的 SQLite 会话也可按单项移入回收站。--tree 适用于 Claude、Codex、旧版目录格式的 Grok、Droid、CodeBuddy 和 OMP 的完整原生树。预览范围限所属节点，可能包含祖先、同级和隐藏历史。预览拒绝的来源没有可确认的成员清单。执行时原样传回预览的 request_id、完整 members 和 --confirm。用 --tree --status --request-id 查询进度。执行删除须用户授权。",
            "delete SID --tree",
        ),
        ("trash", Some("list")) => (
            "trash list",
            "回收站目录。",
            "列出条目 ID、来源和可能受影响的会话。--node 只查看该节点。Agy、Kiro 和 OpenCode 通过原生接口永久删除会话，这些操作不会产生回收站条目。",
            "trash list --node NODE",
        ),
        ("trash", Some("restore")) => (
            "trash restore ENTRY_ID",
            "可恢复的回收站条目。",
            "可恢复 Claude、Codex、Grok、Droid、CodeBuddy、OMP 的回收站条目。使用 list 返回的条目 ID 恢复，命令提交后立即执行，须事先取得用户授权。",
            "trash restore ENTRY_ID --node NODE",
        ),
        ("trash", Some("purge")) => (
            "trash purge ENTRY_ID [--confirm [--members SID,SID]]",
            "回收站条目。",
            "先读预览中的 sids。用户批准永久清除后，加 --confirm；有级联影响时同时传回完整成员清单。",
            "trash purge ENTRY_ID --node NODE",
        ),
        ("trash", None) => (
            "trash [list | restore ENTRY_ID | purge ENTRY_ID [--confirm [--members SID,SID]]]",
            "回收站条目，与会话运行模式无关。",
            "默认 list。restore 按条目 ID 立即恢复；purge 先预览，核对后用 --confirm 永久清除。有级联成员时必须同时传回预览中的完整 sids。恢复和永久清除都须用户授权。",
            "trash list --node NODE",
        ),
        _ => return Err(format!("未知的帮助主题 {cmd} {}", sub.unwrap_or("")).into()),
    };
    Ok(Topic {
        usage,
        modes,
        detail,
        example,
    })
}

fn option(cmd: &str, key: &str) -> Result<&'static str> {
    let line = match key {
        "hub" => {
            "--hub URL              Hub 或节点地址，默认使用 SESSIONDOCK_URL 或本机 8742 端口。"
        }
        "node" => "--node NAME|ID         选目标节点。名称不唯一时使用节点 ID。",
        "json" => "--json                 以紧凑 JSON 输出；terminal 用此选项只返回入口。",
        "help" => "-h, --help             显示本页，可离线查看。",
        "mode" if cmd == "create" => {
            "--mode sdk|cli|exec    等同于位置模式，二者只选一种，默认 sdk。"
        }
        "mode" if cmd == "steer" => "--mode sdk             指定 SDK 引导通道。",
        "mode" if matches!(cmd, "wait" | "status") => {
            "--mode auto|sdk|cli    选择 SID 投递回执通道，默认 auto。与 --job-id 互斥。"
        }
        "mode" => "--mode sdk|cli         选择 SDK 或交互式 CLI 通道。",
        "source" => {
            "--source, --agent SOURCE  来源名，如 codex、claude。create 默认 codex；continue 默认沿用前序。"
        }
        "cwd" if cmd == "models" => {
            "--cwd DIR              仅用于 claude/grok/opencode/codebuddy/droid 的 SDK 模型探测。"
        }
        "cwd" => "--cwd DIR              目标节点上的工作目录。",
        "prompt" => "-p, --prompt TEXT      提示词原文，与 --prompt-file 互斥。",
        "prompt-file" => {
            "--prompt-file FILE|-   读取调用端 UTF-8 文件；用 - 从标准输入读取并保留换行。"
        }
        "parent" => {
            "--parent SID           显式指定父会话。跨节点须连 Hub，可用完整 SID 或 NODE/SOURCE:SID。"
        }
        "no-parent" => "--no-parent            关闭自动父子关联，与 --parent 互斥。",
        "create-cwd" => "--create-cwd           SDK / CLI 工作目录不存在时创建。",
        "model" => "--model MODEL          选择来源支持的模型。交互式 CLI 在创建时指定。",
        "effort" => "--effort LEVEL         来源支持的推理强度，可用 models 查看。",
        "ephemeral" => {
            "--ephemeral            仅 exec。使用提供方的无痕执行，保留作业回执，输出临时存于内存。"
        }
        "detach" => {
            "--detach               仅 exec。先返回 job_ref，稍后用 wait --job-id JOB_REF 取结果。与 --timeout 互斥。"
        }
        "wait" => {
            "--wait                 提交后按请求等待。交互式 CLI 新建时，对普通首条提示核对原生输入；这项确认不含模型答复。"
        }
        "timeout" => {
            "--timeout SECONDS      本次等待上限，单位为秒。新建、恢复和发送时须配合 --wait 或前台 exec。"
        }
        "once" => "--once                 输出首个数据事件后退出。",
        "request-id" if matches!(cmd, "wait" | "status") => {
            "--request-id, --request ID  查原投递回执，使用提交时返回的 request_id。"
        }
        "request-id" if cmd == "queue" => {
            "--request-id, --request ID  仅操作支持该请求标识的队列条目，查看队列不接收此参数。"
        }
        "request-id" => {
            "--request-id, --request ID  本次请求的标识；重试同一操作沿用原 ID 和参数。"
        }
        "job-id" => {
            "--job-id JOB_REF       exec 创建回执中的 job_ref。用裸 job_id 访问 Hub 时须带 --node。不能同时指定 SID、请求、轮次、模式或子代理。"
        }
        "turn-id" => "--turn-id, --turn ID   Codex SDK 活动或已提交轮次的 ID。",
        "agent" => "--agent AGENT_ID       指定子代理身份；依赖该来源提供子代理数据。",
        "cursor" => "--cursor CURSOR        使用历史结果中的 partial.cursor 或上一页的 page.next。",
        "limit" if cmd == "history" => {
            "--limit N              每页最多返回的事件数（正整数），省略 --cursor 时从最早一条开始。"
        }
        "limit" => "--limit N              最多返回的搜索结果数。",
        "start" => "--start OFFSET         从历史偏移读取，与 --cursor 互斥。",
        "since" => {
            "--since TIME           按最后更新时间过滤，如 7d、24h、UTC 日期或 RFC3339 时间。"
        }
        "project" => "--project PATH         只列出指定项目的会话。",
        "active" => "--active               只列出当前活动的会话。",
        "force" if cmd == "terminal" => {
            "--force                强制接管已有终端控制权，须用户授权。与 --link、--json 互斥。"
        }
        "force" => "--force                强制刷新会话清单。",
        "refresh" => "--refresh              忽略缓存，强制目标节点重新探测模型目录。",
        "link" => "--link                 只输出浏览器入口，不申请终端控制权。",
        "regex" => "--regex                把 QUERY 按正则表达式匹配。",
        "case" => "--case                 区分大小写。",
        "word" => "--word                 匹配完整单词。",
        "exact" => "--exact                读取指定的历史记录，停在该次回退之前。",
        "record" => "--record PATH          从同一 SID 的候选项中选择指定的记录路径。",
        "sid" => "--sid SID              原生会话标识，与位置参数二选一。",
        "result" => "--result JSON          该交互请求所需的 JSON 答复，作为一个参数传入。",
        "instance-id" => "--instance-id ID       选择确切的受控终端实例。",
        "scope" => "--scope direct|inclusive  自身或包含关联资源的范围，默认 inclusive。",
        "tree" if cmd == "stop" => {
            "--tree                 停止可见挂载树中的活动实例，不能与 --mode 同用。"
        }
        "tree" => "--tree                 在所属节点操作整棵原生会话树。",
        "clear" => "--clear                清除现有值，不能同时指定新值。",
        "before" => "--before POINT         来源识别的历史位置，格式见上面的操作说明。",
        "last-seen" => "--last-seen UUID       仅 Claude。调用者最后看到的用户消息 UUID。",
        "to" => "--to NODE              迁移的目标节点，须与源节点不同。",
        "plan" => "--plan                 准备迁移清单并返回 operation_id（默认动作）。",
        "operation-id" => "--operation-id ID      指定已有迁移计划，用于提交、查询或取消。",
        "members" => "--members SID,SID      用逗号连接的成员 SID，范围须与当前操作的清单一致。",
        "confirm" if cmd == "move" => {
            "--apply, --confirm     向同一目标提交已有 operation_id 的计划。"
        }
        "confirm" => "--confirm, --apply     确认并执行上文所述的操作。",
        "status" if cmd == "move" => "--status               查询 --operation-id 对应的迁移状态。",
        "status" => "--status               使用 --tree 和原 --request-id 查询删除进度。",
        "cancel" => "--cancel               请求取消指定 operation_id，结果取决于所在阶段。",
        _ => return Err(format!("缺少 {cmd} --{key} 的帮助").into()),
    };
    Ok(line)
}

pub(super) fn show(args: &Args) -> Result<()> {
    match write_help(args, io::stdout().lock()) {
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe) =>
        {
            Ok(())
        }
        result => result,
    }
}

fn write_help(args: &Args, mut out: impl Write) -> Result<()> {
    let (cmd, pos) = if args.cmd == "help" {
        args.pos
            .split_first()
            .map_or(("", &[][..]), |(cmd, rest)| (cmd.as_str(), rest))
    } else {
        (args.cmd.as_str(), args.pos.as_slice())
    };
    if cmd.is_empty() {
        write!(out, "{HELP}")?;
        return Ok(());
    }
    let keys = command_options(cmd, true)?;
    let sub = match cmd {
        "create" => {
            if pos.len() > 1 || !pos.is_empty() && args.flag("mode") {
                return Err("使用 create [sdk|cli|exec] --help 查看一种创建模式".into());
            }
            pos.first().map(String::as_str).or(args.value("mode"))
        }
        "trash" => pos.first().map(String::as_str),
        "queue" if args.cmd == "help" => pos.first().map(String::as_str),
        "queue" => pos
            .get(1)
            .or_else(|| {
                pos.first()
                    .filter(|s| matches!(s.as_str(), "retry" | "cancel" | "steer"))
            })
            .map(String::as_str),
        _ if args.cmd == "help" && !pos.is_empty() => {
            return Err(format!("使用 sessiondock help {cmd} 查看该命令").into());
        }
        _ => None,
    };
    let page = topic(cmd, sub)?;
    writeln!(
        out,
        "用法  sessiondock {}\n\n适用模式  {}\n\n{}",
        page.usage, page.modes, page.detail
    )?;
    let support = super::source_support::help(cmd, sub);
    if !support.is_empty() {
        writeln!(out, "\n来源与参数  {support}")?;
    }
    if cmd == "create" {
        writeln!(out, "{MODE_CHOICE}")?;
        if sub.is_none() || sub == Some("sdk") {
            writeln!(
                out,
                "订阅实测（2026-12-06）  Codex、Grok、Agy、Kiro、Droid、CodeBuddy 已通过原版 SDK 创建与收发。Claude、OpenCode 缺少可用订阅登录。OpenCode SDK 还需要目标机已启动原生共享服务。\nGrok Unified 2.0.13  create sdk --source grok 使用目标机的 Grok 订阅登录。SessionDock 只读同步 session.sqlite 中的当前会话，send、watch、history 和恢复后继续收发均可用。旧版 Grok 目录继续使用原 SID。Unified 会话可移入回收站并恢复，暂不支持文件迁移。"
            )?;
        }
        if sub.is_none() || sub == Some("exec") {
            writeln!(
                out,
                "exec 验收（2026-12-06）  Codex 普通及无痕作业已通过真实订阅。Claude 已验证执行接口，本次未取得订阅回复。Grok、OpenCode、Agy、Kiro、Droid、CodeBuddy、OMP 均不支持普通或无痕 exec。"
            )?;
        }
    }
    if matches!(cmd, "send" | "resume") || (cmd == "create" && matches!(sub, None | Some("sdk"))) {
        writeln!(
            out,
            "Droid SDK 独占原生会话。同一 SID 已有独立 Droid 进程，或同目录中有身份尚未确认的 Droid 终端时，命令返回 droid_sdk_session_busy。新建独立任务可使用不同目录；继续原任务须先核对冲突终端的归属，经授权关闭该终端后可用 queue SID retry ITEM 重试失败的排队消息。"
        )?;
    }
    if matches!(cmd, "create" | "continue") {
        writeln!(out, "{PARENT}")?;
    }
    let relevant: Vec<_> = keys
        .split_whitespace()
        .filter(|key| match sub {
            Some("list" | "restore") => false,
            Some("steer") => !matches!(*key, "confirm" | "request-id"),
            Some("exec") => !matches!(*key, "mode" | "create-cwd" | "wait"),
            Some("sdk" | "cli") => !matches!(*key, "mode" | "ephemeral" | "detach"),
            _ => true,
        })
        .collect();
    if !relevant.is_empty() {
        writeln!(out, "\n命令参数")?;
        for key in relevant {
            writeln!(out, "  {}", option(cmd, key)?)?;
        }
    }
    writeln!(out, "\n公共选项")?;
    for key in ["hub", "node", "json", "help"] {
        writeln!(out, "  {}", option(cmd, key)?)?;
    }
    writeln!(out, "\n示例  sessiondock {}", page.example)?;
    Ok(())
}
