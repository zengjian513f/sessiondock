//! Read-only model catalogs for the new-session picker. Each CLI's own list:
//! Codex keeps a models cache; Grok advertises models at ACP initialize. OpenCode prints its
//! configured providers' models, Claude has no list and takes aliases. Nothing
//! here is a policy: the chosen model is passed to the CLI, which decides.

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use super::{launcher::CliProfile, model::Source};

/// `opencode models` may first start OpenCode's background service.
const OPENCODE_MODELS_TIMEOUT: Duration = Duration::from_secs(15);
/// Agy may fetch its account's available models.
const AGY_MODELS_TIMEOUT: Duration = Duration::from_secs(15);
/// Kiro may fetch its account's available models.
const KIRO_MODELS_TIMEOUT: Duration = Duration::from_secs(15);
/// Agy's documented `--effort` levels; model compatibility stays with the CLI.
const AGY_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// Claude's documented `--effort` levels.
const CLAUDE_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// CodeBuddy's documented `--effort` levels (`codebuddy --help`).
const CODEBUDDY_EFFORTS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];
/// `codebuddy --help` only prints text and needs no account round trip.
const CODEBUDDY_MODELS_TIMEOUT: Duration = Duration::from_secs(15);
/// Claude's `--model` aliases for the latest model of each family.
const CLAUDE_ALIASES: [(&str, &str); 4] = [
    ("fable", "Fable"),
    ("opus", "Opus"),
    ("sonnet", "Sonnet"),
    ("haiku", "Haiku"),
];
/// Display order of effort levels when several models are merged.
const EFFORT_ORDER: [&str; 9] = [
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "auto",
];

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub service_tiers: Vec<ServiceTier>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ServiceTier {
    id: String,
    name: String,
    description: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct Catalog {
    #[serde(default)]
    pub models: Vec<Model>,
    /// Levels offered while the CLI's own default model stays selected.
    #[serde(default)]
    pub efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
}

/// Whether `--effort`/`-c model_reasoning_effort`/`--reasoning-effort` exist.
pub fn supports_effort(source: Source) -> bool {
    matches!(
        source,
        Source::Claude
            | Source::Codex
            | Source::Grok
            | Source::Agy
            | Source::Kiro
            | Source::Codebuddy
            | Source::Droid
            | Source::Omp
    )
}

pub fn catalog(profile: &CliProfile) -> Catalog {
    let mut catalog = match profile.source {
        Source::Claude => claude(profile),
        Source::Codex => codex_profile(profile),
        Source::Grok => grok(profile),
        Source::Opencode => opencode(profile),
        Source::Agy => agy(profile),
        Source::Kiro => kiro(profile),
        Source::Codebuddy => codebuddy(profile),
        Source::Droid => droid(profile),
        Source::Omp => omp(profile),
        Source::Shell => Catalog::default(),
    };
    if catalog.efforts.is_empty() {
        catalog.efforts = merged_efforts(&catalog.models);
    }
    catalog
}

/// A cached catalog older than this is still served, while one background
/// run of the CLI's list command replaces it.
const CACHE_FRESH: Duration = Duration::from_secs(600);

struct Cached {
    at: Instant,
    stale: bool,
    fingerprint: String,
    catalog: Catalog,
    refreshing: bool,
}

type CodexBundledEntry = (String, Option<serde_json::Value>, Option<String>);

/// Catalogs of CLIs whose list command may contact the network (Agy,
/// OpenCode) and take seconds. Persisted under `<SESSIONDOCK_STATE_DIR>/models/`
/// when configured so restarts serve immediately without blocking on probes.
/// An empty result (failure or timeout) never replaces a listed one.
#[derive(Clone, Default)]
pub struct CatalogCache {
    entries: std::sync::Arc<std::sync::Mutex<BTreeMap<String, Cached>>>,
    codex_bundled: std::sync::Arc<std::sync::Mutex<BTreeMap<String, CodexBundledEntry>>>,
    ready: std::sync::Arc<std::sync::Condvar>,
    cache_dir: Option<PathBuf>,
}

fn slow(source: Source) -> bool {
    matches!(
        source,
        Source::Agy
            | Source::Opencode
            | Source::Grok
            | Source::Kiro
            | Source::Codebuddy
            | Source::Droid
            | Source::Omp
    )
}

impl CatalogCache {
    pub fn new(cache_dir: Option<PathBuf>) -> Self {
        Self {
            cache_dir,
            ..Self::default()
        }
    }

    fn disk_path(&self, profile: &CliProfile) -> Option<PathBuf> {
        self.cache_dir
            .as_ref()
            .map(|dir| dir.join(format!("cli-{}.json", profile.source.as_str())))
    }

    fn load_disk_entry(&self, profile: &CliProfile, fingerprint: &str) -> Option<(bool, Catalog)> {
        let path = self.disk_path(profile)?;
        let (updated_at_ms, value) = crate::model_cache::load(&path, fingerprint)?;
        let catalog: Catalog = serde_json::from_value(value).ok()?;
        if catalog.models.is_empty() {
            return None;
        }
        let fresh = crate::model_cache::now_ms().saturating_sub(updated_at_ms)
            < CACHE_FRESH.as_millis() as u64;
        Some((fresh, catalog))
    }

    /// The profile's catalog: cached when present (refreshed in the
    /// background once stale), or forced fresh when `force_refresh` is true.
    pub fn get(&self, profile: &CliProfile, force_refresh: bool) -> Catalog {
        if profile.source == Source::Codex {
            let mut cat = self.codex_cached(profile, force_refresh);
            if cat.efforts.is_empty() {
                cat.efforts = merged_efforts(&cat.models);
            }
            return cat;
        }
        if !slow(profile.source) {
            return catalog(profile);
        }
        if force_refresh {
            return self.refresh(profile);
        }
        let fp = crate::model_cache::profile_fingerprint(profile);
        let disk_seed = {
            let needs_disk = self.entries.lock().ok().is_some_and(|entries| {
                entries.get(&profile.id).is_none_or(|e| e.fingerprint != fp)
            });
            if needs_disk {
                self.load_disk_entry(profile, &fp)
            } else {
                None
            }
        };
        let Ok(mut entries) = self.entries.lock() else {
            return catalog(profile);
        };
        if entries.get(&profile.id).is_none_or(|e| e.fingerprint != fp)
            && let Some((fresh, cat)) = disk_seed
        {
            entries.insert(
                profile.id.clone(),
                Cached {
                    at: Instant::now(),
                    stale: !fresh,
                    fingerprint: fp.clone(),
                    catalog: cat.clone(),
                    refreshing: !fresh,
                },
            );
            drop(entries);
            if !fresh {
                self.spawn_refresh(profile.clone());
            }
            return cat;
        }
        loop {
            if let Some(entry) = entries.get_mut(&profile.id)
                && entry.fingerprint == fp
            {
                // Join startup warming instead of launching a second network
                // request. A previously listed catalog never needs to wait.
                if entry.refreshing && entry.catalog.models.is_empty() {
                    entries = match self.ready.wait(entries) {
                        Ok(entries) => entries,
                        Err(_) => return Catalog::default(),
                    };
                    continue;
                }
                if (entry.stale || entry.at.elapsed() >= CACHE_FRESH) && !entry.refreshing {
                    entry.refreshing = true;
                    self.spawn_refresh(profile.clone());
                }
                return entry.catalog.clone();
            }
            entries.insert(
                profile.id.clone(),
                Cached {
                    at: Instant::now(),
                    stale: false,
                    fingerprint: fp.clone(),
                    catalog: Catalog::default(),
                    refreshing: true,
                },
            );
            drop(entries);
            return self.refresh(profile);
        }
    }

    /// Start a background listing for each slow profile whose catalog is
    /// absent or stale and not already being refreshed, so the first picker
    /// open after start-up reads memory.
    pub fn warm<'a>(&self, profiles: impl IntoIterator<Item = &'a CliProfile>) {
        for profile in profiles.into_iter().filter(|profile| slow(profile.source)) {
            let fp = crate::model_cache::profile_fingerprint(profile);
            let disk_seed = {
                let needs_disk = self.entries.lock().ok().is_some_and(|entries| {
                    entries.get(&profile.id).is_none_or(|e| e.fingerprint != fp)
                });
                if needs_disk {
                    self.load_disk_entry(profile, &fp)
                } else {
                    None
                }
            };
            if let Ok(mut entries) = self.entries.lock() {
                match entries.get_mut(&profile.id) {
                    Some(entry)
                        if entry.fingerprint == fp
                            && (entry.refreshing
                                || (!entry.stale && entry.at.elapsed() < CACHE_FRESH)) =>
                    {
                        continue;
                    }
                    Some(entry) if entry.fingerprint == fp => entry.refreshing = true,
                    _ => {
                        if let Some((fresh, cat)) = disk_seed {
                            entries.insert(
                                profile.id.clone(),
                                Cached {
                                    at: Instant::now(),
                                    stale: !fresh,
                                    fingerprint: fp,
                                    catalog: cat,
                                    refreshing: !fresh,
                                },
                            );
                            if fresh {
                                continue;
                            }
                        } else {
                            entries.insert(
                                profile.id.clone(),
                                Cached {
                                    at: Instant::now(),
                                    stale: false,
                                    fingerprint: fp,
                                    catalog: Catalog::default(),
                                    refreshing: true,
                                },
                            );
                        }
                    }
                }
            }
            self.spawn_refresh(profile.clone());
        }
    }

    fn spawn_refresh(&self, profile: CliProfile) {
        let cache = self.clone();
        std::thread::spawn(move || {
            cache.refresh(&profile);
        });
    }

    fn refresh(&self, profile: &CliProfile) -> Catalog {
        let fp = crate::model_cache::profile_fingerprint(profile);
        let listed = catalog(profile);
        if !listed.models.is_empty()
            && let Some(path) = self.disk_path(profile)
            && let Ok(value) = serde_json::to_value(&listed)
        {
            let _ = crate::model_cache::save(&path, &fp, &value);
        }
        let Ok(mut entries) = self.entries.lock() else {
            return listed;
        };
        let listed = if listed.models.is_empty() {
            entries
                .get(&profile.id)
                .filter(|entry| entry.fingerprint == fp && !entry.catalog.models.is_empty())
                .map(|entry| entry.catalog.clone())
                .unwrap_or(listed)
        } else {
            listed
        };
        entries.insert(
            profile.id.clone(),
            Cached {
                at: Instant::now(),
                stale: false,
                fingerprint: fp,
                catalog: listed.clone(),
                refreshing: false,
            },
        );
        self.ready.notify_all();
        listed
    }

    fn codex_cached(&self, profile: &CliProfile, force_refresh: bool) -> Catalog {
        let home = cli_home(profile, "CODEX_HOME", ".codex");
        let cache = read_json(&home.join("models_cache.json"));
        let mut fp = crate::model_cache::profile_fingerprint(profile);
        if let Some(test_bundled) = profile_env(profile, "SESSIONDOCK_TEST_CODEX_BUNDLED") {
            let meta = std::fs::metadata(&test_bundled)
                .ok()
                .map(|m| {
                    let ns = m
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_nanos())
                        .unwrap_or(0);
                    format!("{}:{ns}", m.len())
                })
                .unwrap_or_else(|| "missing".into());
            fp.push('|');
            fp.push_str(&meta);
        }
        let cached_pair = (!force_refresh)
            .then(|| {
                self.codex_bundled
                    .lock()
                    .ok()?
                    .get(&profile.id)
                    .filter(|(saved_fp, _, _)| saved_fp == &fp)
                    .map(|(_, b, v)| (b.clone(), v.clone()))
            })
            .flatten();
        let (bundled, version) = if let Some(pair) = cached_pair {
            pair
        } else {
            let bundled = run_bounded(
                profile,
                &home,
                &["debug", "models", "--bundled"],
                Duration::from_secs(3),
            )
            .and_then(|output| serde_json::from_str::<serde_json::Value>(&output).ok())
            .filter(|value| value.get("models").is_some_and(serde_json::Value::is_array));
            let version = bundled
                .as_ref()
                .and_then(|_| run_bounded(profile, &home, &["--version"], Duration::from_secs(3)))
                .and_then(|value| value.split_whitespace().nth(1).map(str::to_owned));
            if let Ok(mut map) = self.codex_bundled.lock() {
                map.insert(profile.id.clone(), (fp, bundled.clone(), version.clone()));
            }
            (bundled, version)
        };
        let selected = if let Some(bundled) = bundled {
            if version.is_some()
                && cache
                    .as_ref()
                    .and_then(|value| value.get("client_version"))
                    .and_then(serde_json::Value::as_str)
                    == version.as_deref()
            {
                cache
            } else {
                Some(bundled)
            }
        } else {
            cache
        };
        codex_catalog(&home, selected)
    }
}

