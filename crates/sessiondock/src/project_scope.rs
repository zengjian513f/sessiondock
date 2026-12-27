use serde_json::Value;

/// The embedded view uses lexical directory boundaries, without resolving
/// filesystem paths. This scope narrows the normal authenticated read.
pub(crate) struct ProjectScope {
    path: String,
    windows: bool,
}

fn valid_parts(parts: &str) -> bool {
    !parts.split('/').any(|part| matches!(part, "" | "." | ".."))
}

// The Hub may be running on Unix even for a Windows project. Do not use
// host-specific Path components here. Keep this in sync with project-view.js.
fn windows_key(value: &str) -> Option<String> {
    if !value.starts_with("//")
        && !value.starts_with(r"\\")
        && value.as_bytes().get(1) != Some(&b':')
    {
        return None;
    }
    let mut path = value
        .trim_end_matches(['/', '\\'])
        .replace('\\', "/")
        .to_lowercase();
    if path.starts_with("//?/unc/") {
        path.replace_range(.."//?/unc/".len(), "//");
    } else if let Some(drive) = path.strip_prefix("//?/") {
        if drive.starts_with("//") {
            return None;
        }
        path.replace_range(.."//?/".len(), "");
    }
    let parts = if let Some(unc) = path.strip_prefix("//") {
        let (server, _) = unc.split_once('/')?;
        if server.contains('?') {
            return None;
        }
        unc
    } else if path.as_bytes().first()?.is_ascii_alphabetic() {
        path[1..].strip_prefix(":/")?
    } else {
        return None;
    };
    valid_parts(parts).then_some(path)
}

impl ProjectScope {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        if value.starts_with('/') && !value.starts_with("//") {
            let path = value.trim_end_matches('/');
            return valid_parts(path.strip_prefix('/')?).then(|| Self {
                path: path.to_owned(),
                windows: false,
            });
        }
        windows_key(value).map(|path| Self {
            path,
            windows: true,
        })
    }

    pub(crate) fn from_query(query: &str) -> Option<Self> {
        crate::hub::proxy::parse_qs(query)
            .get("project")
            .and_then(|values| values.first())
            .and_then(|value| Self::parse(value))
    }

    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    pub(crate) fn contains(&self, path: &str) -> bool {
        let within = |candidate: &str| {
            candidate == self.path
                || candidate
                    .strip_prefix(&self.path)
                    .is_some_and(|tail| tail.starts_with('/'))
        };
        if self.windows {
            windows_key(path).is_some_and(|key| within(&key))
        } else {
            within(path.trim_end_matches('/'))
        }
    }

    /// Preserve the shared full reply and copy only rows belonging to
    /// this project when the upstream returned a broader collection.
    pub(crate) fn filtered_reply(&self, data: &Value, fields: &[&str]) -> Option<Value> {
        let object = data.as_object()?;
        let matches = |row: &Value| row["cwd"].as_str().is_some_and(|path| self.contains(path));
        if fields
            .iter()
            .filter_map(|key| object.get(*key)?.as_array())
            .all(|rows| rows.iter().all(&matches))
        {
            return None;
        }
        let object = object
            .iter()
            .map(|(key, value)| {
                let projected = if fields.contains(&key.as_str())
                    && let Some(rows) = value.as_array()
                {
                    Value::Array(rows.iter().filter(|row| matches(row)).cloned().collect())
                } else {
                    value.clone()
                };
                (key.clone(), projected)
            })
            .collect();
        Some(Value::Object(object))
    }
    pub(crate) fn retain_rows(&self, data: &mut Value, fields: &[&str]) {
        for field in fields {
            if let Some(rows) = data.get_mut(field).and_then(Value::as_array_mut) {
                rows.retain(|row| row["cwd"].as_str().is_some_and(|path| self.contains(path)));
            }
        }
    }
}
