//! One fleet coordinator shared by session nesting and external CPU consumers.
use super::{
    Client, Registry, Target,
    client::{JSON_LIMIT, Request},
};
use crate::runtime::process_links::sync;
use futures_util::{StreamExt, stream};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

pub fn spawn(
    registry: Arc<Registry>,
    client: Arc<Client>,
    shutdown: tokio_util::sync::CancellationToken,
) {
    tokio::spawn(async move {
        let mut sent = BTreeMap::new();
        let mut baselines = BTreeMap::new();
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                next = tick(&registry, &client, &sent, &mut baselines) => { sent = next; },
            }
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_secs(2)) => {},
            }
        }
    });
}

async fn tick(
    registry: &Registry,
    client: &Client,
    sent: &BTreeMap<String, serde_json::Value>,
    baselines: &mut BTreeMap<String, (Target, sync::Remote)>,
) -> BTreeMap<String, serde_json::Value> {
    let all_targets: Vec<_> = registry
        .all()
        .into_iter()
        .filter_map(|n| registry.target(&n).ok().map(|t| (n.id, t)))
        .collect();
    baselines.retain(|id, _| all_targets.iter().any(|(current, _)| current == id));
    let targets: Vec<_> = all_targets
        .into_iter()
        .filter(|(id, _)| !registry.offline(id))
        .collect();
    let fetched: Vec<_> = stream::iter(targets.clone())
        .map(|(id, target)| {
            let baseline = baselines
                .remove(&id)
                .filter(|(old_target, _)| *old_target == target)
                .map(|(_, cache)| cache);
            async move {
                let (baseline, report) = fetch(client, &id, &target, baseline).await;
                (id, target, baseline, report)
            }
        })
        .buffer_unordered(8)
        .collect()
        .await;
    let mut reports = Vec::new();
    for (id, target, baseline, report) in fetched {
        if let Some(baseline) = baseline {
            baselines.insert(id, (target, baseline));
        }
        if let Some(report) = report {
            reports.push(report);
        }
    }
    let views: Vec<_> = reports
        .iter()
        .map(|(report, incremental, _)| {
            let retained = incremental
                .then(|| baselines.get(&report.node_id))
                .flatten()
                .into_iter()
                .flat_map(|(_, cache)| cache.records.values());
            (report, report.connections.iter().chain(retained))
        })
        .collect();
    let mut links = process_links::correlate_views(&views);
    let reports: BTreeMap<_, _> = reports
        .iter()
        .map(|(r, _, pending)| (r.node_id.as_str(), (r, *pending)))
        .collect();
    stream::iter(targets)
        .map(|(id, target)| {
            let published = links.remove(&id).filter(|p| !p.links.is_empty());
            let report = reports.get(id.as_str()).copied();
            async move {
                let published = published?;
                let mut identity = published.clone();
                for link in &mut identity.links {
                    // Observation time advances every poll, but an established
                    // launch keeps its original time at the destination.
                    link.observed_at = 0.0;
                }
                let identity = serde_json::to_value(identity).ok()?;
                // Both a prior successful send and current destination evidence
                // are required. An inherited binding alone does not prove that
                // this process's own durable link was ever published.
                if sent.get(&id) == Some(&identity)
                    && report
                        .is_some_and(|(report, pending)| !pending && confirmed(report, &published))
                {
                    return Some((id, identity));
                }
                let body = serde_json::to_value(published).ok()?;
                let (status, _) = client
                    .json(
                        &target,
                        "POST",
                        "/api/process-links",
                        Some(&body),
                        Duration::from_secs(3),
                    )
                    .await
                    .ok()?;
                (status == 200).then_some((id, identity))
            }
        })
        .buffer_unordered(8)
        .filter_map(|result| async { result })
        .collect()
        .await
}