/// The CLI's home as its child process would see it: the profile's
/// environment over the service's, then the conventional directory.
pub(super) fn cli_home(profile: &CliProfile, variable: &str, fallback: &str) -> PathBuf {
    let removed = |name: &str| profile.env_remove.iter().any(|removed| removed == name);
    let value = |name: &str| {
        profile
            .env
            .get(name)
            .map(PathBuf::from)
            .or_else(|| {
                (!removed(name))
                    .then(|| std::env::var_os(name))
                    .flatten()
                    .map(PathBuf::from)
            })
            .filter(|path| !path.as_os_str().is_empty())
    };
    value(variable).unwrap_or_else(|| {
        value("HOME")
            .or_else(|| value("USERPROFILE"))
            .unwrap_or_default()
            .join(fallback)
    })
}

fn profile_env(profile: &CliProfile, key: &str) -> Option<String> {
    profile
        .env
        .get(key)
        .cloned()
        .or_else(|| {
            (!profile.env_remove.iter().any(|removed| removed == key))
                .then(|| std::env::var(key).ok())
                .flatten()
        })
        .filter(|value| !value.is_empty())
}

fn claude(profile: &CliProfile) -> Catalog {
    let efforts: Vec<String> = CLAUDE_EFFORTS.iter().map(|&e| e.to_owned()).collect();
    let settings =
        read_json(&cli_home(profile, "CLAUDE_CONFIG_DIR", ".claude").join("settings.json"));
    let default_model = profile_env(profile, "ANTHROPIC_MODEL")
        .or_else(|| settings.as_ref().and_then(|value| text(value, "model")))
        .or_else(|| profile_env(profile, "ANTHROPIC_DEFAULT_MODEL"))
        .filter(|model| {
            !matches!(model.as_str(), "default" | "inherit" | "opusplan")
                && !model.chars().any(char::is_whitespace)
        });
    let configured_effort =
        profile_env(profile, "CLAUDE_CODE_EFFORT_LEVEL").filter(|effort| efforts.contains(effort));
    let effort_for = |id: &str| {
        configured_effort.clone().or_else(|| {
            settings
                .as_ref()
                .and_then(|settings| settings.get("modelSettings"))
                .and_then(|models| models.get(id))
                .and_then(|model| text(model, "effortLevel"))
                .filter(|effort| efforts.contains(effort))
        })
    };
    let mut models: Vec<Model> = CLAUDE_ALIASES
        .iter()
        .map(|&(id, name)| Model {
            id: id.to_owned(),
            name: name.to_owned(),
            efforts: efforts.clone(),
            default_effort: effort_for(id),
            service_tiers: Vec::new(),
        })
        .collect();
    if let Some(id) = default_model
        .as_ref()
        .filter(|id| !models.iter().any(|model| &model.id == *id))
    {
        models.push(Model {
            id: id.clone(),
            name: id.clone(),
            efforts: efforts.clone(),
            default_effort: effort_for(id),
            service_tiers: Vec::new(),
        });
    }
    Catalog {
        models,
        efforts,
        default_model,
    }
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}
fn text(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// A cache written by another installed CLI version is not its model catalog.
/// Newer CLIs can expose their bundled catalog without network access or writes
/// to the CLI home. Older CLIs retain the read-only cache fallback.
fn codex_profile(profile: &CliProfile) -> Catalog {
    let home = cli_home(profile, "CODEX_HOME", ".codex");
    let cache = read_json(&home.join("models_cache.json"));
    let bundled = run_bounded(
        profile,
        &home,
        &["debug", "models", "--bundled"],
        Duration::from_secs(3),
    )
    .and_then(|output| serde_json::from_str::<serde_json::Value>(&output).ok())
    .filter(|value| value.get("models").is_some_and(serde_json::Value::is_array));
    let catalog = if let Some(bundled) = bundled {
        let version = run_bounded(profile, &home, &["--version"], Duration::from_secs(3));
        let version = version
            .as_deref()
            .and_then(|value| value.split_whitespace().nth(1));
        if version.is_some()
            && cache
                .as_ref()
                .and_then(|value| value.get("client_version"))
                .and_then(serde_json::Value::as_str)
                == version
        {
            cache
        } else {
            Some(bundled)
        }
    } else {
        cache
    };
    codex_catalog(&home, catalog)
}

/// `$CODEX_HOME/models_cache.json`: listed models only, with their
/// reasoning levels; the default model is `config.toml`'s top-level `model`.
fn codex_catalog(home: &Path, catalog: Option<serde_json::Value>) -> Catalog {
    let config = std::fs::read_to_string(home.join("config.toml")).unwrap_or_default();
    let default_model = toml_top_level_string(&config, "model");
    // An omitted launch effort inherits the user's configuration, even when
    // the picker explicitly selects a different model. The cache only supplies
    // the fallback; treating it as the effective default mislabels the launch.
    let configured_effort = toml_top_level_string(&config, "model_reasoning_effort");
    let models = catalog
        .and_then(|cache| cache.get("models")?.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter(|model| text(model, "visibility").is_none_or(|v| v == "list"))
        .filter_map(|model| {
            let id = text(model, "slug")?;
            Some(Model {
                name: text(model, "display_name").unwrap_or_else(|| id.clone()),
                efforts: model
                    .get("supported_reasoning_levels")
                    .and_then(serde_json::Value::as_array)
                    .map(|levels| {
                        levels
                            .iter()
                            .filter_map(|level| text(level, "effort"))
                            .collect()
                    })
                    .unwrap_or_default(),
                default_effort: configured_effort
                    .clone()
                    .or_else(|| text(model, "default_reasoning_level")),
                service_tiers: model["service_tiers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|tier| {
                        Some(ServiceTier {
                            id: text(tier, "id")?,
                            name: text(tier, "name")?,
                            description: text(tier, "description").unwrap_or_default(),
                        })
                    })
                    .collect(),
                id,
            })
        })
        .collect();
    Catalog {
        models,
        efforts: Vec::new(),
        default_model,
    }
}

/// A top-level `key = "value"` of a TOML file, before any table header.
fn toml_top_level_string(config: &str, key: &str) -> Option<String> {
    for line in config.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            return None;
        }
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        if name.trim() != key {
            continue;
        }
        let value = value.trim();
        let quote = value.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        let rest = &value[1..];
        return rest
            .find(quote)
            .map(|end| rest[..end].to_owned())
            .filter(|value| !value.is_empty());
    }
    None
}

