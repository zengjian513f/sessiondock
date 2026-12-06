//! Private launch evidence stays on the observing node. Display decisions and
//! consumption of the matching evidence are committed in one metadata update.
use super::{MetadataSnapshot, NestParent, field, validate_uid};
use crate::metadata::{MetadataError, MetadataStore};
use process_links::{Connection, Incoming, ProcessKey, Published, Report};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SshLaunch {
    pub caller: ProcessKey,
    pub started_at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_at: Option<f64>,
    pub connection: Connection,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Reporter {
    pub uid: String,
    pub parent: NestParent,
    pub created: f64,
}

impl MetadataSnapshot {
    pub(crate) fn add_launch_observations(&self, report: &mut Report) -> bool {
        if self.document.ssh_launches.is_empty() || !report.supported {
            return false;
        }
        let mut included: BTreeSet<_> = report
            .incoming
            .iter()
            .map(|i| (i.process.clone(), i.connection.clone()))
            .collect();
        let mut pending = false;
        for launch in
            self.document.ssh_launches.values().filter(|s| {
                s.caller.node_id == report.node_id && s.caller.boot_id == report.boot_id
            })
        {
            pending = true;
            if included.insert((launch.caller.process.clone(), launch.connection.clone())) {
                report.incoming.push(Incoming {
                    process: launch.caller.process.clone(),
                    started_at: launch.started_at,
                    connection: launch.connection.clone(),
                    connection_at: launch.connection_at,
                });
            }
        }
        pending
    }

    pub(crate) fn reported_threads(&self) -> &im::OrdMap<String, Option<Reporter>> {
        &self.document.reported_threads
    }
}

impl MetadataStore {
    pub(crate) fn reserve_ssh_launch(
        &self,
        uid: &str,
        launch: &SshLaunch,
    ) -> Result<Arc<MetadataSnapshot>, MetadataError> {
        validate_uid(uid)?;
        self.update(|base| {
            let mut next = base.clone();
            let row = Arc::make_mut(next.document.sessions.entry(uid.to_owned()).or_default());
            if row.nest_initialized != Some(true) && row.nest_parent.is_none() {
                row.nest_initialized = Some(true);
                next.document
                    .ssh_launches
                    .insert(uid.to_owned(), launch.clone());
            }
            base.finish_change(next)
        })
    }

    pub(crate) fn resolve_ssh_launches(
        &self,
        node: &str,
        published: &Published,
    ) -> Result<Vec<String>, MetadataError> {
        let before = self.snapshot();
        if before.document.ssh_launches.is_empty() {
            return Ok(Vec::new());
        }
        let mut links = BTreeMap::new();
        for link in &published.links {
            let key = (&link.process, &link.connection);
            let owner = (&link.launcher, &link.session);
            let existing = links.entry(key).or_insert(Some(owner));
            if *existing != Some(owner) {
                *existing = None;
            }
        }
        let matched: Vec<_> = before
            .document
            .ssh_launches
            .iter()
            .filter_map(|(uid, s)| {
                if s.caller.node_id != node || s.caller.boot_id != published.boot_id {
                    return None;
                }
                let (_, session) = links.get(&(&s.caller.process, &s.connection))?.as_ref()?;
                if session.node_id == node {
                    return None;
                }
                Some((
                    uid.clone(),
                    s.clone(),
                    NestParent {
                        node_id: Some(session.node_id.clone()),
                        source: session.source.clone(),
                        sid: session.sid.clone(),
                        binding: None,
                    },
                ))
            })
            .collect();
        if matched.is_empty() {
            return Ok(Vec::new());
        }
        let after = self.update(|base| {
            let mut next = base.clone();
            for (uid, launch, parent) in &matched {
                if next.document.ssh_launches.get(uid) != Some(launch) {
                    continue;
                }
                field(&parent.source)?;
                field(&parent.sid)?;
                if let Some(row) = next.document.sessions.get_mut(uid) {
                    Arc::make_mut(row).nest_parent = Some(parent.clone());
                }
                next.document.ssh_launches.remove(uid);
            }
            base.finish_change(next)
        })?;
        Ok(matched
            .into_iter()
            .filter_map(|(uid, _, parent)| {
                (after.nest_parent(&uid) == Some(&parent)).then_some(uid)
            })
            .collect())
    }

    pub(crate) fn apply_thread_report(
        &self,
        report: Option<(&BTreeSet<String>, &Reporter)>,
        identities: &BTreeMap<(String, String), String>,
        decide: impl Fn(&str, Option<&Reporter>) -> ThreadDecision,
    ) -> Result<Arc<MetadataSnapshot>, MetadataError> {
        self.update(|base| {
            let mut next = base.clone();
            let claims = &mut next.document.reported_threads;
            if let Some((ids, reporter)) = report {
                for id in ids {
                    let saved = claims
                        .entry(id.clone())
                        .or_insert_with(|| Some(reporter.clone()));
                    if saved.as_ref() != Some(reporter) {
                        *saved = None;
                    }
                }
            }
            let mut found = Vec::new();
            for (sid, owner) in claims.clone() {
                match decide(&sid, owner.as_ref()) {
                    ThreadDecision::Pending => continue,
                    ThreadDecision::Attach(uid) => {
                        if let Some(owner) = owner {
                            found.push((uid, owner.parent));
                        }
                    }
                    ThreadDecision::Conflict(uid) => {
                        let row = Arc::make_mut(next.document.sessions.entry(uid).or_default());
                        row.nest_initialized = Some(true);
                    }
                    ThreadDecision::Skip => {}
                }
                claims.remove(&sid);
            }
            let updated = next.with_initial_nest_parents(&found, identities)?;
            base.finish_change(updated)
        })
    }
}

pub(crate) enum ThreadDecision {
    Pending,
    Conflict(String),
    Skip,
    Attach(String),
}
