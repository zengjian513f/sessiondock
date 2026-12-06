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
    "regex",
    "case",
    "word",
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
        "models" => "mode source cwd",
        "list" => "source project force active since",
        "search" => "source limit regex case word",
        "resolve" => "source sid",
        "continue" => {
            "mode source cwd prompt prompt-file parent no-parent model effort request-id wait timeout create-cwd"
        }
        "create" => {
            "mode source cwd prompt prompt-file parent no-parent model effort request-id ephemeral detach wait timeout create-cwd"
        }
        "resume" => "mode prompt prompt-file request-id wait timeout",
        "status" => "job-id request-id mode agent",
        "history" => "agent cursor limit start",
        "watch" => "agent once timeout mode",
        "wait" => "job-id mode agent request-id turn-id timeout",
        "send" => "mode prompt prompt-file model effort request-id wait timeout agent",
        "steer" => "mode prompt prompt-file model effort request-id turn-id wait timeout agent",
        "queue" => "confirm request-id",
        "requests" => "",
        "respond" => "result request-id",
        "interrupt" => "request-id",
        "stop" => "tree mode request-id confirm",
        "freeze" | "thaw" => "instance-id",
        "terminal" => "link force",
        "tree" | "star" | "unstar" | "usage" => "",
        "rename" | "compact" => "request-id",
        "fork" => "before request-id",
        "rewind" => "before last-seen confirm request-id",
        "parent" | "group" => "clear",
        "resources" => "scope",
        "move" => "to members confirm operation-id status cancel plan",
        "delete" if tree => "tree confirm members request-id status",
        "delete" => "confirm",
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
                        .ok_or_else(|| format!("未知选项 {word}"))?,
                };
                let val = if FLAGS.contains(&key) && value.is_none() {
                    None
                } else if VALUES.contains(&key) {
                    Some(
                        match value {
                            Some(v) => v,
                            None => words
                                .next()
                                .ok_or_else(|| format!("--{key} 需要一个值"))??,
                        }
                        .to_owned(),
                    )
                } else {
                    return Err(format!("无效选项 {word}").into());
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
                return Err(format!("{} 不接受 --{key}", self.cmd).into());
            }
        }
        if self.flag("no-parent") && self.flag("parent") {
            return Err("--parent 和 --no-parent 不能同时使用".into());
        }
        if let Some(t) = self.value("timeout") {
            t.parse::<u64>()?;
        }
        Ok(())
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
