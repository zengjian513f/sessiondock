//! Deferred parent deletion: manifests retain history until its last dependent
//! is permanently removed. All native moves reuse the recoverable trash path.
use super::*;

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}
fn identity(row: &Value) -> (&str, &str) {
    (text(row, "source"), text(row, "sid"))
}
fn members(manifest: &Manifest) -> Vec<Value> {
    if manifest.sessions.is_empty() {
        vec![
            json!({"uid":manifest.uid,"source":manifest.source,"sid":manifest.sid,"path":manifest.origin,"title":manifest.title}),
        ]
    } else {
        manifest.sessions.clone()
    }
}
fn uids(rows: &[Value]) -> BTreeSet<String> {
    rows.iter().map(|row| text(row, "uid").to_owned()).collect()
}

fn native_member(row: &Value, rows: &[Value]) -> bool {
    fs::symlink_metadata(text(row, "path")).is_ok()
        && rows
            .iter()
            .any(|current| identity(current) == identity(row) && current["path"] == row["path"])
}

impl TrashService {
    /// A completed recycle-bin entry proves that its native sessions existed
    /// even when an older node did not retire their SDK creation receipts.
    pub(crate) fn trashed_sessions(&self) -> Result<Vec<Value>, TrashError> {
        let _guard = self.guard();
        Ok(self
            .scan()?
            .0
            .into_iter()
            .filter_map(|(_, manifest)| manifest.ok())
            .filter(|manifest| manifest.state == EntryState::Trashed)
            .flat_map(|manifest| members(&manifest))
            .collect())
    }

    pub fn pending_deletions(&self) -> Result<cache::PendingIds, TrashError> {
        let _guard = self.guard();
        self.pending_deletions_inner()
    }

    pub(super) fn pending_deletions_inner(&self) -> Result<cache::PendingIds, TrashError> {
        self.manifests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending(&self.directory)
    }

    pub(super) fn dependency_rows(&self, rows: &[Value]) -> Result<Vec<Value>, TrashError> {
        Ok(Self::dependency_rows_from(rows, &self.scan()?.0))
    }

    fn dependency_rows_from(rows: &[Value], entries: &[ScannedEntry]) -> Vec<Value> {
        let mut all = rows.to_vec();
        for (_, manifest) in entries {
            let Ok(manifest) = manifest else {
                continue;
            };
            all.extend(members(manifest));
        }
        let mut seen = BTreeSet::new();
        all.retain(|row| {
            seen.insert((
                text(row, "uid").to_owned(),
                text(row, "source").to_owned(),
                text(row, "sid").to_owned(),
            ))
        });
        all
    }

    /// Expand each logical identity, base and physical Codex rollout alias once.
    /// Each breadth level retains catalog order, including same-UID rows in it.
    pub(super) fn descendants(rows: &[Value], roots: &[Value]) -> Vec<Value> {
        let mut family = BTreeMap::<_, Vec<usize>>::new();
        let mut bases = BTreeMap::<_, Vec<usize>>::new();
        for (i, row) in rows.iter().enumerate() {
            let (source, sid) = identity(row);
            family.entry((source, sid)).or_default().push(i);
            let base = text(&row["history_base"], "thread_id");
            let fork = text(row, "forked_from_id");
            if !base.is_empty() {
                bases.entry((source, base)).or_default().push(i);
            }
            if !fork.is_empty() && (row["supported"] != false || row["history_base"].is_object()) {
                // Forks match stable SIDs only, never a rollout alias.
                family.entry((source, fork)).or_default().push(i);
            }
        }
        let mut level: Vec<_> = roots.iter().collect();
        let mut result = Vec::new();
        let mut seen = uids(roots);
        while !level.is_empty() {
            let mut candidates = BTreeSet::new();
            for parent in level.drain(..) {
                let (source, sid) = identity(parent);
                candidates.extend(family.remove(&(source, sid)).into_iter().flatten());
                if !sid.is_empty() {
                    candidates.extend(bases.remove(&(source, sid)).into_iter().flatten());
                    if source == "codex"
                        && let Some(alias) =
                            crate::sessions::codex_rollout_id(Path::new(text(parent, "path")), sid)
                    {
                        candidates.extend(bases.remove(&(source, alias)).into_iter().flatten());
                    }
                }
            }
            level.extend(
                candidates
                    .into_iter()
                    .map(|i| &rows[i])
                    .filter(|r| !seen.contains(text(r, "uid"))),
            );
            for row in &level {
                seen.insert(text(row, "uid").to_owned());
                result.push((*row).clone());
            }
        }
        result
    }

