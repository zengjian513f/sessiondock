//! Generate optional conversation highlighting from trusted, embedded grammars.
//! Source text and path hints are JS function arguments, never module names or scripts.
mod chunks;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use rquickjs::{Context, Function, Module, Object, Runtime};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Code,
    Command,
    Tool,
    Stream,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Command => "command",
            Self::Tool => "tool",
            Self::Stream => "stream",
        }
    }

    fn pure_tag(self) -> Option<u8> {
        match self {
            Self::Code => Some(0),
            Self::Command => Some(1),
            Self::Tool => Some(2),
            Self::Stream => None,
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Block {
    kind: Kind,
    source: String,
    #[serde(default)]
    language: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    chunked: bool,
    #[serde(default)]
    continuation: String,
    #[serde(default)]
    command: String,
    #[serde(default, rename = "final")]
    finished: bool,
}

#[derive(Clone, Serialize)]
pub(crate) struct Highlight {
    #[serde(skip_serializing_if = "Option::is_none")]
    html: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    chunks: Option<Vec<chunks::Chunk>>,
    language: String,
    detected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    languages: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ranges: Option<Vec<(usize, usize, String)>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    continuation: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    reset: bool,
}

type PureKey = (u8, bool, String, String, String, String);

const CACHE_MAX_ENTRIES: usize = 8_192;
const CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;
const CACHE_MAX_ENTRY_BYTES: usize = 256 * 1024;

struct CacheEntry {
    order: u64,
    bytes: usize,
    value: Option<Highlight>,
}

#[derive(Default)]
struct PureCache {
    next_order: u64,
    total_bytes: usize,
    entries: HashMap<Arc<PureKey>, CacheEntry>,
    lru: BTreeMap<u64, Arc<PureKey>>,
}

fn pure_entry_bytes(key: &PureKey, value: Option<&Highlight>) -> usize {
    let key_bytes = key.2.len() + key.3.len() + key.4.len() + key.5.len();
    let val_bytes = value.map_or(0, |h| {
        h.html.as_ref().map_or(0, String::len)
            + h.chunks
                .as_ref()
                .map_or(0, |cs| cs.iter().map(|c| c.html.len()).sum::<usize>())
            + h.language.len()
            + h.languages
                .as_ref()
                .map_or(0, |ls| ls.iter().map(String::len).sum::<usize>())
            + h.ranges.as_ref().map_or(0, |rs| {
                rs.iter().map(|(_, _, s)| s.len() + 24).sum::<usize>()
            })
            + h.continuation.as_ref().map_or(0, String::len)
    });
    key_bytes.saturating_add(val_bytes)
}

impl PureCache {
    fn get(&mut self, key: &PureKey) -> Option<Option<Highlight>> {
        let entry = self.entries.get_mut(key)?;
        let key_arc = self.lru.remove(&entry.order)?;
        self.next_order += 1;
        entry.order = self.next_order;
        self.lru.insert(entry.order, key_arc);
        Some(entry.value.clone())
    }

    fn insert(&mut self, key: PureKey, value: Option<Highlight>) {
        let bytes = pure_entry_bytes(&key, value.as_ref());
        if bytes > CACHE_MAX_ENTRY_BYTES || bytes > CACHE_MAX_BYTES {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.lru.remove(&old.order);
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }
        while self.entries.len() >= CACHE_MAX_ENTRIES
            || self.total_bytes.saturating_add(bytes) > CACHE_MAX_BYTES
        {
            let Some((_, oldest_key)) = self.lru.pop_first() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest_key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
        self.next_order += 1;
        let order = self.next_order;
        let key_arc = Arc::new(key);
        self.lru.insert(order, key_arc.clone());
        self.entries.insert(
            key_arc,
            CacheEntry {
                order,
                bytes,
                value,
            },
        );
        self.total_bytes = self.total_bytes.saturating_add(bytes);
    }
}

fn engine() -> rquickjs::Result<Context> {
    let runtime = Runtime::new()?;
    let context = Context::full(&runtime)?;
    context.with(|ctx| -> rquickjs::Result<()> {
        macro_rules! register {
            ($path:literal) => {
                Module::declare(ctx.clone(), $path, include_str!($path))?;
            };
        }
        register!("vendor/highlight/core.min.js");
        register!("vendor/highlight/languages/bash.min.js");
        register!("vendor/highlight/languages/css.min.js");
        register!("vendor/highlight/languages/diff.min.js");
        register!("vendor/highlight/languages/javascript.min.js");
        register!("vendor/highlight/languages/json.min.js");
        register!("vendor/highlight/languages/markdown.min.js");
        register!("vendor/highlight/languages/python.min.js");
        register!("vendor/highlight/languages/sql.min.js");
        register!("vendor/highlight/languages/typescript.min.js");
        register!("vendor/highlight/languages/xml.min.js");
        register!("vendor/highlight/languages/yaml.min.js");
        let module = Module::declare(ctx.clone(), "render.js", include_str!("render.js"))?;
        let (module, ready) = module.eval()?;
        ready.finish::<()>()?;
        ctx.globals()
            .set("renderBlock", module.get::<_, Function>("renderBlock")?)
    })?;
    Ok(context)
}

fn decode_highlight(value: Object<'_>, chunked: bool) -> rquickjs::Result<Highlight> {
    let html: Option<String> = value.get("html")?;
    let chunks = html.as_deref().filter(|_| chunked).and_then(chunks::split);
    Ok(Highlight {
        html: if chunks.is_none() { html } else { None },
        chunks,
        language: value
            .get::<_, Option<String>>("language")?
            .unwrap_or_default(),
        detected: value
            .get::<_, Option<bool>>("detected")?
            .unwrap_or_default(),
        languages: value.get("languages")?,
        ranges: value
            .get::<_, Option<Vec<rquickjs::Array>>>("ranges")?
            .map(|rows| {
                rows.into_iter()
                    .map(|r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .collect::<rquickjs::Result<Vec<_>>>()
            })
            .transpose()?,
        continuation: value.get("continuation")?,
        reset: value.get::<_, Option<bool>>("reset")?.unwrap_or(false),
    })
}

struct InterruptControl {
    base: Instant,
    deadline_ns: AtomicU64,
    polls: AtomicU64,
    fired: AtomicBool,
    cancel: CancellationToken,
}

impl InterruptControl {
    fn new(cancel: CancellationToken) -> Arc<Self> {
        Arc::new(Self {
            base: Instant::now(),
            deadline_ns: AtomicU64::new(u64::MAX),
            polls: AtomicU64::new(1),
            fired: AtomicBool::new(false),
            cancel,
        })
    }

    fn now_ns(&self) -> u64 {
        self.base.elapsed().as_nanos().min(u128::from(u64::MAX - 1)) as u64
    }

    fn arm_for_source(&self, source_len: usize) {
        // Cancel abandoned requests and give larger blocks time to finish without
        // letting a stuck grammar monopolize a renderer indefinitely.
        let budget = Duration::from_secs(5 + source_len as u64 / 32_768);
        let budget_ns = budget.as_nanos().min(u128::from(u64::MAX - 1)) as u64;
        self.fired.store(false, Ordering::Relaxed);
        self.polls.store(1, Ordering::Relaxed);
        self.deadline_ns
            .store(self.now_ns().saturating_add(budget_ns), Ordering::Relaxed);
    }

    fn install(self: &Arc<Self>, context: &Context) {
        let state = self.clone();
        context
            .runtime()
            .set_interrupt_handler(Some(Box::new(move || {
                if state.cancel.is_cancelled() {
                    state.fired.store(true, Ordering::Relaxed);
                    return true;
                }
                let step = state.polls.fetch_add(1, Ordering::Relaxed);
                if step & 63 == 0 && state.now_ns() >= state.deadline_ns.load(Ordering::Relaxed) {
                    state.fired.store(true, Ordering::Relaxed);
                    return true;
                }
                false
            })));
    }
}

struct EngineLease<'a> {
    pool: &'a Mutex<Vec<Context>>,
    context: Option<Context>,
}

impl<'a> EngineLease<'a> {
    fn checkout(pool: &'a Mutex<Vec<Context>>) -> Result<Self, String> {
        let cached = pool.lock().unwrap_or_else(|err| err.into_inner()).pop();
        let context = match cached {
            Some(context) => context,
            None => engine().map_err(|err| format!("initialize syntax grammars: {err}"))?,
        };
        Ok(Self {
            pool,
            context: Some(context),
        })
    }

    fn get(&self) -> &Context {
        self.context.as_ref().expect("active syntax engine")
    }
}

impl Drop for EngineLease<'_> {
    fn drop(&mut self) {
        if let Some(context) = self.context.take() {
            context.runtime().set_interrupt_handler(None);
            self.pool
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .push(context);
        }
    }
}

fn pure_kind_str(tag: u8) -> &'static str {
    match tag {
        0 => "code",
        1 => "command",
        _ => "tool",
    }
}

struct RenderedJob {
    value: Option<Highlight>,
    cacheable: bool,
}

fn render_pure_jobs(
    context: &Context,
    jobs: &[PureKey],
    next_index: &AtomicUsize,
    outcomes: &[Mutex<Option<RenderedJob>>],
    cancel: &CancellationToken,
) {
    let interrupt = InterruptControl::new(cancel.clone());
    interrupt.install(context);
    let _ = context.with(|ctx| -> rquickjs::Result<()> {
        let function: Function = ctx.globals().get("renderBlock")?;
        let empty_options = Object::new(ctx.clone())?;
        empty_options.set("command", "")?;
        empty_options.set("checkpoint", "")?;
        empty_options.set("key", "")?;
        empty_options.set("final", false)?;
        loop {
            if cancel.is_cancelled() {
                break;
            }
            let index = next_index.fetch_add(1, Ordering::Relaxed);
            let Some(key) = jobs.get(index) else {
                break;
            };
            let (tag, chunked, language, path, command, source) = key;
            interrupt.arm_for_source(source.len());
            let options = if command.is_empty() {
                empty_options.clone()
            } else {
                let opts = Object::new(ctx.clone())?;
                opts.set("command", command.as_str())?;
                opts.set("checkpoint", "")?;
                opts.set("key", "")?;
                opts.set("final", false)?;
                opts
            };
            let called: rquickjs::Result<Option<Highlight>> = function
                .call((
                    pure_kind_str(*tag),
                    source.as_str(),
                    language.as_str(),
                    path.as_str(),
                    options,
                ))
                .and_then(|object: Option<Object>| {
                    object
                        .map(|value| decode_highlight(value, *chunked))
                        .transpose()
                });
            let cacheable = called.is_ok() && !interrupt.fired.load(Ordering::Relaxed);
            let value = called.ok().flatten();
            if let Ok(mut slot) = outcomes[index].lock() {
                *slot = Some(RenderedJob { value, cacheable });
            }
        }
        Ok(())
    });
    context.runtime().set_interrupt_handler(None);
}

fn render_stream_batch(
    context: &Context,
    blocks: Vec<Block>,
    cancel: CancellationToken,
) -> Vec<Option<Highlight>> {
    let interrupt = InterruptControl::new(cancel.clone());
    interrupt.install(context);
    let mut results = Vec::with_capacity(blocks.len());
    let _ = context.with(|ctx| -> rquickjs::Result<()> {
        let function: Function = ctx.globals().get("renderBlock")?;
        for block in blocks {
            if cancel.is_cancelled() {
                break;
            }
            let pure_key = block.kind.pure_tag().map(|tag| {
                (
                    tag,
                    block.chunked,
                    block.language.clone(),
                    block.path.clone(),
                    block.command.clone(),
                    block.source.clone(),
                )
            });
            if let Some(ref key) = pure_key
                && let Some(cached) = PURE_CACHE
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .get(key)
            {
                results.push(cached);
                continue;
            }
            let kind = block.kind.as_str();
            interrupt.arm_for_source(block.source.len());
            let called: rquickjs::Result<Option<Highlight>> = (|| {
                let key = if kind == "stream" && !block.finished {
                    crate::sdk_common::uuid_v4().map_err(|err| {
                        rquickjs::Error::new_from_js_message(
                            "random",
                            "checkpoint",
                            err.to_string(),
                        )
                    })?
                } else {
                    String::new()
                };
                let options = Object::new(ctx.clone())?;
                options.set("command", block.command)?;
                options.set("checkpoint", block.continuation)?;
                options.set("key", key)?;
                options.set("final", block.finished)?;
                let object: Option<Object> =
                    function.call((kind, block.source, block.language, block.path, options))?;
                object
                    .map(|value| decode_highlight(value, block.chunked))
                    .transpose()
            })();
            let cacheable = called.is_ok() && !interrupt.fired.load(Ordering::Relaxed);
            let value = called.ok().flatten();
            if cacheable && let Some(key) = pure_key {
                PURE_CACHE
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .insert(key, value.clone());
            }
            results.push(value);
        }
        Ok(())
    });
    context.runtime().set_interrupt_handler(None);
    results
}

fn worker_limit() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get().clamp(4, 16))
}

