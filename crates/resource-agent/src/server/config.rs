use std::{collections::BTreeMap, fs, io, path::PathBuf};

pub(super) struct Config {
    pub(super) node_id: String,
    pub(super) uid: u32,
    pub(super) proc_root: PathBuf,
    pub(super) socket: PathBuf,
    pub(super) state: PathBuf,
    pub(super) events: bool,
    pub(super) io_events: bool,
    pub(super) memory_bandwidth: bool,
    pub(super) connection_retention_seconds: f64,
}

impl Config {
    pub(super) fn load() -> io::Result<Self> {
        let mut args = std::env::args().skip(1);
        let mut options = BTreeMap::new();
        while let Some(key) = args.next() {
            if key == "--help" {
                println!(
                    "resource-agent --node-id-file PATH --uid UID [--socket PATH] [--state PATH] [--proc-root PATH] [--events auto|off] [--io-events off|on (default off)] [--memory-bandwidth off|on (default off)] [--connection-retention-seconds SECONDS (default 86400)]\nLocal JSON-line API: health, report, resources, catalog, publish, probe (60-second lease). Never signals workloads or changes allocation; memory bandwidth uses monitor-only thread groups."
                );
                std::process::exit(0);
            }
            if ![
                "--node-id-file",
                "--uid",
                "--socket",
                "--state",
                "--proc-root",
                "--events",
                "--io-events",
                "--memory-bandwidth",
                "--connection-retention-seconds",
            ]
            .contains(&key.as_str())
            {
                return Err(io::Error::other(format!("unknown option {key}")));
            }
            options.insert(
                key,
                args.next()
                    .ok_or_else(|| io::Error::other("missing option value"))?,
            );
        }
        let node_file = options
            .get("--node-id-file")
            .ok_or_else(|| io::Error::other("--node-id-file required"))?;
        let node_id = fs::read_to_string(node_file)?.trim().to_owned();
        if node_id.len() != 32
            || !node_id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(io::Error::other("invalid node identity"));
        }
        let uid = options
            .get("--uid")
            .ok_or_else(|| io::Error::other("--uid required"))?
            .parse()
            .map_err(io::Error::other)?;
        let event_mode = options
            .get("--events")
            .map(String::as_str)
            .unwrap_or("auto");
        if !["auto", "off"].contains(&event_mode) {
            return Err(io::Error::other("events must be auto or off"));
        }
        let io_mode = options
            .get("--io-events")
            .map(String::as_str)
            .unwrap_or("off");
        if !["on", "off"].contains(&io_mode) {
            return Err(io::Error::other("io-events must be on or off"));
        }
        let bandwidth_mode = options
            .get("--memory-bandwidth")
            .map(String::as_str)
            .unwrap_or("off");
        if !["on", "off"].contains(&bandwidth_mode) {
            return Err(io::Error::other("memory-bandwidth must be on or off"));
        }
        let retention: f64 = options
            .get("--connection-retention-seconds")
            .cloned()
            .or_else(|| std::env::var("RESOURCE_AGENT_CONNECTION_RETENTION_SECONDS").ok())
            .map(|v| v.parse().map_err(io::Error::other))
            .transpose()?
            .unwrap_or(process_links::connections::DEFAULT_RETENTION_SECONDS);
        if !retention.is_finite() || retention <= 0.0 {
            return Err(io::Error::other(
                "connection retention must be finite and positive",
            ));
        }
        Ok(Self {
            connection_retention_seconds: retention,
            memory_bandwidth: bandwidth_mode == "on",
            io_events: io_mode == "on",
            node_id,
            uid,
            proc_root: options
                .get("--proc-root")
                .map_or_else(|| PathBuf::from("/proc"), PathBuf::from),
            socket: options
                .get("--socket")
                .map_or_else(process_links::agent::socket_path, PathBuf::from),
            state: options.get("--state").map_or_else(
                || PathBuf::from("/var/lib/resource-agent/state.json"),
                PathBuf::from,
            ),
            events: event_mode == "auto",
        })
    }
}
