//! Agy can persist input before emitting its headless user_input notification.
use super::{Data, Live, Turn, is_control_input, project, transport::ProcessConfig};
use crate::sdk_message_time::MessageTime;
use crate::sessions::agy::steps::bytes_field;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path, time::Duration};

fn unbound(item: &Value) -> bool {
    item["role"] == "user" && item["native_id"].is_null() && item["status"] != "unknown"
}

pub(super) fn project_user(
    data: &mut Data,
    turn: &Turn,
    step: &Value,
    native_id: &str,
    time: &MessageTime,
) {
    let claimed = data
        .items
        .iter()
        .position(|item| item["role"] == "user" && item["native_id"] == native_id);
    let request = step["client_message_id"]
        .as_str()
        .filter(|id| !id.is_empty());
    let target = if let Some(request) = request {
        // A native request ID, including one read from SQLite, takes
        // precedence over a step tentatively bound by an unkeyed frame.
        data.items.iter().position(|item| {
            item["role"] == "user"
                && item["request_id"] == request
                && (item["native_id"] == native_id || unbound(item))
        })
    } else {
        claimed.or_else(|| {
            // The stdin echo may be absent from the replay. Its stored
            // checkpoint allows SQLite to identify it without consuming
            // the next control request's anonymous notification.
            if turn.recovering && turn.first_native_step.is_some() && !data.steers.is_empty() {
                return None;
            }
            data.items
                .iter()
                .position(|item| {
                    unbound(item) && (item["request_id"] == turn.id || is_control_input(item))
                })
                // Do not skip over an unbound FIFO continuation to a steer.
                .filter(|&index| data.items[index]["fifo_control"] != true)
        })
    };
    if let Some(index) = target {
        if let Some(other) = claimed.filter(|&other| other != index) {
            let request = &data.items[other]["request_id"];
            let status = if *request == data.last_turn["id"] {
                data.last_turn["status"].clone()
            } else if request.as_str() == data.active.as_deref() {
                json!("running")
            } else {
                json!("queued")
            };
            let obsolete = data.items[other].as_object_mut().unwrap();
            for key in ["native_id", "native", "native_echo", "ts"] {
                obsolete.remove(key);
            }
            obsolete.insert("status".into(), status);
        }
        let item = &mut data.items[index];
        let mut evidence = step.clone();
        if request.is_none() && item["native"]["client_message_id"].is_string() {
            evidence["client_message_id"] = item["native"]["client_message_id"].clone();
        }
        time.stamp(item);
        item["native_id"] = json!(native_id);
        item["native"] = evidence;
        item["native_echo"] = json!(true);
        item["status"] = json!("accepted");
    }
}

pub(super) fn pending(live: &Live, turn: Option<&Turn>) -> bool {
    live.data.lock().unwrap().items.iter().any(|item| {
        unbound(item)
            && (is_control_input(item)
                || turn.is_some_and(|turn| {
                    turn.first_native_step.is_some() && item["request_id"] == turn.id
                }))
    })
}

fn read_steps(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::ZERO)?;
    Ok(db)
}

pub(super) async fn first_native_step(process: &ProcessConfig, live: &Live) -> Option<u64> {
    let path = process.native_path(&live.sid);
    tokio::task::spawn_blocking(move || {
        read_steps(&path)?.query_row("SELECT COALESCE(MAX(idx) + 1, 0) FROM steps", [], |row| {
            row.get(0)
        })
    })
    .await
    .ok()?
    .ok()
}

pub(super) async fn compacted_since(process: &ProcessConfig, live: &Live, first: u64) -> bool {
    let path = process.native_path(&live.sid);
    // Agy's completed CONVERSATION_HISTORY step is a native compaction checkpoint.
    tokio::task::spawn_blocking(move || {
        read_steps(&path)?.query_row(
            "SELECT EXISTS(SELECT 1 FROM steps WHERE idx>=?1 AND step_type=23 AND status=3)",
            [first],
            |row| row.get(0),
        )
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or(false)
}

// The native uncompressed CascadeStep stores UserInput at field 19, whose
// fields 2 and 19 are userResponse and clientMessageId (Agy 1.5.9).
pub(super) async fn refresh(process: &ProcessConfig, live: &Live, turn: &Turn) {
    let (controls, stdin) = {
        let data = live.data.lock().unwrap();
        let controls: HashMap<String, bool> = data
            .items
            .iter()
            .filter(|item| is_control_input(item))
            .filter_map(|item| Some((item["request_id"].as_str()?.to_owned(), unbound(item))))
            .collect();
        let stdin = turn.first_native_step.filter(|_| {
            data.items
                .iter()
                .any(|item| unbound(item) && item["request_id"] == turn.id)
        });
        (controls, stdin)
    };
    let pending_controls = controls.values().any(|&pending| pending);
    if !pending_controls && stdin.is_none() {
        return;
    }
    let path = process.native_path(&live.sid);
    let stdin = stdin.map(|first| (first, turn.id.clone(), turn.text.clone()));
    let matches = tokio::task::spawn_blocking(move || -> Option<Vec<(u64, String)>> {
        let db = read_steps(&path).ok()?;
        let first = if pending_controls { 0 } else { stdin.as_ref()?.0 };
        let mut query = db.prepare("SELECT idx, step_payload FROM steps WHERE idx>=?1 AND step_type=14 AND status=3 AND step_format=0 AND step_payload IS NOT NULL").ok()?;
        let rows = query.query_map([first], |row| Ok((row.get::<_, u64>(0)?, row.get::<_, Vec<u8>>(1)?))).ok()?;
        let mut found = Vec::new();
        let mut stdin_step = None;
        let mut ambiguous = false;
        for row in rows {
            let (index, payload) = row.ok()?;
            let Some(user) = bytes_field(&payload, 19) else { continue; };
            let client_id = bytes_field(user, 19).and_then(|id| std::str::from_utf8(id).ok());
            if let Some((request, pending)) = client_id.and_then(|id| controls.get_key_value(id)) {
                if *pending {
                    found.push((index, request.clone()));
                }
            } else if let Some((first, _, text)) = &stdin
                && index >= *first
                && bytes_field(user, 2) == Some(text.as_bytes())
            {
                // The stdin frame carries no request ID, and Agy can generate
                // its own clientMessageId. Require a unique exact input match
                // after the pre-send checkpoint, including after index reuse.
                ambiguous |= stdin_step.replace(index).is_some();
            }
        }
        if !ambiguous && let (Some(index), Some((_, request, _))) = (stdin_step, stdin) {
            found.push((index, request));
        }
        Some(found)
    }).await.ok().flatten().unwrap_or_default();
    for (index, request) in matches {
        project(
            live,
            turn,
            &json!({"step_index":index,"step_type":"user_input",
            "state":"DONE","client_message_id":request}),
            None,
        );
    }
}