async fn fetch(
    client: &Client,
    id: &str,
    target: &Target,
    mut baseline: Option<sync::Remote>,
) -> (
    Option<sync::Remote>,
    Option<(process_links::Report, bool, bool)>,
) {
    let mut path = "/api/process-links?connection_sync=1&sdk_launches=1".to_owned();
    if let Some(cache) = &baseline {
        // Revisions are locally generated hexadecimal tokens.
        path.push_str("&since=");
        path.push_str(&cache.revision);
    }
    let received = async {
        let response = client
            .open_pooled_with(
                target,
                Request {
                    method: "GET",
                    target: &path,
                    headers: &[],
                    body: None,
                    connect: Duration::from_secs(3),
                    idle: Duration::from_secs(3),
                },
                true,
                true,
            )
            .await
            .ok()?;
        if response.status != 200 {
            return None;
        }
        let incremental = response.header(sync::HEADER) == Some("1");
        // A boot-long initial snapshot can exceed the ordinary JSON API limit.
        // Rejecting it would prevent establishing a baseline and download the
        // same history on every retry. Legacy node replies retain their limit.
        let limit = if incremental { usize::MAX } else { JSON_LIMIT };
        let pending = response.header(sync::SDK_LAUNCHES) == Some("1");
        let gzipped = response.is_gzip();
        let raw = response.into_body().read_to_end(limit).await.ok()?;
        Some((incremental, pending, gzipped, limit, raw))
    }
    .await;
    let Some((incremental, pending, gzipped, limit, raw)) = received else {
        // A failed poll is a gap, never a fresh observation of cached evidence.
        return (baseline, None);
    };
    let id = id.to_owned();
    client
        .work(move || {
            let raw = if gzipped && !raw.is_empty() {
                match super::client::decode_gzip_bounded(&raw, limit) {
                    Ok(decoded) => decoded,
                    Err(_) => return (baseline, None),
                }
            } else {
                raw
            };
            let report = if incremental {
                match serde_json::from_slice::<sync::Update>(&raw) {
                    Ok(update)
                        if update.report.node_id == id
                            && update.revision.len() == 32
                            && update.revision.bytes().all(|b| b.is_ascii_hexdigit()) =>
                    {
                        let full = update.base.is_none();
                        let had_baseline = baseline.is_some();
                        let reason = update.reset_reason.clone();
                        let report = sync::Remote::apply(&mut baseline, update);
                        if full && report.is_some() {
                            crate::log::transition(
                                "info",
                                "hub.process_links.resync",
                                serde_json::json!({"node_id":id,"reason":reason,
                                    "had_baseline":had_baseline,"bytes":raw.len()}),
                            );
                        } else if report.is_none() {
                            crate::log::warn(
                                "hub.process_links.invalid_delta",
                                serde_json::json!({"node_id":id}),
                            );
                        }
                        report
                    }
                    _ => {
                        crate::log::warn(
                            "hub.process_links.invalid_update",
                            serde_json::json!({"node_id":id}),
                        );
                        baseline = None;
                        None
                    }
                }
            } else {
                // Old nodes and temporary collector fallbacks return a normal full
                // report. Keep the transport baseline for collector recovery only.
                serde_json::from_slice::<process_links::Report>(&raw)
                    .ok()
                    .filter(|report| report.node_id == id)
            };
            (
                baseline,
                report.map(|report| (report, incremental, pending)),
            )
        })
        .await
        .unwrap_or((None, None))
}

fn confirmed(report: &process_links::Report, published: &process_links::Published) -> bool {
    let bindings: BTreeMap<_, _> = report
        .bindings
        .iter()
        .map(|binding| (&binding.process, binding))
        .collect();
    published.links.iter().all(|link| {
        bindings.get(&link.process).is_some_and(|binding| {
            binding.initiator.as_ref().is_some_and(|initiator| {
                initiator.node_id == link.session.node_id
                    && initiator.source == link.session.source
                    && initiator.sid == link.session.sid
            }) && link.launch_chain.iter().all(|launch| {
                binding
                    .launch_chain
                    .iter()
                    .any(|known| known.process == launch.process)
            })
        })
    })
}
