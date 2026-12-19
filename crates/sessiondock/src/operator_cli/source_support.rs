//! Source/operation combinations determined by the adapters. The installed
//! version, model catalog, active session and native history remain authoritative.
use super::{Args, Result};
use crate::lifecycle::{model::Source, models};

pub(super) fn provider(uid: &str) -> &str {
    uid.split_once(':').map_or(uid, |(source, _)| source)
}

pub(super) fn sdk_source(name: &str) -> Result<Source> {
    Source::parse(name)
        .filter(|s| *s != Source::Shell)
        .ok_or_else(|| format!("来源 {name} 没有会话 SDK。SDK 来源见 create sdk --help").into())
}

pub(super) fn model_source(name: &str) -> Result<()> {
    match Source::parse(name) {
        Some(Source::Shell) => Err("shell 没有模型目录".into()),
        None => Err(format!("未知的模型来源 {name}").into()),
        Some(_) => Ok(()),
    }
}

pub(super) fn agent_selector(uid: &str) -> Result<()> {
    let source = provider(uid);
    if matches!(source, "grok" | "opencode") {
        return Err(
            format!("{source} 子会话按自身的 UID 访问，请使用该 UID 并移除 --agent").into(),
        );
    }
    Ok(())
}

pub(super) fn history_only_agent(uid: &str) -> bool {
    matches!(provider(uid), "claude" | "agy" | "kiro" | "codebuddy" | "omp")
}

pub(super) fn sdk_agent_selector(uid: &str) -> Result<()> {
    agent_selector(uid)?;
    if history_only_agent(uid) {
        return Err(format!(
            "{} 的 --agent 仅支持读取子代理历史，可用 history 或 watch --mode cli",
            provider(uid)
        )
        .into());
    }
    Ok(())
}

fn direct_steer(source: Source) -> bool {
    matches!(
        source,
        Source::Codex | Source::Grok | Source::Agy | Source::Kiro | Source::Droid | Source::Omp
    )
}

fn model_syntax(source: Source, args: &Args) -> Result<()> {
    for field in ["model", "effort"] {
        if args.value(field).is_some_and(|v| v.trim().is_empty()) {
            return Err(format!("--{field} 不能为空").into());
        }
    }
    if matches!(source, Source::Opencode | Source::Omp)
        && let Some(model) = args.value("model")
        && !model
            .split_once('/')
            .is_some_and(|(provider, id)| !provider.is_empty() && !id.is_empty())
    {
        let label = if source == Source::Omp {
            "OMP"
        } else {
            "OpenCode"
        };
        return Err(format!("{label} --model 需要 provider/model").into());
    }
    Ok(())
}

pub(super) fn creation(name: &str, mode: &str, args: &Args) -> Result<()> {
    if mode == "exec" {
        return match name {
            "codex" | "claude" => Ok(()),
            _ => Err(format!("exec_unsupported: {name} 不支持普通或无痕 exec").into()),
        };
    }
    let source = if mode == "sdk" {
        sdk_source(name)?
    } else {
        Source::parse(name).ok_or_else(|| format!("未知的 PTY 来源 {name}"))?
    };
    model_syntax(source, args)?;
    if mode == "cli" {
        if source == Source::Shell && args.flag("model") {
            return Err("shell PTY 没有 --model".into());
        }
        if args.flag("effort") && !models::supports_effort(source) {
            return Err(format!("{name} PTY 没有 --effort").into());
        }
        for flag in ["model", "effort"] {
            if let Some(value) = args.value(flag)
                && !models::valid_choice(value.trim())
            {
                return Err(format!("无效的 PTY --{flag}，需要启动器接受的单个值").into());
            }
        }
    } else if source == Source::Opencode && args.flag("effort") && !args.flag("model") {
        return Err(
            "OpenCode SDK 创建时 --effort 是所选模型的 variant，须同时指定 --model provider/model"
                .into(),
        );
    }
    Ok(())
}