/// The installed Grok's ACP initialize modelState is authoritative. This probe
/// never creates/loads a session or sends a prompt, and never joins a leader.
fn grok(profile: &CliProfile) -> Catalog {
    let Some(state) = grok_model_state(profile) else {
        return Catalog::default();
    };
    let models = state["availableModels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|info| {
            let id = text(info, "modelId")?;
            let meta = &info["_meta"];
            let levels = meta["reasoningEfforts"].as_array();
            let supports = meta["supportsReasoningEffort"].as_bool() != Some(false);
            let mut efforts: Vec<String> = levels
                .into_iter()
                .flatten()
                .filter_map(|level| text(level, "value").or_else(|| text(level, "id")))
                .filter(|_| supports)
                .collect();
            efforts.sort_by_key(|effort| effort_rank(effort));
            let default_effort = levels
                .into_iter()
                .flatten()
                .find(|level| level["default"] == true)
                .and_then(|level| text(level, "value").or_else(|| text(level, "id")))
                .filter(|_| supports);
            Some(Model {
                name: text(info, "name").unwrap_or_else(|| id.clone()),
                id,
                efforts,
                default_effort,
                service_tiers: Vec::new(),
            })
        })
        .collect();
    Catalog {
        models,
        efforts: Vec::new(),
        default_model: text(&state, "currentModelId"),
    }
}

