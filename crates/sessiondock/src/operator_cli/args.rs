use super::Result;
use std::{collections::BTreeMap, ffi::OsString, io::Read};

pub(super) struct Args {
    pub cmd: String,
    pub pos: Vec<String>,
    opts: BTreeMap<String, Option<String>>,
}

const FLAGS: &[&str] = &[
    "help",
    "json",
    "ephemeral",
    "detach",
    "create-cwd",
    "no-parent",
    "wait",
    "once",
    "plan",
    "active",
    "link",
    "force",
    "confirm",
    "tree",
    "clear",
    "status",
    "cancel",
    "exact",
    "regex",
    "case",
    "word",
    "refresh",
];
const VALUES: &[&str] = &[
    "hub",
    "node",
    "mode",
    "source",
    "cwd",
    "prompt",
    "prompt-file",
    "parent",
    "model",
    "effort",
    "request-id",
    "job-id",
    "turn-id",
    "timeout",
    "cursor",
    "limit",
    "agent",
    "result",
    "instance-id",
    "before",
    "last-seen",
    "scope",
    "to",
    "record",
    "members",
    "operation-id",
    "project",
    "start",
    "since",
    "sid",
];

pub(super) fn command_options(cmd: &str, tree: bool) -> Result<&'static str> {
    Ok(match cmd {
        "nodes" => "",
        "models" => "mode source cwd refresh",
        "list" => "source project force active since",
        "search" => "source limit regex case word",
        "resolve" => "source sid record exact",
        "continue" => {
            "mode source cwd prompt prompt-file parent no-parent model effort request-id wait timeout create-cwd"
        }
        "create" => {
            "mode source cwd prompt prompt-file parent no-parent model effort request-id ephemeral detach wait timeout create-cwd"
        }
        "resume" => "mode prompt prompt-file request-id wait timeout",
        "status" => "job-id request-id mode agent",
        "history" => "agent cursor limit start record exact",
        "watch" => "agent once timeout mode",
        "wait" => "job-id mode agent request-id turn-id timeout",
        "send" => "mode prompt prompt-file model effort request-id wait timeout agent",
        "steer" => "mode prompt prompt-file request-id turn-id wait timeout agent",
        "queue" => "confirm request-id",
        "requests" => "",
        "respond" => "result",
        "interrupt" => "",
        "stop" => "tree mode confirm",
        "freeze" | "thaw" => "instance-id",
        "terminal" => "link force",
        "tree" | "star" | "unstar" | "usage" => "",
        "rename" | "compact" => "request-id",
        "fork" => "before request-id",
        "rewind" => "before last-seen confirm request-id",
        "parent" | "group" => "clear",
        "resources" => "scope",
        "move" => "to members confirm operation-id status cancel plan",
        "delete" if tree => "tree confirm members request-id status record",
        "delete" => "confirm record",
        "trash" => "confirm members",
        _ => return Err(format!("未知的会话命令 {cmd}").into()),
    })
}

