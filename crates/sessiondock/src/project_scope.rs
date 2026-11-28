use serde_json::Value;

/// The embedded view uses lexical directory boundaries, without resolving
/// filesystem paths. This scope narrows the normal authenticated read.
pub(crate) struct ProjectScope(String);

impl ProjectScope {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let path = value.trim().trim_end_matches('/');
        let parts = path.strip_prefix('/')?;
        if parts.split('/').any(|part| matches!(part, "" | "." | "..")) {
            return None;
        }
        Some(Self(path.to_owned()))
    }

    pub(crate) fn from_query(query: &str) -> Option<Self> {
        crate::hub::proxy::parse_qs(query)
            .get("project")
            .and_then(|values| values.first())
            .and_then(|value| Self::parse(value))
    }

    pub(crate) fn path(&self) -> &str {
        &self.0
    }

    pub(crate) fn contains(&self, path: &str) -> bool {
        let path = path.trim_end_matches('/');
        path == self.0
            || path
                .strip_prefix(&self.0)
                .is_some_and(|tail| tail.starts_with('/'))
    }

    pub(crate) fn retain_rows(&self, data: &mut Value, fields: &[&str]) {
        for field in fields {
            if let Some(rows) = data.get_mut(field).and_then(Value::as_array_mut) {
                rows.retain(|row| row["cwd"].as_str().is_some_and(|path| self.contains(path)));
            }
        }
    }
}