    pub(super) fn logical_plan(&self, row: &Value, rows: &[Value]) -> Result<Plan, TrashError> {
        let family = rows
            .iter()
            .filter(|other| identity(other) == identity(row))
            .cloned()
            .collect::<Vec<_>>();
        if row["source"] == "grok"
            && family
                .iter()
                .any(|other| (other["grok_unified"] == true) != (row["grok_unified"] == true))
        {
            return Err(TrashError::new(
                409,
                "grok_ambiguous_native_session",
                "新版与旧版 Grok 目录存在相同会话 ID，无法安全删除",
            ));
        }
        let mut plan = Plan::derive(row, &self.roots)?;
        // Unified has one native directory for this SID. Legacy layouts may
        // present several physical generations that move together.
        if row["grok_unified"] != true {
            self.extend_plan(&mut plan, &family)?;
        }
        plan.sessions = family;
        Ok(plan)
    }

    fn extend_plan(&self, plan: &mut Plan, rows: &[Value]) -> Result<(), TrashError> {
        let mut paths = plan
            .files
            .iter()
            .map(|f| f.origin.clone())
            .collect::<BTreeSet<_>>();
        for row in rows {
            if fs::symlink_metadata(text(row, "path")).is_err() {
                continue;
            }
            for file in Plan::derive(row, &self.roots)?.files {
                if paths.insert(file.origin.clone()) {
                    plan.files.push(file);
                }
            }
        }
        Ok(())
    }

    fn cascade_scope(&self, manifest: &Manifest, rows: &[Value]) -> Result<Vec<Value>, TrashError> {
        let entries = self.scan()?.0;
        let universe = Self::dependency_rows_from(rows, &entries);
        Ok(Self::cascade_scope_from(manifest, &universe, &entries))
    }

    fn cascade_scope_from(
        manifest: &Manifest,
        universe: &[Value],
        entries: &[ScannedEntry],
    ) -> Vec<Value> {
        let mut scope = members(manifest);
        loop {
            let before = uids(&scope);
            scope.extend(Self::descendants(universe, &scope));
            let selected = uids(&scope);
            // An existing whole-tree trash entry is indivisible; include its
            // complete membership in the preview before allowing its purge.
            for (_, m) in entries {
                let Ok(m) = m.as_ref() else {
                    continue;
                };
                let family = members(m);
                if family.iter().any(|r| selected.contains(text(r, "uid"))) {
                    scope.extend(family);
                }
            }
            let mut seen = BTreeSet::new();
            scope.retain(|r| seen.insert(text(r, "uid").to_owned()));
            if seen == before {
                break;
            }
        }
        scope
    }

    pub fn list_with_dependencies(
        &self,
        limit: usize,
        cursor: Option<&str>,
        rows: &[Value],
    ) -> Result<Listing, TrashError> {
        let _guard = self.guard();
        let (entries, truncated) = self.scan()?;
        let mut listing = self.list_entries(limit, cursor, &entries, truncated)?;
        let universe = std::cell::OnceCell::new();
        for item in &mut listing.items {
            if item["deferred"] != true {
                continue;
            }
            let Some((_, m)) = entries.iter().find(|(id, _)| id == text(item, "id")) else {
                continue;
            };
            let m = m.as_ref().map_err(Clone::clone)?;
            let roots = uids(&members(m));
            item["cascade_sessions"] = json!(
                Self::cascade_scope_from(
                    m,
                    universe.get_or_init(|| Self::dependency_rows_from(rows, &entries)),
                    &entries,
                )
                .into_iter()
                .filter(|r| !roots.contains(text(r, "uid")))
                .collect::<Vec<_>>()
            );
        }
        Ok(listing)
    }

    /// Stage all surviving native members before erasing any recovery entry.
    fn purge_cascade(
        &self,
        id: &str,
        scope: &[Value],
        rows: &[Value],
    ) -> Result<(usize, u64), TrashError> {
        let selected = uids(scope);
        let mut entries = Vec::new();
        for (entry_id, manifest) in self.scan()?.0 {
            let Ok(manifest) = manifest else {
                continue;
            };
            if entry_id == id
                || members(&manifest)
                    .iter()
                    .any(|row| selected.contains(text(row, "uid")))
            {
                self.check_manifest_projection(&manifest)?;
                entries.push((entry_id, manifest.deferred));
            }
        }
        let native = scope
            .iter()
            .filter(|row| native_member(row, rows))
            .cloned()
            .collect::<Vec<_>>();
        let staged = if let Some(first) = native.first() {
            let mut plan = Plan::derive(first, &self.roots)?;
            self.extend_plan(&mut plan, &native)?;
            plan.sessions = native;
            Some(
                self.move_into_trash(
                    &plan,
                    RunStateNote {
                        state: "exited".into(),
                        detail: "cascade".into(),
                    },
                    false,
                )?
                .entry_id,
            )
        } else {
            None
        };
        let mut remove = Vec::new();
        for (entry_id, deferred) in entries {
            if deferred {
                // All native moves succeeded. This marker no longer owns
                // files; only then may it be removed.
                fs::remove_dir_all(self.entry_dir(&entry_id)?)
                    .map_err(|_| TrashError::new(500, "purge_failed", "待删除标记无法清理"))?;
            } else {
                remove.push(entry_id);
            }
        }
        if let Some(staged) = staged {
            remove.push(staged);
        }
        let mut freed = 0;
        for entry in &remove {
            freed += self.purge_one(entry)?;
        }
        Ok((remove.len().max(1), freed))
    }

