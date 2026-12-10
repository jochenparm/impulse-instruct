// ─── llm/json_repair.rs ──────────────────────────────────────────────────────
// JSON repair for model replies: a reply may wrap its object in a code fence
// or prose, or stop mid-object at the token limit.  `repair_json` tries a
// clean parse, then the first complete value from the first `{`, then
// closing the brackets left open.

/// Parse `s` as JSON; if that fails, attempt bracket-closing repair.
pub fn repair_json(s: &str) -> Option<serde_json::Value> {
    // Fast path — valid JSON
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(s) {
        return Some(v);
    }

    // Cloud models may wrap the object in a code fence or prose: take the
    // first complete JSON value that starts at the first `{`.
    if let Some(start) = s.find('{')
        && let Some(Ok(v)) = serde_json::Deserializer::from_str(&s[start..])
            .into_iter::<serde_json::Value>()
            .next()
    {
        return Some(v);
    }

    log::warn!("JSON parse failed - attempting repair (truncated/malformed output)");

    // Build a repaired candidate by closing unclosed brackets.
    let mut attempt = s.trim_end_matches([',', ' ', '\n', '\r', ':']).to_string();

    // Count unclosed nesting levels (ignore chars inside strings).
    let (mut obj_depth, mut arr_depth) = (0i32, 0i32);
    let mut in_str = false;
    let mut esc = false;
    for c in attempt.chars() {
        if esc {
            esc = false;
            continue;
        }
        if c == '\\' && in_str {
            esc = true;
            continue;
        }
        if c == '"' {
            in_str = !in_str;
            continue;
        }
        if !in_str {
            match c {
                '{' => obj_depth += 1,
                '}' => obj_depth -= 1,
                '[' => arr_depth += 1,
                ']' => arr_depth -= 1,
                _ => {}
            }
        }
    }
    // Close in reverse order: arrays first, then objects
    for _ in 0..arr_depth.max(0) {
        attempt.push(']');
    }
    for _ in 0..obj_depth.max(0) {
        attempt.push('}');
    }

    serde_json::from_str::<serde_json::Value>(&attempt).ok()
}

/// Split a `<think>…</think>` block from the front of a model response.
/// Returns `(thinking_text, remainder)`.  If no block is present, thinking is
/// None and the whole string is returned as remainder.
pub fn split_thinking(s: &str) -> (Option<String>, String) {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix("<think>")
        && let Some(end) = rest.find("</think>")
    {
        let thinking = rest[..end].trim().to_string();
        let after = rest[end + "</think>".len()..].trim().to_string();
        return (Some(thinking).filter(|t| !t.is_empty()), after);
    }
    (None, s.to_string())
}
