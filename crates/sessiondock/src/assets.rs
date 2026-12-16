//! Startup snapshot of regular frontend files. Requests never walk the disk.
//! In-root aliases are resolved at load. HTML pages receive mode, hostname, build and
//! capabilities; stylesheets receive the build for their `?v=` font URLs; other assets
//! use the build ETag. A non-HTML request whose `?v=` equals the build is immutable
//! (one year), so revisits fetch only the page and the API; any other asset request
//! revalidates (`no-cache` + ETag). GET and HEAD only; `files.html` with `open=1`
//! redirects to `file.html`. This is not a dynamic static-file server.
//! The hub binary serves the same snapshot in `Mode::Hub` (`__SESSIONDOCK_MODE__`
//! `hub`, hostname `SessionDock`, storage namespace `sessiondock.hub.<path>.`).
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::Path,
    time::SystemTime,
};

use axum::{
    body::{Body, Bytes},
    extract::{OriginalUri, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};

use crate::state::AppState;

pub struct Assets {
    pub build: String,
    entries: BTreeMap<String, Asset>,
}

/// Which service serves the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Local,
    Hub,
}

/// The hub page brand (the SessionDock hub carries its own name).
pub const HUB_HOSTNAME: &str = "SessionDock";
/// The page's localStorage prefix in hub mode; the served path is appended
/// in the browser (`sessiondock.hub.<location.pathname>.`);
/// `sessiondock.hub.<path>.` distinguishes hubs mounted at different paths.
pub const HUB_STORAGE_NAMESPACE: &str = "sessiondock.hub.";

const GZIP_MIN_BYTES: usize = 1024;

struct Asset {
    body: Bytes,
    gzip: Option<Bytes>,
    content_type: String,
    html: bool,
}

fn is_compressible_type(content_type: &str) -> bool {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    mime.starts_with("text/")
        || matches!(
            mime.as_str(),
            "application/javascript"
                | "text/javascript"
                | "application/json"
                | "application/x-ndjson"
                | "image/svg+xml"
        )
}

fn precompress_gzip(data: &[u8], content_type: &str) -> Option<Bytes> {
    if data.len() <= GZIP_MIN_BYTES || !is_compressible_type(content_type) {
        return None;
    }
    let mut encoder = flate2::write::GzEncoder::new(
        Vec::with_capacity(data.len() / 2),
        flate2::Compression::default(),
    );
    encoder.write_all(data).ok()?;
    let compressed = encoder.finish().ok()?;
    (compressed.len() < data.len()).then(|| compressed.into())
}

/// True when the request's `Accept-Encoding` permits `gzip` (`q > 0`).
pub(crate) fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| {
            value.split(',').any(|item| {
                let mut parts = item.split(';');
                let coding = parts.next().unwrap_or("").trim();
                if !coding.eq_ignore_ascii_case("gzip") && !coding.eq_ignore_ascii_case("x-gzip") {
                    return false;
                }
                !parts.any(|param| {
                    param
                        .trim()
                        .strip_prefix("q=")
                        .or_else(|| param.trim().strip_prefix("Q="))
                        .and_then(|q| q.trim().parse::<f32>().ok())
                        .is_some_and(|q| q <= 0.0)
                })
            })
        })
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

impl Assets {
    /// Snapshot frontend files and in-root aliases at startup.
    pub fn load(root: &Path, hostname: &str, capabilities: &serde_json::Value) -> io::Result<Self> {
        Self::load_mode(root, hostname, capabilities, Mode::Local)
    }

