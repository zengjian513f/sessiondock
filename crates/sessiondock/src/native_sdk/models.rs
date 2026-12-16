use super::{NativeSdks, Provider, blocking_io};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

const MODEL_CACHE_TTL: Duration = Duration::from_secs(300);

impl NativeSdks {
    fn model_lock(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.model_locks
            .lock()
            .expect("SDK model locks")
            .entry(key.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    fn models_cache_key_and_fp(&self, source: &str, target: &Value) -> (String, String) {
        let base = self
            .profiles
            .get(source)
            .map(crate::model_cache::profile_fingerprint)
            .unwrap_or_else(|| crate::model_cache::endpoint_fingerprint(source, None));
        if source == "opencode" {
            let cwd = target["cwd"].as_str().unwrap_or_default();
            (format!("opencode:{cwd}"), format!("{base}:{cwd}"))
        } else {
            (source.to_owned(), base)
        }
    }

    fn model_cache_file(&self, key: &str, source: &str) -> Option<PathBuf> {
        let dir = self.model_cache_dir.as_ref()?;
        if source == "opencode" {
            let digest = Sha256::digest(key.as_bytes());
            let mut suffix = String::with_capacity(16);
            for byte in &digest[..8] {
                use std::fmt::Write as _;
                let _ = write!(&mut suffix, "{byte:02x}");
            }
            Some(dir.join(format!("sdk-opencode-{suffix}.json")))
        } else {
            Some(dir.join(format!("sdk-{source}.json")))
        }
    }

    fn save_model_catalog(&self, key: &str, source: &str, fp: &str, value: &Value) {
        if !crate::model_cache::has_models(value) {
            return;
        }
        let now = crate::model_cache::now_ms();
        self.model_catalogs
            .lock()
            .expect("SDK model catalogs")
            .insert(key.to_owned(), (fp.to_owned(), now, value.clone()));
        if let Some(path) = self.model_cache_file(key, source) {
            let _ = blocking_io(|| crate::model_cache::save(&path, fp, value));
        }
    }

    fn spawn_model_refresh(self: &Arc<Self>, source: &str, key: String, fp: String, target: Value) {
        if self.shutdown.is_cancelled() {
            return;
        }
        {
            let mut last = self.model_refresh_at.lock().expect("SDK model refresh");
            if last
                .get(&key)
                .is_some_and(|at| at.elapsed() < MODEL_CACHE_TTL)
            {
                return;
            }
            last.insert(key.clone(), Instant::now());
        }
        let sdks = self.clone();
        let source = source.to_owned();
        tokio::spawn(async move {
            if sdks.shutdown.is_cancelled() {
                return;
            }
            let lock = sdks.model_lock(&key);
            let _guard = lock.lock().await;
            let Some(bridge) = sdks.providers.get(source.as_str()) else {
                return;
            };
            if let Ok(result) = dispatch!(
                bridge,
                bridge,
                bridge
                    .call("models", target, json!({"refresh": true}))
                    .await
            ) {
                sdks.save_model_catalog(&key, &source, &fp, &result);
            }
        });
    }

    fn agy_sdk_catalog(cat: &crate::lifecycle::models::Catalog) -> Value {
        let models: Vec<_> = cat
            .models
            .iter()
            .map(|m| {
                json!({
                    "id": m.id,
                    "model": m.id,
                    "name": m.name,
                    "displayName": m.name,
                    "efforts": m.efforts,
                })
            })
            .collect();
        json!({
            "models": models,
            "data": models,
            "capabilities": crate::agy_sdk::capabilities(),
        })
    }

    fn kiro_sdk_catalog(cat: &crate::lifecycle::models::Catalog) -> Value {
        let mut list: Vec<Value> = cat.models.iter().map(crate::kiro_sdk::model_row).collect();
        if let Some(dm) = cat
            .default_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !list
                .iter()
                .any(|item| item["id"].as_str() == Some(dm) || item["name"].as_str() == Some(dm))
        {
            list.insert(
                0,
                json!({
                    "id": dm,
                    "name": dm,
                    "displayName": dm,
                    "efforts": [],
                    "supportedReasoningEfforts": [],
                }),
            );
        }
        json!({
            "models": list,
            "default_model": cat.default_model,
            "current_model": cat.default_model,
            "model": cat.default_model,
        })
    }

    pub(super) fn observe_session_models(
        &self,
        source: &str,
        bridge: &Provider,
        target: &Value,
        result: &Value,
    ) {
        let (key, fp) = self.models_cache_key_and_fp(source, target);
        match (source, bridge) {
            ("kiro", Provider::Kiro(kb)) => {
                if let Some(live_val) = kb.live_models_catalog() {
                    self.save_model_catalog(&key, source, &fp, &live_val);
                }
            }
            ("claude" | "codebuddy" | "droid" | "grok" | "omp" | "opencode", _) => {
                self.save_model_catalog(&key, source, &fp, result);
            }
            _ => {}
        }
    }

    pub(super) async fn cached_models(
        self: &Arc<Self>,
        source: &str,
        bridge: &Provider,
        target: &Value,
        input: &Value,
    ) -> Result<Value, String> {
        let refresh = input["refresh"] == true;
        let (key, fp) = self.models_cache_key_and_fp(source, target);
        if !refresh
            && source == "kiro"
            && let Provider::Kiro(kb) = bridge
            && let Some(live_val) = kb.live_models_catalog()
        {
            self.save_model_catalog(&key, source, &fp, &live_val);
            return Ok(live_val);
        }
        let lock = self.model_lock(&key);
        let _guard = lock.lock().await;
        if !refresh {
            let ttl_ms = MODEL_CACHE_TTL.as_millis() as u64;
            if let Some((saved_fp, updated_at, value)) = self
                .model_catalogs
                .lock()
                .expect("SDK model catalogs")
                .get(&key)
                .cloned()
                && saved_fp == fp
                && crate::model_cache::has_models(&value)
            {
                if crate::model_cache::now_ms().saturating_sub(updated_at) >= ttl_ms {
                    drop(_guard);
                    self.spawn_model_refresh(source, key, fp, target.clone());
                }
                return Ok(value);
            }
            if let Some(path) = self.model_cache_file(&key, source)
                && let Some((updated_at, value)) =
                    blocking_io(|| crate::model_cache::load(&path, &fp))
                && crate::model_cache::has_models(&value)
            {
                self.model_catalogs
                    .lock()
                    .expect("SDK model catalogs")
                    .insert(key.clone(), (fp.clone(), updated_at, value.clone()));
                if crate::model_cache::now_ms().saturating_sub(updated_at) >= ttl_ms {
                    drop(_guard);
                    self.spawn_model_refresh(source, key, fp, target.clone());
                }
                return Ok(value);
            }
            if source == "agy"
                && let Some(service) = &self.lifecycle
                && let Ok(cat) = service
                    .models(crate::lifecycle::model::Source::Agy, false)
                    .await
                && !cat.models.is_empty()
            {
                let value = Self::agy_sdk_catalog(&cat);
                self.save_model_catalog(&key, source, &fp, &value);
                return Ok(value);
            }
            if source == "kiro"
                && let Some(service) = &self.lifecycle
                && let Ok(cat) = service
                    .models(crate::lifecycle::model::Source::Kiro, false)
                    .await
                && !cat.models.is_empty()
            {
                let value = Self::kiro_sdk_catalog(&cat);
                self.save_model_catalog(&key, source, &fp, &value);
                return Ok(value);
            }
        }
        self.model_refresh_at
            .lock()
            .expect("SDK model refresh")
            .insert(key.clone(), Instant::now());
        let result = dispatch!(
            bridge,
            bridge,
            bridge.call("models", target.clone(), input.clone()).await
        )?;
        self.save_model_catalog(&key, source, &fp, &result);
        if refresh
            && matches!(source, "agy" | "kiro")
            && let Some(service) = self.lifecycle.clone()
        {
            let lifecycle_source = if source == "agy" {
                crate::lifecycle::model::Source::Agy
            } else {
                crate::lifecycle::model::Source::Kiro
            };
            tokio::spawn(async move {
                let _ = service.models(lifecycle_source, true).await;
            });
        }
        Ok(result)
    }
}