pub(super) fn sending(args: &Args, uid: &str, mode: &str, steer: bool) -> Result<()> {
    if mode == "cli" {
        if steer || args.flag("agent") || args.flag("turn-id") {
            return Err("PTY 发送不支持 steer、子代理 --agent 或 --turn-id".into());
        }
        if args.flag("model") || args.flag("effort") {
            return Err("PTY 的 --model 和 --effort 仅用于创建".into());
        }
        return Ok(());
    }
    let source = sdk_source(provider(uid))?;
    model_syntax(source, args)?;
    if args.flag("agent") {
        args.option("agent")?;
        sdk_agent_selector(uid)?;
    }
    if steer {
        if args.flag("turn-id") && source != Source::Codex {
            return Err("--turn-id 只适用于 Codex SDK 的 steer".into());
        }
        if !direct_steer(source) {
            return Err(format!(
                "{} 不支持直接 steer。查看 queue --help 了解队列操作",
                source.as_str()
            )
            .into());
        }
        if args.flag("model") || args.flag("effort") {
            return Err("steer 向现有轮次投递，不接受 --model 或 --effort".into());
        }
    } else if matches!(source, Source::Kiro | Source::Droid)
        && (args.flag("model") || args.flag("effort"))
    {
        return Err(format!(
            "{} SDK 的 send 不接受 --model 或 --effort。请在创建时指定，或在会话设置中切换",
            source.as_str()
        )
        .into());
    }
    Ok(())
}

pub(super) fn management(cmd: &str, args: &Args, uid: &str) -> Result<()> {
    let source = sdk_source(provider(uid))?;
    if source == Source::Codebuddy && matches!(cmd, "rename" | "compact" | "usage") {
        return Err(format!("CodeBuddy stream-json 没有 {cmd} 接口").into());
    }
    if source == Source::Agy && cmd == "respond" {
        return Err("Agy headless 没有可回答的原生审批或问题".into());
    }
    if source == Source::Omp && cmd == "rewind" {
        return Err("OMP 不支持 rewind；请使用 fork --before <entry_id> 从历史条目分支".into());
    }
    if matches!(cmd, "rewind" | "fork") && args.flag("before") {
        let before = args.option("before")?;
        if source == Source::Agy
            && before
                .strip_prefix("step:")
                .and_then(|s| s.parse::<i64>().ok())
                .is_none()
        {
            return Err("Agy --before 需要原生用户消息标识 step:N".into());
        }
    }
    if args.flag("last-seen") {
        args.option("last-seen")?;
    }
    if cmd == "queue" {
        let action = args.pos.get(1).map(String::as_str);
        let item = args.pos.get(2).map(String::as_str).unwrap_or("");
        let bridge = item.starts_with("bridge:");
        let bridge_action =
            source != Source::Codex && bridge && matches!(action, Some("cancel" | "retry"));
        for option in ["confirm", "request-id"] {
            if args.flag(option) && !bridge_action {
                return Err(format!("queue --{option} 仅用于取消或重试 bridge: 队列项").into());
            }
        }
        if action.is_some() && source != Source::Codex {
            if !bridge && (source != Source::Opencode || action == Some("retry")) {
                return Err(
                    "此操作需要 queue 返回的 bridge: ID。OpenCode 原生 inbox 项仅可 cancel/steer"
                        .into(),
                );
            }
            if action == Some("steer")
                && bridge
                && !matches!(
                    source,
                    Source::Kiro | Source::Agy | Source::Droid | Source::Omp
                )
            {
                return Err(format!("{} 不支持把 bridge: 队列项转为引导", source.as_str()).into());
            }
        }
    } else if args.flag("request-id") {
        // All eight native renames log the caller's ID, even where the provider
        // uses only the final title. Fork receipts are also owned by SessionDock.
        let accepts_id = source != Source::Codex
            && match cmd {
                "rename" | "fork" => true,
                "compact" => source != Source::Kiro,
                "rewind" => source != Source::Opencode,
                _ => false,
            };
        if !accepts_id {
            return Err(format!("{} {cmd} 不接受 --request-id", source.as_str()).into());
        }
    }
    Ok(())
}