impl Args {
    pub fn parse(arguments: &[OsString]) -> Result<Self> {
        let mut args = Self {
            cmd: String::new(),
            pos: Vec::new(),
            opts: BTreeMap::new(),
        };
        let mut words = arguments
            .iter()
            .map(|s| s.to_str().ok_or("参数须使用 UTF-8"));
        let mut literal = false;
        while let Some(word) = words.next() {
            let word = word?;
            if !literal && word == "--" {
                literal = true;
                continue;
            }
            if !literal && word.starts_with('-') && word != "-" {
                let (key, value) = word
                    .split_once('=')
                    .map_or((word, None), |(k, v)| (k, Some(v)));
                let key = match key {
                    "-p" => "prompt",
                    "-h" => "help",
                    "--request" => "request-id",
                    "--turn" => "turn-id",
                    "--apply" => "confirm",
                    _ => key
                        .strip_prefix("--")
                        .ok_or_else(|| format!("未知选项 {word}（运行 --help 查看可用选项）"))?,
                };
                let val = if FLAGS.contains(&key) && value.is_none() {
                    None
                } else if VALUES.contains(&key) {
                    Some(
                        match value {
                            Some(v) => v,
                            None => {
                                let next = words
                                    .next()
                                    .ok_or_else(|| format!("--{key} 需要一个值"))??;
                                if next.starts_with("--") || matches!(next, "-h" | "-p") {
                                    return Err(format!(
                                        "--{key} 缺少值；要传入 {next} 原文，请写成 --{key}={next}"
                                    )
                                    .into());
                                }
                                next
                            }
                        }
                        .to_owned(),
                    )
                } else {
                    return Err(format!("无效选项 {word}（运行 --help 查看可用选项）").into());
                };
                if args.opts.insert(key.to_owned(), val).is_some() {
                    return Err(format!("选项 --{key} 重复").into());
                }
            } else if args.cmd.is_empty() {
                args.cmd = word.to_owned();
            } else {
                args.pos.push(word.to_owned());
            }
        }
        if matches!(
            args.cmd.as_str(),
            "models" | "create" | "continue" | "list" | "search" | "resolve"
        ) && let Some(value) = args.opts.remove("agent")
            && args.opts.insert("source".into(), value).is_some()
        {
            return Err("--agent 和 --source 只能指定一次".into());
        }
        Ok(args)
    }
    pub fn flag(&self, key: &str) -> bool {
        self.opts.contains_key(key)
    }
    pub fn value(&self, key: &str) -> Option<&str> {
        self.opts.get(key)?.as_deref()
    }
    pub fn required(&self, index: usize, label: &str) -> Result<&str> {
        self.pos
            .get(index)
            .filter(|s| !s.is_empty())
            .map(String::as_str)
            .ok_or_else(|| format!("{} 缺少 {label}", self.cmd).into())
    }
    pub fn option(&self, key: &str) -> Result<&str> {
        self.value(key)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("需要 --{key}").into())
    }
    pub fn max_pos(&self, max: usize) -> Result<()> {
        if self.pos.len() > max {
            return Err(format!("{} 有多余的位置参数", self.cmd).into());
        }
        Ok(())
    }
    pub fn check(&self) -> Result<()> {
        let allowed = command_options(&self.cmd, self.flag("tree"))?;
        for key in self.opts.keys() {
            if !["json", "hub", "node", "help"].contains(&key.as_str())
                && !allowed.split_whitespace().any(|x| key == x)
            {
                let hint = if allowed.is_empty() {
                    format!("（运行 {} --help 查看用法）", self.cmd)
                } else {
                    let opts = allowed
                        .split_whitespace()
                        .map(|x| format!("--{x}"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!("（可用选项：{opts}；运行 {} --help 查看用法）", self.cmd)
                };
                return Err(format!("{} 不接受 --{key}{hint}", self.cmd).into());
            }
        }
        if self.flag("no-parent") && self.flag("parent") {
            return Err("--parent 和 --no-parent 不能同时使用".into());
        }
        if let Some(t) = self.value("timeout") {
            t.parse::<u64>().map_err(|_| "--timeout 需要非负整数秒数")?;
        }
        for key in ["limit", "start"] {
            if let Some(value) = self.value(key) {
                let n = value
                    .parse::<usize>()
                    .map_err(|_| format!("--{key} 需要非负整数"))?;
                if self.cmd == "history" && key == "limit" && n == 0 {
                    return Err("history --limit 需要正整数".into());
                }
            }
        }
        for (key, value) in &self.opts {
            if value.as_ref().is_some_and(|v| v.trim().is_empty()) {
                return Err(format!("--{key} 需要非空值").into());
            }
        }
        self.check_form()
    }

    fn reject(&self, keys: &[&str], reason: &str) -> Result<()> {
        if let Some(key) = keys.iter().find(|key| self.flag(key)) {
            return Err(format!("{} 不接受 --{key}：{reason}", self.cmd).into());
        }
        Ok(())
    }

    // Options which are meaningful for one form of a command can be harmful to ignore
    // on another (for example, a receipt selector next to an ephemeral output read).
    fn check_form(&self) -> Result<()> {
        match self.cmd.as_str() {
            "models"
                if self.value("mode") == Some("cli")
                    || matches!(
                        self.value("source"),
                        Some("codex" | "kiro" | "agy" | "omp" | "shell")
                    ) =>
            {
                self.reject(
                    &["cwd"],
                    "只有 claude/grok/opencode/codebuddy/droid SDK 的模型查询接收工作目录",
                )
            }
            "create" | "continue" | "resume" | "send" | "steer" => {
                if self.cmd == "resume" && !self.flag("prompt") && !self.flag("prompt-file") {
                    self.reject(
                        &["request-id"],
                        "恢复原会话以 UID 定位；请求标识只用于随后投递的提示词",
                    )?;
                }
                let exec = self.cmd == "create"
                    && self
                        .value("mode")
                        .or_else(|| self.pos.first().map(String::as_str))
                        == Some("exec");
                if !self.flag("wait") && (!exec || self.flag("detach")) {
                    self.reject(&["timeout"], "--timeout 只对 --wait 或前台 exec 生效")?;
                }
                Ok(())
            }
            "wait" | "status"
                if self.flag("job-id")
                    || matches!(self.pos.as_slice(), [kind, _] if kind == "exec") =>
            {
                self.reject(
                    &["request-id", "turn-id", "agent", "mode"],
                    "exec 作业只用 job_ref 或 job_id 定位",
                )
            }
            "status" if !self.flag("request-id") => self.reject(
                &["agent", "mode"],
                "UID 的运行状态没有投递通道；查询投递需要 --request-id",
            ),
            "terminal" if self.flag("json") || self.flag("link") => {
                self.reject(&["force"], "链接输出不申请终端控制权")
            }
            "queue" if self.pos.len() == 1 => {
                self.reject(&["confirm", "request-id"], "查看队列不修改条目")
            }
            "queue"
                if self
                    .pos
                    .get(1)
                    .is_some_and(|v| !matches!(v.as_str(), "retry" | "cancel")) =>
            {
                self.reject(
                    &["confirm", "request-id"],
                    "仅 cancel 或 retry 状态不明的队列项可能需要确认",
                )
            }
            "trash" if self.pos.first().is_none_or(|action| action != "purge") => {
                self.reject(&["confirm", "members"], "只有 purge 确认永久清除和级联成员")
            }
            _ => Ok(()),
        }
    }
    pub fn request_id(&self) -> Result<String> {
        if self.flag("request-id") {
            return Ok(self.option("request-id")?.to_owned());
        }
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|_| "无法生成请求 ID")?;
        Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
    }
    pub fn prompt(&self, positional: Option<&str>) -> Result<Option<String>> {
        let result = match (self.value("prompt"), self.value("prompt-file"), positional) {
            (None, None, None) => None,
            (Some(text), None, None) | (None, None, Some(text)) => Some(text.to_owned()),
            (None, Some("-"), None) => {
                let mut text = String::new();
                std::io::stdin().read_to_string(&mut text)?;
                Some(text)
            }
            (None, Some(path), None) => Some(std::fs::read_to_string(path)?),
            _ => return Err("位置提示词、--prompt 和 --prompt-file 只能使用一种".into()),
        };
        if result.as_deref().is_some_and(|s| s.trim().is_empty()) {
            return Err("提示词为空".into());
        }
        Ok(result)
    }
}
