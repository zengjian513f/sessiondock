use super::{CliProfile, Source, Value, background_cli, now, read_snapshot, save_async};
use chrono::{DateTime, FixedOffset};
use serde_json::Map;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

const DAY: i64 = 24 * 60 * 60;
const PROMPT: &str = "ping. Reply only pong, without tools.";
const AGY_AUTH: &str = ".gemini/antigravity-cli/antigravity-oauth-token";

fn time(value: &Value) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(value.as_str()?).ok()
}

fn bucket<'a>(snapshot: &'a Value, id: &str) -> Option<&'a Value> {
    snapshot["buckets"]
        .as_array()?
        .iter()
        .find(|bucket| bucket["id"] == id)
}

fn duration(window: &Value) -> Option<i64> {
    let seconds = if let Some(minutes) = window.as_i64() {
        minutes.checked_mul(60)?
    } else {
        match window.as_str()? {
            "weekly" | "seven_day" => 7 * DAY,
            label => {
                let (number, unit) = label.split_at_checked(label.len().checked_sub(1)?)?;
                let scale = match unit {
                    "d" => DAY,
                    "h" => 3600,
                    "m" => 60,
                    _ => return None,
                };
                number.parse::<i64>().ok()?.checked_mul(scale)?
            }
        }
    };
    (seconds >= DAY).then_some(seconds)
}

fn unstarted(
    snapshot: &Value,
    row: &Value,
    span: i64,
) -> Option<(DateTime<FixedOffset>, DateTime<FixedOffset>)> {
    if row["remaining_percent"].as_f64()? != 100.0 || duration(&row["window"])? != span {
        return None;
    }
    let captured = time(&snapshot["captured_at"])?;
    let resets = time(&row["resets_at"])?;
    ((resets - captured).num_seconds().abs_diff(span) <= 120).then_some((captured, resets))
}

fn follows_clock(
    previous: &Value,
    old_row: &Value,
    current: &Value,
    row: &Value,
    span: i64,
) -> bool {
    let Some((first, old_reset)) = unstarted(previous, old_row, span) else {
        return false;
    };
    let Some((second, new_reset)) = unstarted(current, row, span) else {
        return false;
    };
    let elapsed = (second - first).num_seconds();
    elapsed >= 60 && (new_reset - old_reset).num_seconds().abs_diff(elapsed) <= 30
}

fn active_after(snapshot: &Value, prefix: &str, span: i64, attempt: DateTime<FixedOffset>) -> bool {
    let (Some(rows), Some(captured)) = (
        snapshot["buckets"].as_array(),
        time(&snapshot["captured_at"]),
    ) else {
        return false;
    };
    if !snapshot["error"].is_null() || captured < attempt {
        return false;
    }
    let mut windows = rows
        .iter()
        .filter(|row| {
            row["id"].as_str().is_some_and(|id| id.starts_with(prefix))
                && duration(&row["window"]) == Some(span)
        })
        .peekable();
    windows.peek().is_some()
        && windows.all(|row| {
            let Some(resets) = time(&row["resets_at"]) else {
                return false;
            };
            let remaining = (resets - captured).num_seconds();
            (1..=span.saturating_add(120)).contains(&remaining)
                && row["remaining_percent"].as_f64().is_some_and(|left| {
                    (0.0..100.0).contains(&left) || (left == 100.0 && remaining < span - 120)
                })
        })
}

fn attempts_path(dir: &Path, source: Source) -> PathBuf {
    dir.join(format!("auto-start-{}.json", source.as_str()))
}

pub(super) async fn observe_activation(
    dir: &Path,
    source: Source,
    snapshots: &[&Value],
) -> std::io::Result<Map<String, Value>> {
    let path = attempts_path(dir, source);
    let mut attempts = match read_snapshot(&path, "").await {
        Some(Value::Object(attempts)) => attempts,
        _ => return Ok(Map::new()),
    };
    let previous_count = attempts.len();
    attempts.retain(|key, recorded| {
        let prefix = key.trim_end_matches(|c: char| c.is_ascii_digit());
        let (Ok(span), Some(attempt)) = (key[prefix.len()..].parse::<i64>(), time(recorded)) else {
            return true;
        };
        // An attempt suppresses retries while that window is still idle. An
        // observed activation ends the idle episode, including after an early reset.
        !snapshots
            .iter()
            .any(|snapshot| active_after(snapshot, prefix, span, attempt))
    });
    if attempts.len() != previous_count {
        save_async(path, Value::Object(attempts.clone())).await?;
    }
    Ok(attempts)
}