fn grok_model_state(profile: &CliProfile) -> Option<serde_json::Value> {
    let mut command = crate::sdk_common::host::command(profile);
    command.args(["agent", "--no-leader", "stdio"]);
    let root = crate::sdk_common::host::state_dir(None).join("sdkhost");
    crate::sdk_common::private_dir(&root).ok()?;
    let key = format!("grok-models-{}", crate::sdk_common::uuid_v4().ok()?);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    runtime.block_on(async {
        let mut spec = sdkhost_client::LaunchSpec::from_command(&command);
        spec.lifetime_ms = Some(15_000);
        let client = sdkhost_client::Client::launch_spec(&root, &key, spec).await.ok()?;
        // Without a native models cache (a fresh GROK_HOME), initialize lists
        // only the configured model and the full catalog follows shortly in
        // `_x.ai/models/update`. Keep the initialize state as the fallback.
        let mut initial = None;
        let outcome = tokio::time::timeout(Duration::from_secs(15), async {
            let mut bytes = serde_json::to_vec(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize",
                "params":{"protocolVersion":1,"clientInfo":{"name":"sessiondock-models","version":env!("CARGO_PKG_VERSION")},"clientCapabilities":{}}})).ok()?;
            bytes.push(b'\n');
            if client.write("initialize", &bytes).await.ok()?.state != "written" { return None; }
            let mut offset = 0; let mut buffer = Vec::new();
            let mut update: Option<serde_json::Value> = None;
            let mut deadline = None;
            loop {
                let read = client.read(sdkhost_client::Stream::Stdout, offset);
                let chunk = match deadline {
                    Some(at) => match tokio::time::timeout_at(at, read).await {
                        Ok(chunk) => chunk.ok()?,
                        Err(_) => return None,
                    },
                    None => read.await.ok()?,
                };
                offset = chunk.next_offset; buffer.extend(chunk.bytes);
                while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
                    let line: Vec<_> = buffer.drain(..=end).collect();
                    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&line) else { continue };
                    if value["id"] == 1 {
                        let state = value["result"]["_meta"]["modelState"].clone();
                        let count = state["availableModels"].as_array()?.len();
                        if count > 1 { return Some(state); }
                        if update.is_some() { return update; }
                        initial = Some(state);
                        deadline = Some(tokio::time::Instant::now() + Duration::from_secs(5));
                    } else if value["method"] == "_x.ai/models/update"
                        && value["params"]["availableModels"].as_array().is_some_and(|rows| rows.len() > 1) {
                        if initial.is_some() { return Some(value["params"].clone()); }
                        update = Some(value["params"].clone());
                    }
                }
                if chunk.eof { return None; }
            }
        }).await.ok().flatten();
        let outcome = outcome.or(initial);
        let _ = client.signal(9).await;
        let _ = client.wait().await;
        let _ = client.remove().await;
        outcome
    })
}