// Only active batches occupy blocking threads. Return initialized grammar
// contexts to the pool so successive updates reuse the compiled modules.
static SLOTS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(worker_limit())));
static ENGINES: Mutex<Vec<Context>> = Mutex::new(Vec::new());
static PURE_CACHE: LazyLock<Mutex<PureCache>> = LazyLock::new(|| Mutex::new(PureCache::default()));
// All continuation handles refer to the same runtime. Wait asynchronously
// before taking a general slot so ordinary highlighting can keep running.
static STREAM_SLOT: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(1)));
static STREAM_ENGINE: Mutex<Vec<Context>> = Mutex::new(Vec::new());

pub(crate) async fn highlight(blocks: Vec<Block>) -> Result<Vec<Option<Highlight>>, String> {
    if blocks.is_empty() {
        return Ok(Vec::new());
    }
    let cancel = CancellationToken::new();
    let _on_disconnect = cancel.clone().drop_guard();
    let streaming = blocks.iter().any(|b| matches!(b.kind, Kind::Stream));
    if streaming {
        let stream_permit = STREAM_SLOT
            .clone()
            .acquire_owned()
            .await
            .map_err(|e| e.to_string())?;
        let permit = SLOTS
            .clone()
            .acquire_owned()
            .await
            .map_err(|e| e.to_string())?;
        return tokio::task::spawn_blocking(move || {
            let _permits = (permit, stream_permit);
            let engine = EngineLease::checkout(&STREAM_ENGINE)?;
            Ok(render_stream_batch(engine.get(), blocks, cancel))
        })
        .await
        .map_err(|e| e.to_string())?;
    }

    let total = blocks.len();
    let mut results: Vec<Option<Highlight>> = vec![None; total];
    let mut unique_keys: Vec<PureKey> = Vec::new();
    let mut fanout: Vec<Vec<usize>> = Vec::new();
    {
        let mut cache = PURE_CACHE.lock().unwrap_or_else(|err| err.into_inner());
        let mut batch_index: HashMap<PureKey, usize> = HashMap::new();
        for (idx, block) in blocks.into_iter().enumerate() {
            let tag = block.kind.pure_tag().expect("non-stream block");
            let key = (
                tag,
                block.chunked,
                block.language,
                block.path,
                block.command,
                block.source,
            );
            if let Some(cached) = cache.get(&key) {
                results[idx] = cached;
            } else if let Some(&slot) = batch_index.get(&key) {
                fanout[slot].push(idx);
            } else {
                let slot = unique_keys.len();
                batch_index.insert(key.clone(), slot);
                unique_keys.push(key);
                fanout.push(vec![idx]);
            }
        }
    }
    if unique_keys.is_empty() {
        return Ok(results);
    }

    let desired = worker_limit().min(unique_keys.len());
    let primary = SLOTS
        .clone()
        .acquire_owned()
        .await
        .map_err(|e| e.to_string())?;
    let mut permits = Vec::with_capacity(desired);
    permits.push(primary);
    while permits.len() < desired {
        match SLOTS.clone().try_acquire_owned() {
            Ok(extra) => permits.push(extra),
            Err(_) => break,
        }
    }

    tokio::task::spawn_blocking(move || {
        let _permits = permits;
        let workers = _permits.len().min(unique_keys.len());
        let mut engines = Vec::with_capacity(workers);
        for _ in 0..workers {
            engines.push(EngineLease::checkout(&ENGINES)?);
        }
        let outcomes: Vec<Mutex<Option<RenderedJob>>> =
            unique_keys.iter().map(|_| Mutex::new(None)).collect();
        let next_index = AtomicUsize::new(0);
        if engines.len() <= 1 {
            render_pure_jobs(
                engines[0].get(),
                &unique_keys,
                &next_index,
                &outcomes,
                &cancel,
            );
            drop(engines);
        } else {
            std::thread::scope(|scope| {
                let mut iter = engines.into_iter();
                let first = iter.next().expect("at least two engines");
                for lease in iter {
                    let keys = &unique_keys;
                    let cursor = &next_index;
                    let slots = &outcomes;
                    let token = &cancel;
                    scope.spawn(move || {
                        render_pure_jobs(lease.get(), keys, cursor, slots, token);
                    });
                }
                render_pure_jobs(first.get(), &unique_keys, &next_index, &outcomes, &cancel);
            });
        }

        let mut cache = PURE_CACHE.lock().unwrap_or_else(|err| err.into_inner());
        for ((key, targets), slot) in unique_keys.into_iter().zip(fanout).zip(outcomes) {
            if let Some(rendered) = slot.into_inner().unwrap_or_else(|e| e.into_inner()) {
                for target in targets {
                    results[target] = rendered.value.clone();
                }
                if rendered.cacheable {
                    cache.insert(key, rendered.value);
                }
            }
        }
        Ok(results)
    })
    .await
    .map_err(|e| e.to_string())?
}