    /// `load` for either service; in hub mode the hostname is `SessionDock` and
    /// a namespace script appends the page path to the storage prefix.
    pub fn load_mode(
        root: &Path,
        hostname: &str,
        capabilities: &serde_json::Value,
        mode: Mode,
    ) -> io::Result<Self> {
        let root = root.canonicalize()?;
        let mut raw = BTreeMap::<String, Vec<u8>>::new();
        let mut modified = SystemTime::UNIX_EPOCH;
        fn collect(
            root: &Path,
            dir: &Path,
            ancestors: &mut Vec<std::path::PathBuf>,
            raw: &mut BTreeMap<String, Vec<u8>>,
            modified: &mut SystemTime,
        ) -> io::Result<()> {
            let resolved = dir.canonicalize()?;
            if !resolved.starts_with(root) || ancestors.contains(&resolved) {
                return Ok(());
            }
            ancestors.push(resolved);
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let path = entry.path();
                let resolved = match path.canonicalize() {
                    Ok(path) => path,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error),
                };
                if !resolved.starts_with(root) {
                    continue;
                }
                let metadata = fs::metadata(&resolved)?;
                if metadata.is_dir() {
                    collect(root, &path, ancestors, raw, modified)?;
                } else if metadata.is_file() {
                    *modified = (*modified).max(metadata.modified()?);
                    let data = fs::read(&resolved)?;
                    let name = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    raw.insert(format!("/{name}"), data);
                }
            }
            ancestors.pop();
            Ok(())
        }
        collect(&root, &root, &mut Vec::new(), &mut raw, &mut modified)?;
        if !raw.contains_key("/index.html") {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "frontend index.html missing",
            ));
        }
        // Releases carry a UTC date version. Local development uses the latest
        // asset modification time so edits invalidate cached assets after restart.
        let build = raw
            .remove("/release-version.txt")
            .map(|value| String::from_utf8_lossy(&value).trim().to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| {
                format!(
                    "dev-{}",
                    modified
                        .duration_since(SystemTime::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos()
                )
            });
        let (mode_name, hostname) = match mode {
            Mode::Local => ("local", hostname),
            Mode::Hub => ("hub", HUB_HOSTNAME),
        };
        let mut injection = format!(
            "<meta name=\"sessiondock-mode\" content=\"{mode_name}\">\n<meta name=\"sessiondock-capabilities\" content=\"{}\">",
            escape_html(&capabilities.to_string())
        );
        if mode == Mode::Hub {
            // Hub storage is keyed on `location.pathname`; the snapshot
            // cannot know the mount path, so the page completes the prefix
            // before the theme script and capabilities.js read it.
            injection.push_str(&format!(
                "\n<script>(()=>{{const m=document.querySelector('meta[name=\"sessiondock-capabilities\"]');try{{const c=JSON.parse(m.content);c.storage_namespace={}+location.pathname+'.';m.content=JSON.stringify(c);}}catch{{}}}})();</script>",
                serde_json::Value::String(HUB_STORAGE_NAMESPACE.to_string())
            ));
        }
        let marker = format!("<meta name=\"sessiondock-mode\" content=\"{mode_name}\">");
        let entries = raw
            .into_iter()
            .map(|(path, mut data)| {
                let html = matches!(
                    path.as_str(),
                    "/index.html"
                        | "/files.html"
                        | "/file.html"
                        | "/session-info.html"
                        | "/quotas.html"
                );
                if html {
                    data = String::from_utf8_lossy(&data)
                        .replace("__SESSIONDOCK_MODE__", mode_name)
                        .replace("__SESSIONDOCK_HOSTNAME__", &escape_html(hostname))
                        .replace("__SESSIONDOCK_ASSET_VERSION__", &build)
                        .replace(&marker, &injection)
                        .into_bytes();
                } else if path.ends_with(".css")
                    || matches!(path.as_str(), "/grid/facade.js" | "/grid/model.js")
                {
                    // typography.css and ES module entrypoints version their sub-resource
                    // URLs the same way the pages version their scripts, so fonts and
                    // module graphs are immutable-cacheable too.
                    data = String::from_utf8_lossy(&data)
                        .replace("__SESSIONDOCK_ASSET_VERSION__", &build)
                        .into_bytes();
                }
                let mut content_type = mime_guess::from_path(&path)
                    .first_or_octet_stream()
                    .to_string();
                if content_type.starts_with("text/") || content_type == "application/javascript" {
                    content_type.push_str("; charset=utf-8");
                }
                let gzip = precompress_gzip(&data, &content_type);
                (
                    path,
                    Asset {
                        body: data.into(),
                        gzip,
                        content_type,
                        html,
                    },
                )
            })
            .collect();
        Ok(Self { build, entries })
    }
}

pub async fn serve(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    serve_asset(&state.assets, &uri, &method, &headers)
}

/// One snapshot entry as a response; the hub's dispatcher calls this for
/// every GET outside `/api/`.
pub fn serve_asset(
    assets: &Assets,
    uri: &axum::http::Uri,
    method: &Method,
    headers: &HeaderMap,
) -> Response {
    if *method != Method::GET && *method != Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let path = if uri.path() == "/" {
        "/index.html"
    } else {
        uri.path()
    };
    if path == "/files.html"
        && uri
            .query()
            .unwrap_or("")
            .split('&')
            .any(|part| part == "open=1")
    {
        return (
            StatusCode::SEE_OTHER,
            [(
                header::LOCATION,
                format!("file.html?{}", uri.query().unwrap_or("")),
            )],
        )
            .into_response();
    }
    let Some(asset) = assets.entries.get(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let etag = format!("\"{}\"", assets.build);
    // Pages embed `?v=<build>` in every asset URL; a matching request can be
    // cached forever because a new build changes the URL. Stale or missing
    // versions keep revalidating.
    let versioned = !asset.html
        && uri
            .query()
            .unwrap_or("")
            .split('&')
            .any(|part| part.strip_prefix("v=") == Some(assets.build.as_str()));
    // A compressing reverse proxy (nginx gzip) downgrades the ETag to a weak
    // `W/"build"`, and that is what the browser sends back; the snapshot is
    // byte-identical per build, so weak and strong validators both match.
    let cached = !asset.html
        && headers
            .get(header::IF_NONE_MATCH)
            .and_then(|h| h.to_str().ok())
            .is_some_and(|value| {
                value.split(',').any(|candidate| {
                    let candidate = candidate.trim();
                    candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == etag
                })
            });
    let use_gzip = asset.gzip.is_some() && accepts_gzip(headers);
    let mut response = if cached {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let selected = if use_gzip {
            asset.gzip.as_ref().unwrap()
        } else {
            &asset.body
        };
        let mut response = Body::from(if *method == Method::HEAD {
            Bytes::new()
        } else {
            selected.clone()
        })
        .into_response();
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, selected.len().into());
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, asset.content_type.parse().unwrap());
        if use_gzip {
            response
                .headers_mut()
                .insert(header::CONTENT_ENCODING, "gzip".parse().unwrap());
        }
        response
    };
    if asset.gzip.is_some() {
        response
            .headers_mut()
            .insert(header::VARY, "Accept-Encoding".parse().unwrap());
    }
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        if asset.html {
            "no-store"
        } else if versioned {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        }
        .parse()
        .unwrap(),
    );
    let response_etag = if use_gzip { format!("W/{etag}") } else { etag };
    response
        .headers_mut()
        .insert(header::ETAG, response_etag.parse().unwrap());
    response
}