/// `agy models`: one `id\tdisplay name` per line on stdout, with progress
/// on stderr. It reports no default model or per-model effort metadata.
/// Agy lists each reasoning variant as its own model (`…-high`); such a row
/// already fixes the effort, so it offers no separate `--effort` choice.
fn agy(profile: &CliProfile) -> Catalog {
    let cwd = cli_home(profile, "HOME", "");
    let output = run_bounded(profile, &cwd, &["models"], AGY_MODELS_TIMEOUT).unwrap_or_default();
    agy_lines(&output)
}

pub(crate) fn agy_lines(output: &str) -> Catalog {
    let efforts: Vec<String> = AGY_EFFORTS
        .iter()
        .map(|effort| (*effort).to_owned())
        .collect();
    let models = output
        .lines()
        .filter_map(|line| {
            let (id, name) = line.split_once('\t')?;
            let id = id.trim();
            if id.is_empty() {
                return None;
            }
            let name = name.trim();
            let variant = agy_variant(id);
            Some(Model {
                id: id.to_owned(),
                name: if name.is_empty() { id } else { name }.to_owned(),
                efforts: if variant { Vec::new() } else { efforts.clone() },
                default_effort: None,
                service_tiers: Vec::new(),
            })
        })
        .collect();
    Catalog {
        models,
        efforts,
        default_model: None,
    }
}

