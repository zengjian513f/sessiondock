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
