//! Small helpers every part of prq uses: cutting text, writing JSON, and where state files live.

/// Cuts `s` to at most `n` characters, marking a cut with an ellipsis.
pub fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    s.chars().take(n - 1).chain(std::iter::once('…')).collect()
}

pub fn to_json<T: serde::Serialize>(v: &T) -> Result<String, String> {
    serde_json::to_string(v).map_err(|e| e.to_string())
}

/// A file under `~/.local/state/prq/`.
pub fn state_file(name: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    format!("{home}/.local/state/prq/{name}")
}