pub(super) async fn run(
    profile: &CliProfile,
    dir: &Path,
    account: &str,
    previous: &Value,
    current: &Value,
) -> bool {
    let groups: &[(&str, &str)] = match profile.source {
        Source::Codex => &[("codex:", "gpt-6-luna")],
        Source::Agy => &[
            ("gemini-", "gemini-4-hydrogen-low"),
            ("3p-", "claude-sonnet-5-5-low"),
        ],
        _ => return false,
    };
    let source = profile.source.as_str();
    let path = attempts_path(dir, profile.source);
    let mut attempts = match observe_activation(dir, profile.source, &[previous, current]).await {
        Ok(attempts) => attempts,
        Err(_) => {
            eprintln!("quota auto-start: {source} cannot save activation");
            return false;
        }
    };
    if !previous["error"].is_null() {
        return false;
    }
    let Some(rows) = current["buckets"].as_array() else {
        return false;
    };
    let mut sent = false;
    for &(prefix, model) in groups {
        let group = || {
            rows.iter().filter_map(move |row| {
                let id = row["id"].as_str()?;
                id.starts_with(prefix).then_some((id, row))
            })
        };
        if group().any(|(_, row)| {
            row["remaining_percent"]
                .as_f64()
                .is_some_and(|left| left <= 0.)
        }) {
            continue;
        }
        let pending: Vec<_> = group()
            .filter_map(|(id, row)| {
                let span = duration(&row["window"])?;
                let key = format!("{prefix}{span}");
                (!attempts.contains_key(&key)
                    && follows_clock(previous, bucket(previous, id)?, current, row, span))
                .then_some((id, key))
            })
            .collect();
        let Some((id, _)) = pending.first() else {
            continue;
        };
        let Ok(work) = tempfile::Builder::new()
            .prefix("sessiondock-quota-ping-")
            .tempdir()
        else {
            continue;
        };
        let prepared = tokio::time::timeout(
            Duration::from_secs(20),
            prepare(profile, work.path(), model, account),
        )
        .await;
        let Ok(Ok(mut command)) = prepared else {
            eprintln!("quota auto-start: {source} {id} cannot prepare {model}");
            continue;
        };
        // Persist before invoking the model so shutdown or an ambiguous failure
        // cannot repeat a potentially billed request.
        let attempted_at = now();
        for (_, key) in &pending {
            attempts.insert(key.clone(), attempted_at.clone().into());
        }
        if save_async(path.clone(), Value::Object(attempts.clone()))
            .await
            .is_err()
        {
            eprintln!("quota auto-start: {source} {id} cannot save attempt");
            continue;
        }
        let Ok(mut child) = command.spawn() else {
            for (_, key) in &pending {
                attempts.remove(key);
            }
            if save_async(path.clone(), Value::Object(attempts.clone()))
                .await
                .is_err()
            {
                eprintln!("quota auto-start: {source} {id} cannot clear unlaunched attempt");
            }
            eprintln!("quota auto-start: {source} {id} cannot launch {model}");
            continue;
        };
        sent = true;
        let result = tokio::time::timeout(Duration::from_secs(30), child.wait()).await;
        let outcome = match result {
            Ok(Ok(status)) if status.success() => "completed",
            _ => "failed",
        };
        eprintln!("quota auto-start: {source} {id} {model} {outcome}");
    }
    sent
}

fn profile_env(profile: &CliProfile, key: &str) -> Option<std::ffi::OsString> {
    if profile.env_remove.iter().any(|name| name == key) {
        return None;
    }
    profile
        .env
        .get(key)
        .map(Into::into)
        .or_else(|| std::env::var_os(key))
}

fn home(profile: &CliProfile) -> Option<PathBuf> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    profile_env(profile, key).map(PathBuf::from)
}