    pub fn purge_confirmed(
        &self,
        rows: &[Value],
        live: &Liveness,
        ids: &[String],
        days: Option<u64>,
        confirmed: &[String],
    ) -> Result<PurgeOutcome, TrashError> {
        let _guard = self.guard();
        let entries = self.scan()?.0;
        let candidates: Vec<_> = if let Some(days) = days {
            let cutoff = now_unix().saturating_sub(days.saturating_mul(86400));
            entries
                .iter()
                .rev()
                .filter(|(_, m)| {
                    m.as_ref()
                        .map_or(days == 0, |m| m.deleted_at_unix <= cutoff)
                })
                .map(|(id, _)| id.clone())
                .collect()
        } else {
            ids.to_vec()
        };
        let mut scopes = BTreeMap::new();
        let mut expected = BTreeSet::new();
        let universe = std::cell::OnceCell::new();
        for id in &candidates {
            if let Some((_, Ok(m))) = entries.iter().find(|(entry, _)| entry == id) {
                self.check_manifest_projection(m)?;
                if !m.deferred {
                    continue;
                }
                let scope = Self::cascade_scope_from(
                    m,
                    universe.get_or_init(|| Self::dependency_rows_from(rows, &entries)),
                    &entries,
                );
                expected.extend(uids(&scope));
                scopes.insert(id.clone(), scope);
            }
        }
        if !expected.is_empty() && expected != confirmed.iter().cloned().collect() {
            return Err(TrashError::new(
                409,
                "cascade_changed",
                "父子会话范围已变化，请刷新回收站并确认连同子会话彻底删除",
            ));
        }
        for scope in scopes.values() {
            for row in scope {
                if native_member(row, rows)
                    && matches!(live.state(text(row, "uid")), RunState::Running(_))
                {
                    return Err(TrashError::new(
                        409,
                        "session_running",
                        format!("子会话「{}」仍在运行，请先停止", text(row, "title")),
                    ));
                }
            }
        }
        let mut outcome = PurgeOutcome::default();
        for id in candidates {
            // An earlier parent may already have purged this child entry.
            if !self.entry_dir(&id)?.exists() && outcome.removed > 0 {
                continue;
            }
            let result = match scopes.get(&id) {
                Some(scope) => self.purge_cascade(&id, scope, rows),
                None => self.purge_one(&id).map(|bytes| (1, bytes)),
            };
            match result {
                Ok((count, bytes)) => {
                    outcome.removed += count;
                    outcome.freed += bytes;
                }
                Err(error) => {
                    outcome.errors.push(error.message.clone());
                    outcome
                        .failed
                        .push(json!({"id":id,"code":error.code,"error":error.message}));
                }
            }
        }
        // A child in the recycle bin still counts as a dependent. Only its
        // permanent removal permits collecting a pending ancestor.
        loop {
            let remaining = rows
                .iter()
                .filter(|r| fs::symlink_metadata(text(r, "path")).is_ok())
                .cloned()
                .collect::<Vec<_>>();
            let mut collected = false;
            for (id, m) in self.scan()?.0 {
                let Ok(m) = m else {
                    continue;
                };
                if !m.deferred {
                    continue;
                }
                let scope = self.cascade_scope(&m, &remaining)?;
                let roots = members(&m);
                if scope
                    .iter()
                    .any(|r| !roots.iter().any(|p| identity(r) == identity(p)))
                {
                    continue;
                }
                if scope.iter().any(|r| {
                    native_member(r, &remaining)
                        && matches!(live.state(text(r, "uid")), RunState::Running(_))
                }) {
                    continue;
                }
                match self.purge_cascade(&id, &scope, &remaining) {
                    Ok((count, bytes)) => {
                        outcome.removed += count;
                        outcome.freed += bytes;
                        collected = true;
                    }
                    Err(e) => {
                        outcome.errors.push(e.message.clone());
                        outcome
                            .failed
                            .push(json!({"id":id,"code":e.code,"error":e.message}));
                    }
                }
            }
            if !collected {
                break;
            }
        }
        outcome.remaining = self.scan()?.0.len();
        Ok(outcome)
    }
}