pub(crate) fn agy_variant(id: &str) -> bool {
    id.strip_suffix("-thinking")
        .unwrap_or(id)
        .rsplit_once('-')
        .is_some_and(|(_, suffix)| EFFORT_ORDER.contains(&suffix))
}

/// CodeBuddy has no model list command. The installed CLI documents its
/// accepted `--model` ids in `--help` ("Currently supported: (a, b, ...)"), so
/// that text is the catalog; the SDK bridge reports the account's own list.
fn codebuddy(profile: &CliProfile) -> Catalog {
    let cwd = cli_home(profile, "HOME", "");
    let output =
        run_bounded(profile, &cwd, &["--help"], CODEBUDDY_MODELS_TIMEOUT).unwrap_or_default();
    codebuddy_help(&output)
}

pub(crate) fn codebuddy_help(output: &str) -> Catalog {
    let efforts: Vec<String> = CODEBUDDY_EFFORTS
        .iter()
        .map(|effort| (*effort).to_owned())
        .collect();
    let flat = output.split_whitespace().collect::<Vec<_>>().join(" ");
    let models = flat
        .split_once("Currently supported:")
        .and_then(|(_, rest)| rest.trim_start().strip_prefix('('))
        .and_then(|rest| rest.split_once(')'))
        .map(|(list, _)| {
            list.split(',')
                .map(str::trim)
                .filter(|id| !id.is_empty() && !id.chars().any(char::is_whitespace))
                .map(|id| Model {
                    id: id.to_owned(),
                    name: id.to_owned(),
                    efforts: efforts.clone(),
                    default_effort: None,
                    service_tiers: Vec::new(),
                })
                .collect()
        })
        .unwrap_or_default();
    Catalog {
        models,
        efforts,
        default_model: None,
    }
}