pub(super) fn help(cmd: &str, mode: Option<&str>) -> &'static str {
    match (cmd, mode) {
        ("models", _) => {
            "codex、claude、grok、agy、opencode、kiro、codebuddy、droid、omp 提供模型查询。选项取决于目标机的配置、安装版本和模型目录。"
        }
        ("create", Some("sdk")) => {
            "SDK 可新建 codex、claude、grok、agy、opencode、kiro、codebuddy、droid、omp 会话。可用 --model 和 --effort 指定目标节点和模型支持的设置。OpenCode 和 OMP 的 --model 形如 provider/model；OpenCode 的 --effort 对应模型 variant，新建时须同时指定 --model provider/model。"
        }
        ("create", Some("cli")) => {
            "可新建 codex、claude、grok、agy、opencode、kiro、codebuddy、droid、omp 与 shell 终端。按 CLI 配置生成启动命令的 AI 启动器支持 --model，固定命令启动器不接受 --model 或 --effort。OpenCode 和 OMP 通过 provider/model 选择模型，OpenCode 没有独立的 PTY --effort。shell 没有模型或推理强度。"
        }
        ("create", None) | ("continue", _) => {
            "SDK 和交互式 CLI 均可新建 codex、claude、grok、agy、opencode、kiro、codebuddy、droid、omp 会话，交互式 CLI 另可启动 shell。固定命令的 PTY 启动器不接受 --model 或 --effort。OpenCode 和 OMP 的 --model 形如 provider/model，OpenCode 的 SDK --effort 是所选模型的 variant，PTY 没有独立的 --effort。"
        }
        ("resume", _) => {
            "codex、claude、grok、agy、opencode、kiro、codebuddy、droid、omp 可通过已配置的 SDK 或启用恢复的 CLI 启动器恢复。shell 没有可恢复的原生会话。恢复沿用原会话设置。"
        }
        ("send", _) => {
            "codex、claude、grok、agy、opencode、codebuddy、omp 的 SDK 消息可带 --model/--effort，kiro、droid 沿用会话设置。OpenCode 和 OMP 使用 --model provider/model。PTY 只发送文字。Codex 和 Droid 可用 --agent 向独立子代理投递。Grok、OpenCode 按子会话自身的 UID 投递。"
        }
        ("steer", _) => {
            "直接引导支持 codex、grok、agy、kiro、droid、omp，沿用当前轮次模型。Codex 可用 --turn-id 指定正在运行的轮次，对 Codex 子代理使用 --agent 时须同时指定 --turn-id。Grok 取决于已安装的原生扩展。OpenCode 通过 queue steer 更改既有 inbox 项。"
        }
        ("history" | "watch", _) => {
            "Codex、Droid 可用 --agent 定位有独立会话的子代理。Claude、Agy、Kiro、CodeBuddy、OMP 可用 --agent 读取已索引的子代理历史，watch 使用历史流。Grok、OpenCode 的子会话使用各自的 UID。"
        }
        ("status" | "wait", _) => {
            "Codex、Droid 的独立子会话可用主 UID 加 --agent 查询 SDK 投递。Grok、OpenCode 的子会话使用各自的 UID。Claude、Agy、Kiro、CodeBuddy、OMP 的子代理可通过 history 读取。"
        }
        ("queue", _) => {
            "Codex 队列项支持 cancel/retry/steer，具体操作取决于条目状态。八个 native SDK 的 bridge: 项支持 cancel/retry，其中 agy、kiro、droid、omp 还支持 steer。OpenCode 原生 inbox 项支持 cancel/steer。取消或重试 bridge: 项可用 --request-id 去重，--confirm 确认处理未知投递状态。"
        }
        ("requests" | "respond", _) => {
            "除 agy 外各 SDK 可处理来源实际提供的审批或问题。Agy headless 无答复接口。以 requests 返回的 key 和来源要求的 result 为准。答复由 key 定位。"
        }
        ("interrupt", _) => "SDK 按目标会话的活动轮次中断。此操作不接受 --request-id。",
        ("usage", _) => {
            "支持 codex、claude、grok、agy、opencode、kiro、droid、omp。CodeBuddy stream-json 没有用量查询。Codex 读原生记录，各来源返回的上下文、配额或令牌字段有所不同。"
        }
        ("compact", _) => {
            "支持 codex、claude、grok、agy、opencode、kiro、droid、omp。CodeBuddy stream-json 没有压缩。Grok 和 Kiro 依赖原生能力。Droid 依据原生回执可能切换会话。claude、grok、agy、opencode、droid、omp 接受 --request-id。"
        }
        ("rename", _) => {
            "支持 codex、claude、grok、agy、opencode、kiro、droid、omp。CodeBuddy stream-json 没有改名。除 Codex 外可用 --request-id 关联节点审计记录，其中 Kiro、Droid 和 OMP 还按请求去重。"
        }
        ("fork" | "rewind", _) => {
            "九个 SDK 按原生历史标识操作。Codex 选轮次 ID，Claude、CodeBuddy、Droid、OpenCode 选原生消息标识，Grok 选数字提示序号或 prompt:N，Agy 选 step:N，Kiro 选已持久化的原生消息 ID，OMP 选原生条目 ID（仅支持 fork，不支持 rewind）。Kiro 的回退在所选轮次之前建立新会话，OpenCode 暂存对话回退，Droid 回退创建新会话。--last-seen 仅用于 Claude 回退。除 Codex 外各分支接口接受 --request-id。回退接受该参数的来源是 claude、grok、agy、kiro、codebuddy、droid。"
        }
        _ => "",
    }
}
