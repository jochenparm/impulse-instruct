// ─── tests/secrets_tests.rs ───────────────────────────────────────────────────
// `.env` parsing and env-over-file precedence (src/secrets.rs).  Pure: the
// process environment is passed in, never mutated.

use crate::secrets::{lookup, parse_dotenv};

#[test]
fn parse_dotenv_handles_comments_export_quotes_and_crlf() {
    let text = "# comment\n\nA=1\r\nexport B = two \nC=\"quoted value\"\nD='single'\nE=x=y\nnot a pair\n  # indented comment\nF=\"unbalanced\n";
    let got = parse_dotenv(text);
    let want = [
        ("A", "1"),
        ("B", "two"),
        ("C", "quoted value"),
        ("D", "single"),
        ("E", "x=y"),
        ("F", "\"unbalanced"),
    ];
    let want: Vec<(String, String)> = want
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    assert_eq!(got, want);
}

#[test]
fn lookup_prefers_the_environment() {
    assert_eq!(
        lookup("K", Some("env".into()), "K=file").as_deref(),
        Some("env")
    );
    assert_eq!(lookup("K", None, "K=file").as_deref(), Some("file"));
}

#[test]
fn lookup_treats_empty_values_as_unset() {
    assert_eq!(
        lookup("K", Some(String::new()), "K=file").as_deref(),
        Some("file")
    );
    assert_eq!(lookup("K", Some(String::new()), "K=\n"), None);
    assert_eq!(lookup("K", None, "OTHER=1"), None);
}

#[test]
fn lookup_takes_the_last_definition_in_the_file() {
    assert_eq!(
        lookup("K", None, "K=first\nK=second").as_deref(),
        Some("second")
    );
}