/// The installed Droid advertises its exact model IDs and per-model reasoning
/// levels in exec help; this performs no initialization or inference.
fn droid(profile: &CliProfile) -> Catalog {
    let cwd = cli_home(profile, "HOME", "");
    let output = run_bounded(profile, &cwd, &["exec", "--help"], Duration::from_secs(15))
        .unwrap_or_default();
    let mut catalog = Catalog::default();
    let Some((_, models)) = output.split_once("Available Models:") else {
        return catalog;
    };
    let Some((models, details)) = models.split_once("Model details:") else {
        return catalog;
    };
    for line in models
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let Some((id, label)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let label = label.trim();
        let name = label.strip_suffix(" (default)").unwrap_or(label);
        if name != label {
            catalog.default_model = Some(id.into());
        }
        let prefix = format!("- {name}: supports reasoning:");
        let detail = details
            .lines()
            .map(str::trim)
            .find(|line| line.starts_with(&prefix));
        let efforts = detail
            .and_then(|line| line.split_once("supported: ["))
            .and_then(|(_, rest)| rest.split_once(']'))
            .map(|(levels, _)| {
                levels
                    .split(',')
                    .map(str::trim)
                    .filter(|level| !level.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let default_effort = detail
            .and_then(|line| line.split_once("; default: "))
            .map(|(_, value)| value.trim().to_owned());
        catalog.models.push(Model {
            id: id.into(),
            name: name.into(),
            efforts,
            default_effort,
            service_tiers: Vec::new(),
        });
    }
    catalog
}

/// Parse `omp models --json` and optional `config.yml` `modelRoles.default`.
pub(crate) fn omp(profile: &CliProfile) -> Catalog {
    let cwd = cli_home(profile, "HOME", "");
    let output = run_bounded(profile, &cwd, &["models", "--json"], Duration::from_secs(20))
        .unwrap_or_default();
    let mut catalog = parse_omp_models_json(&output);
    if catalog.default_model.is_none() {
        let agent_dir = cli_home(profile, "PI_CODING_AGENT_DIR", ".omp/agent");
        if let Ok(text) = std::fs::read_to_string(agent_dir.join("config.yml")) {
            catalog.default_model = parse_omp_default_model(&text);
        }
    }
    catalog
}

pub(crate) fn parse_omp_models_json(output: &str) -> Catalog {
    let mut catalog = Catalog::default();
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(output.trim()) else {
        return catalog;
    };
    let Some(items) = parsed["models"].as_array() else {
        return catalog;
    };
    for item in items {
        if let Some(kind) = item["kind"].as_str()
            && kind != "chat"
        {
            continue;
        }
        let selector = item["selector"].as_str().filter(|s| !s.is_empty());
        let id = selector.map(str::to_owned).or_else(|| {
            let id = item["id"].as_str().filter(|s| !s.is_empty())?;
            let provider = item["provider"].as_str().filter(|s| !s.is_empty());
            Some(match provider {
                Some(p) => format!("{p}/{id}"),
                None => id.to_owned(),
            })
        });
        let Some(id) = id else { continue };
        let name = item["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(&id)
            .to_owned();
        let mut efforts: Vec<String> = Vec::new();
        if let Some(arr) = item["thinking"].as_array() {
            for level in arr {
                if let Some(s) = level.as_str().filter(|s| !s.is_empty()) {
                    efforts.push(s.to_owned());
                }
            }
        } else if let Some(arr) = item["thinking"]["efforts"].as_array() {
            for level in arr {
                if let Some(s) = level.as_str().filter(|s| !s.is_empty()) {
                    efforts.push(s.to_owned());
                }
            }
        }
        let default_effort = item["thinking"]["defaultLevel"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let label = if let Some(provider) = item["provider"].as_str().filter(|s| !s.is_empty()) {
            format!("{name} ({provider})")
        } else {
            name
        };
        catalog.models.push(Model {
            id,
            name: label,
            efforts,
            default_effort,
            service_tiers: Vec::new(),
        });
    }
    catalog
}

fn parse_omp_default_model(config_yml: &str) -> Option<String> {
    let mut in_roles = false;
    for line in config_yml.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !line.starts_with(' ') && !line.starts_with('\t') {
            in_roles = trimmed == "modelRoles:";
            continue;
        }
        if in_roles && let Some(rest) = trimmed.strip_prefix("default:") {
            let value = rest.trim().trim_matches(['"', '\'']);
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

/// `kiro-cli chat --list-models -f json`: JSON model catalog (`models` +
/// `default_model`). Only native advertised effort choices are exposed.
fn kiro(profile: &CliProfile) -> Catalog {
    kiro_json(&kiro_model_output(profile))
}

fn kiro_model_output(profile: &CliProfile) -> String {
    let cwd = cli_home(profile, "HOME", "");
    let args: &[&str] = if profile.args.iter().any(|arg| arg == "chat") {
        &["--list-models", "-f", "json"]
    } else {
        &["chat", "--list-models", "-f", "json"]
    };
    run_bounded(profile, &cwd, args, KIRO_MODELS_TIMEOUT).unwrap_or_default()
}

fn kiro_model_data(output: &str) -> Option<serde_json::Value> {
    let trimmed = output.trim();
    serde_json::from_str(trimmed).ok().or_else(|| {
        let start = trimmed.find(['{', '['])?;
        serde_json::from_str(&trimmed[start..]).ok()
    })
}

fn kiro_model_rows(value: &serde_json::Value) -> Option<&Vec<serde_json::Value>> {
    value
        .get("models")
        .or_else(|| value.get("availableModels"))
        .and_then(serde_json::Value::as_array)
        .or_else(|| value.as_array())
}

pub(crate) fn kiro_model_levels(row: &serde_json::Value) -> Option<&[serde_json::Value]> {
    if row["hasEffort"] == false || row["_meta"]["kiro"]["hasEffort"] == false {
        return Some(&[]);
    }
    row["efforts"]
        .as_array()
        .or_else(|| row["supportedEfforts"].as_array())
        .or_else(|| row["supportedReasoningEfforts"].as_array())
        .or_else(|| row["_meta"]["kiro"]["effortLevels"].as_array())
        .map(Vec::as_slice)
}

pub(crate) fn kiro_level_id(level: &serde_json::Value) -> Option<&str> {
    level
        .as_str()
        .or_else(|| level["value"].as_str())
        .or_else(|| level["id"].as_str())
        .or_else(|| level["reasoningEffort"].as_str())
}

pub(crate) fn query_kiro_levels(profile: &CliProfile, model: &str) -> Option<Vec<String>> {
    let data = kiro_model_data(&kiro_model_output(profile))?;
    let row = kiro_model_rows(&data)?.iter().find(|row| {
        row["model_id"]
            .as_str()
            .or(row["id"].as_str())
            .or(row["modelId"].as_str())
            == Some(model)
    })?;
    Some(
        kiro_model_levels(row)?
            .iter()
            .filter_map(kiro_level_id)
            .map(str::to_owned)
            .collect(),
    )
}

pub(crate) fn kiro_json(output: &str) -> Catalog {
    let Some(value) = kiro_model_data(output) else {
        return Catalog::default();
    };
    let list = kiro_model_rows(&value);
    let mut seen = std::collections::BTreeSet::new();
    let models: Vec<Model> = list
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = text(item, "model_id")
                .or_else(|| text(item, "id"))
                .or_else(|| text(item, "modelId"))?;
            if !valid_choice(&id) || !seen.insert(id.clone()) {
                return None;
            }
            let name = text(item, "model_name")
                .or_else(|| text(item, "name"))
                .or_else(|| text(item, "display_name"))
                .unwrap_or_else(|| id.clone());
            let model_efforts: Vec<String> = kiro_model_levels(item)
                .unwrap_or_default()
                .iter()
                .filter_map(kiro_level_id)
                .filter(|e| valid_choice(e))
                .map(str::to_owned)
                .collect();
            let default_effort = text(item, "default_effort")
                .or_else(|| text(item, "defaultEffort"))
                .filter(|e| model_efforts.contains(e));
            Some(Model {
                id,
                name,
                efforts: model_efforts,
                default_effort,
                service_tiers: Vec::new(),
            })
        })
        .collect();
    let default_model = text(&value, "default_model")
        .or_else(|| text(&value, "defaultModel"))
        .or_else(|| text(&value, "currentModelId"))
        .filter(|m| valid_choice(m));
    let efforts = models
        .iter()
        .flat_map(|model| model.efforts.iter().cloned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    Catalog {
        models,
        efforts,
        default_model,
    }
}

/// `opencode models`: one `provider/model` per line. OpenCode selects a
/// reasoning variant per model, so no effort is offered.
fn opencode(profile: &CliProfile) -> Catalog {
    let cwd = cli_home(profile, "HOME", "");
    let output =
        run_bounded(profile, &cwd, &["models"], OPENCODE_MODELS_TIMEOUT).unwrap_or_default();
    Catalog {
        models: opencode_lines(&output),
        efforts: Vec::new(),
        default_model: None,
    }
}

pub(super) fn opencode_lines(output: &str) -> Vec<Model> {
    let mut seen = std::collections::BTreeSet::new();
    output
        .lines()
        .map(str::trim)
        .filter(|line| {
            line.split_once('/')
                .is_some_and(|(provider, model)| !provider.is_empty() && !model.is_empty())
                && !line.contains(char::is_whitespace)
        })
        .filter(|line| seen.insert(line.to_string()))
        .map(|line| Model {
            id: line.to_owned(),
            name: line.to_owned(),
            efforts: Vec::new(),
            default_effort: None,
            service_tiers: Vec::new(),
        })
        .collect()
}

fn effort_rank(effort: &str) -> usize {
    EFFORT_ORDER
        .iter()
        .position(|known| *known == effort)
        .unwrap_or(EFFORT_ORDER.len())
}

fn merged_efforts(models: &[Model]) -> Vec<String> {
    let mut merged: BTreeMap<(usize, String), ()> = BTreeMap::new();
    for effort in models.iter().flat_map(|model| &model.efforts) {
        merged.insert((effort_rank(effort), effort.clone()), ());
    }
    merged.into_keys().map(|(_, effort)| effort).collect()
}

/// The profile's executable with its fixed arguments and environment,
/// stdout collected while it runs, killed at the deadline.
fn run_bounded(
    profile: &CliProfile,
    cwd: &Path,
    args: &[&str],
    timeout: Duration,
) -> Option<String> {
    let mut command = crate::sdk_common::host::command(profile);
    #[cfg(windows)]
    if profile.source == Source::Agy {
        // Agy's background updater starts its own visible console for --version.
        command.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    }
    command.args(args);
    if cwd.is_dir() {
        command.current_dir(cwd);
    }
    let root = crate::sdk_common::host::state_dir(None);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    let output = runtime
        .block_on(crate::sdk_common::host::query(
            &root,
            "models",
            &command,
            timeout,
            tokio_util::sync::CancellationToken::new(),
        ))
        .ok()?;
    if matches!(profile.source, Source::Agy | Source::Kiro) && !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// A model or effort the CLI receives as one argument value: nonempty,
/// printable, no whitespace, and never read as an option.
pub fn valid_choice(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 200
        && !text.starts_with('-')
        && !text.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Verified native session model restored via JSON session settings on Agy
/// resume (may be a human-readable catalog label such as `Gemini 4 Carbon (High)`
/// or a model ID).
pub fn valid_resume_model(text: &str) -> bool {
    let trimmed = text.trim();
    !trimmed.is_empty()
        && trimmed == text
        && text.len() <= 200
        && !text.chars().any(char::is_control)
}