fn matches_account(value: &Value, account: &str) -> bool {
    value
        .as_str()
        .is_some_and(|value| value.eq_ignore_ascii_case(account))
}

async fn prepare(
    profile: &CliProfile,
    work: &Path,
    model: &str,
    account: &str,
) -> Result<Command, ()> {
    let mut command = background_cli(profile);
    command.args(&profile.args);
    command
        .current_dir(work)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    match profile.source {
        Source::Codex => {
            let codex_home = profile_env(profile, "CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| home(profile).map(|path| path.join(".codex")))
                .ok_or(())?;
            let auth = read_snapshot(&codex_home.join("auth.json"), "")
                .await
                .ok_or(())?;
            if auth["auth_mode"] != "chatgpt"
                || !matches_account(&auth["tokens"]["account_id"], account)
            {
                return Err(());
            }
            command
                .env_remove("OPENAI_API_KEY")
                .env_remove("CODEX_API_KEY")
                .args([
                    "--ask-for-approval",
                    "never",
                    "exec",
                    "--ephemeral",
                    "--ignore-user-config",
                    "--ignore-rules",
                    "--skip-git-repo-check",
                    "--sandbox",
                    "read-only",
                    "--model",
                    model,
                    "-c",
                    "model_reasoning_effort=\"low\"",
                    "-c",
                    "forced_login_method=\"chatgpt\"",
                    "-c",
                    "cli_auth_credentials_store=\"file\"",
                    "-c",
                    "web_search=\"disabled\"",
                    "--disable",
                    "shell_tool",
                    PROMPT,
                ]);
        }
        Source::Agy => {
            let credential = tokio::fs::read(home(profile).ok_or(())?.join(AGY_AUTH))
                .await
                .map_err(|_| ())?;
            let login: Value = serde_json::from_slice(&credential).map_err(|_| ())?;
            if !matches_account(&login["id_token_email"], account) {
                return Err(());
            }
            let isolated = work.join("home");
            let auth = isolated.join(AGY_AUTH);
            tokio::fs::create_dir_all(auth.parent().ok_or(())?)
                .await
                .map_err(|_| ())?;
            let mut options = tokio::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            options.mode(0o600);
            let mut file = options.open(&auth).await.map_err(|_| ())?;
            file.write_all(&credential).await.map_err(|_| ())?;
            file.flush().await.map_err(|_| ())?;
            drop(file);
            let configure = |command: &mut Command| {
                command
                    .current_dir(work)
                    .env("HOME", &isolated)
                    .env("USERPROFILE", &isolated)
                    .env("APPDATA", isolated.join("roaming"))
                    .env("LOCALAPPDATA", isolated.join("local"))
                    .env("TMPDIR", work)
                    .env("TEMP", work)
                    .env("TMP", work)
                    .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
                    .env("XDG_CONFIG_HOME", isolated.join("config"))
                    .env("XDG_DATA_HOME", isolated.join("data"))
                    .env("XDG_STATE_HOME", isolated.join("state"))
                    .env("XDG_CACHE_HOME", isolated.join("cache"))
                    .env_remove("GOOGLE_API_KEY")
                    .env_remove("GEMINI_API_KEY")
                    .env_remove("AGY_LLM_GATEWAY_API_KEY")
                    .env_remove("AGY_LLM_GATEWAY_URL")
                    .env_remove("AGY_LLM_GATEWAY_MODELS")
                    .stdin(Stdio::null());
            };
            let mut catalog = background_cli(profile);
            catalog.args(&profile.args);
            configure(&mut catalog);
            let output = catalog.arg("models").output().await.map_err(|_| ())?;
            // Agy otherwise falls back to its default when a model disappears.
            if !output.status.success()
                || !String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .any(|line| line.split_once('\t').is_some_and(|(id, _)| id == model))
            {
                return Err(());
            }
            configure(&mut command);
            command.args([
                "--model",
                model,
                "--disable-slash-commands",
                "--settings",
                r#"{"permissions":{"deny":["command(*)","read_file(*)","write_file(*)","read_url(*)","execute_url(*)","mcp(*)"]}}"#,
                "-p",
                PROMPT,
            ]);
        }
        _ => return Err(()),
    }
    Ok(command)
}
