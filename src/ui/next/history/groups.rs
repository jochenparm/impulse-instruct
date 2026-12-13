//! Reduce only what the strip paints. Every row still belongs to the history
//! menu and every edit remains an individual Undo step.
use super::{Author, RECENT, Step};
use std::ops::Range;

/// History retains labels, including labels supplied by API clients. Only
/// recognise setup at the start of the line, never later work with that name.
fn setup(step: &Step) -> bool {
    if step.author != Author::Api {
        return false;
    }
    let label = step.label.strip_prefix("API: ").unwrap_or(&step.label);
    let mut words = label.split_ascii_whitespace();
    let Some(first) = words.next() else {
        return false;
    };
    first.eq_ignore_ascii_case("setup")
        || first.eq_ignore_ascii_case("set")
            && words
                .next()
                .is_some_and(|next| next.eq_ignore_ascii_case("up"))
}

fn kind(label: &str) -> Option<&'static str> {
    match label {
        "Draw note"
        | "Stamp chord"
        | "Edit piano roll"
        | "Paint steps"
        | "Edit selected notes"
        | "Duplicate notes"
        | "Transpose notes"
        | "Resize notes"
        | "Move notes"
        | "Quantize notes"
        | "Remove selected notes" => Some("note edits"),
        "Add clip" => Some("clips drawn"),
        "Set tempo" => Some("tempo changes"),
        "Set swing" => Some("swing changes"),
        s if s.starts_with("set the tempo to ") && s.ends_with(" BPM") => Some("tempo changes"),
        s if s.starts_with("set the swing to ") => Some("swing changes"),
        s if s.starts_with("set the colour of ") => Some("colour changes"),
        _ => None,
    }
}

pub(super) fn caption(label: &str, count: usize) -> String {
    match (count, kind(label)) {
        (1, _) => label.to_owned(),
        (_, Some(kind)) => format!("{count} {kind}"),
        _ => format!("{count} × {label}"),
    }
}

/// Keep the current chip and as many following chips as fit, filling any
/// room on the left with earlier edits. Only walk the groups we display.
pub(super) fn visible(
    steps: &[Step],
    cursor: usize,
    marked: impl Fn(u64) -> bool,
) -> Vec<Range<usize>> {
    let first = steps
        .iter()
        .take_while(|s| setup(s) && !marked(s.id))
        .count();
    let cursor = cursor.max(first);
    let join = |a: &Step, b: &Step| {
        a.author == b.author
            && !matches!(a.author, Author::Agent(_))
            && (a.label == b.label || kind(&a.label).is_some_and(|k| Some(k) == kind(&b.label)))
            && !marked(a.id)
            && !marked(b.id)
    };
    // Never combine applied and undone steps, even in the middle of a run.
    let mut groups = Vec::with_capacity(RECENT);
    let mut start = cursor;
    let room = RECENT - usize::from(cursor > first);
    for group in steps[cursor..].chunk_by(join).take(room) {
        groups.push(start..start + group.len());
        start += group.len();
    }
    let mut end = cursor;
    for group in steps[first..cursor]
        .chunk_by(join)
        .rev()
        .take(RECENT - groups.len())
    {
        groups.insert(0, end - group.len()..end);
        end -= group.len();
    }
    groups
}
