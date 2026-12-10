// ─── secrets.rs ───────────────────────────────────────────────────────────────
// API keys and tokens: process environment first, then a `.env` file in the
// working directory.  Values are looked up at call time and must never be
// copied into `AppState` — it is served by the HTTP API and written to
// session / project files.

/// Parse dotenv text into `(name, value)` pairs.  Skips blank lines and `#`
/// comments, accepts an `export ` prefix and one pair of surrounding quotes.  Pure.
pub fn parse_dotenv(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            let (name, value) = line.split_once('=')?;
            let value = value.trim();
            let value = ['"', '\'']
                .iter()
                .find_map(|q| value.strip_prefix(*q)?.strip_suffix(*q))
                .unwrap_or(value);
            Some((name.trim().to_string(), value.to_string()))
        })
        .collect()
}

/// Resolve `name`: the environment value wins, then the last matching
/// `.env` entry.  An empty value counts as unset.  Pure.
pub fn lookup(name: &str, env: Option<String>, dotenv: &str) -> Option<String> {
    env.filter(|v| !v.is_empty()).or_else(|| {
        parse_dotenv(dotenv)
            .into_iter()
            .rev()
            .find(|(key, value)| key == name && !value.is_empty())
            .map(|(_, value)| value)
    })
}

/// Look up a secret by variable name (environment, then `./.env`).
pub fn get(name: &str) -> Option<String> {
    lookup(
        name,
        std::env::var(name).ok(),
        &std::fs::read_to_string(".env").unwrap_or_default(),
    )
}
