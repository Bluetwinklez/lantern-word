//! Guard the production display surfaces without banning compatibility identifiers or notices.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const ENGLISH_CATALOG: &str = include_str!("../locales/en/lantern-word.tsv");

const BANNED_FEATURE_NAMES: &[&str] = &["SmartArt", "WordArt"];
const BANNED: &[&str] = &[
    "word document",
    "word documents",
    "word template",
    "word templates",
    "word 20",
    "office 20",
    "microsoft",
    "word xml",
    "word sources",
    "word file",
    "word packages",
    "word bibliography",
    "word's",
];
const ALLOWED: &[&str] = &["SmartArt Design"];
const ROOTS: &[&str] = &["src", "../engine/src/cmd", "../../apps/lantern-word-cli/src", "../mcp/src/server.rs"];

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn banned_display(text: &str) -> bool {
    if ALLOWED.contains(&text) || text.strip_prefix("SmartArt Design › ").is_some_and(|group| !banned_display(group)) {
        return false;
    }
    if BANNED_FEATURE_NAMES.iter().any(|&banned| {
        text.match_indices(banned)
            .any(|(at, _)| !text[..at].chars().next_back().is_some_and(is_word) && !text[at + banned.len()..].chars().next().is_some_and(is_word))
    }) {
        return true;
    }

    let text = text.to_ascii_lowercase();
    BANNED.iter().any(|&banned| {
        text.match_indices(banned).any(|(at, _)| {
            let before = &text[..at];
            let after = &text[at + banned.len()..];
            let own_name = matches!(banned, "word document" | "word documents" | "word's")
                && before.strip_suffix("lantern ").is_some_and(|prefix| !prefix.chars().next_back().is_some_and(is_word));
            // The version prefixes also match full years, such as "Office 2003".
            !own_name && !before.chars().next_back().is_some_and(is_word) && (banned.ends_with(" 20") || !after.chars().next().is_some_and(is_word))
        })
    })
}

// Read ordinary and raw Rust string literals, ignoring comments. No compiler dependency is
// needed, so this guard can also run by itself when a full application build is unavailable.
#[allow(clippy::cognitive_complexity)] // This small test-only lexer keeps raw-string/comment state together.
fn scan_literals(source: &str, mut visit: impl FnMut(String, bool, bool, &[char])) {
    let chars: Vec<char> = source.chars().collect();
    let mut at = 0;
    let mut test_module = false;
    let mut test_depth = 0_usize;
    // The last significant token sequence: `tl`, `tl!`, or `tl!(` (any macro delimiter).
    let mut macro_prefix = 0;
    while at < chars.len() {
        if chars.get(at..at + 12) == Some(&['#', '[', 'c', 'f', 'g', '(', 't', 'e', 's', 't', ')', ']']) {
            at += 12;
            let rest: String = chars[at..].iter().collect();
            if rest.trim_start().starts_with("mod ") {
                test_module = true;
            }
            macro_prefix = 0;
        } else if chars.get(at..at + 2) == Some(&['/', '/']) {
            while at < chars.len() && chars[at] != '\n' {
                at += 1;
            }
        } else if chars.get(at..at + 2) == Some(&['/', '*']) {
            at += 2;
            let mut depth = 1;
            while at < chars.len() && depth > 0 {
                if chars.get(at..at + 2) == Some(&['/', '*']) {
                    depth += 1;
                    at += 2;
                } else if chars.get(at..at + 2) == Some(&['*', '/']) {
                    depth -= 1;
                    at += 2;
                } else {
                    at += 1;
                }
            }
        } else if chars[at] == 'r' && matches!(chars.get(at + 1), Some('"' | '#')) {
            let start = at;
            at += 1;
            while chars.get(at) == Some(&'#') {
                at += 1;
            }
            let hashes = at - start - 1;
            if chars.get(at) != Some(&'"') {
                macro_prefix = 0;
                continue;
            }
            at += 1;
            let begin = at;
            while at < chars.len() {
                if chars[at] == '"' && (1..=hashes).all(|n| chars.get(at + n) == Some(&'#')) {
                    break;
                }
                at += 1;
            }
            if !test_module {
                visit(chars[begin..at].iter().collect(), macro_prefix == 3, true, &chars[begin..at]);
            }
            at += 1 + hashes;
            macro_prefix = 0;
        } else if chars[at] == '"' {
            at += 1;
            let begin = at;
            let mut text = String::new();
            while at < chars.len() {
                let c = chars[at];
                at += 1;
                if c == '"' {
                    break;
                }
                if c == '\\' && at < chars.len() {
                    text.push(chars[at]);
                    at += 1;
                } else {
                    text.push(c);
                }
            }
            if !test_module {
                visit(text, macro_prefix == 3, false, &chars[begin..at - 1]);
            }
            macro_prefix = 0;
        } else if chars[at] == '\'' && chars.get(at + 1) == Some(&'\\') && chars.get(at + 3) == Some(&'\'') {
            at += 4; // An escaped character literal must not start a string.
            macro_prefix = 0;
        } else if chars[at] == '\'' && chars.get(at + 2) == Some(&'\'') {
            at += 3; // A character literal such as '"', not the start of a string.
            macro_prefix = 0;
        } else if chars.get(at..at + 2) == Some(&['t', 'l'])
            && (at == 0 || !is_word(chars[at - 1]))
            && !chars.get(at + 2).copied().is_some_and(is_word)
        {
            macro_prefix = 1;
            at += 2;
        } else {
            macro_prefix = match (macro_prefix, chars[at]) {
                (1, '!') => 2,
                (2, '(' | '[' | '{') => 3,
                (prefix, c) if c.is_whitespace() => prefix,
                _ => 0,
            };
            if test_module {
                match chars[at] {
                    '{' => test_depth += 1,
                    '}' => {
                        test_depth = test_depth.saturating_sub(1);
                        if test_depth == 0 {
                            test_module = false;
                        }
                    }
                    ';' if test_depth == 0 => test_module = false,
                    _ => {}
                }
            }
            at += 1;
        }
    }
}

fn literals(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    scan_literals(source, |text, _, _, _| out.push(text));
    out
}

fn visit_sources(path: &Path, visit: &mut impl FnMut(&Path, &str)) {
    if path.is_dir() {
        for entry in std::fs::read_dir(path).expect("source directory") {
            let path = entry.expect("source entry").path();
            if path.file_name().is_some_and(|name| name == "tests") {
                continue;
            }
            visit_sources(&path, visit);
        }
    } else if path.extension().is_some_and(|ext| ext == "rs") {
        let name = path.file_name().expect("source filename").to_string_lossy();
        if name == "tests.rs" || name.ends_with("_tests.rs") || path.ends_with("src/i18n/audit.rs") {
            // i18n.rs includes audit only under cfg(test); it names legacy tabs to exercise them.
            return;
        }
        let source = std::fs::read_to_string(path).expect("UTF-8 Rust source");
        visit(path, &source);
    }
}

#[test]
fn production_display_names_stay_neutral() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut failures = Vec::new();
    for root in ROOTS {
        let path = base.join(root);
        assert!(path.exists(), "guard source root must exist: {}", path.display());
        visit_sources(&path, &mut |path, source| {
            for text in literals(source) {
                if banned_display(&text) {
                    failures.push(format!("{}: {text:?}", path.display()));
                }
            }
        });
    }
    for text in ENGLISH_CATALOG.lines().flat_map(|line| line.split('\t').skip(1)) {
        if banned_display(text) {
            failures.push(format!("locales/en/lantern-word.tsv: {text:?}"));
        }
    }
    assert!(failures.is_empty(), "Banned display names:\n{}", failures.join("\n"));
}

fn rust_string_escape(chars: &mut std::iter::Peekable<impl Iterator<Item = char>>) -> Option<char> {
    match chars.next().expect("Rust string escape") {
        'n' => Some('\n'),
        'r' => Some('\r'),
        't' => Some('\t'),
        '0' => Some('\0'),
        c @ ('\\' | '"' | '\'') => Some(c),
        'x' => {
            let digits: String = chars.take(2).collect();
            Some(char::from(u8::from_str_radix(&digits, 16).expect("Rust byte escape")))
        }
        'u' => {
            assert_eq!(chars.next(), Some('{'));
            let digits: String = chars.take_while(|&c| c != '}').filter(|&c| c != '_').collect();
            let scalar = u32::from_str_radix(&digits, 16).expect("Rust Unicode escape");
            Some(char::from_u32(scalar).expect("Unicode scalar"))
        }
        '\n' => {
            while chars.next_if(|c| matches!(*c, ' ' | '\t' | '\n' | '\r')).is_some() {}
            None
        }
        c => panic!("Unexpected Rust string escape: {c:?}"),
    }
}

fn catalog_key(raw: bool, literal: &[char]) -> String {
    let mut chars = literal.iter().copied().peekable();
    let mut key = String::new();
    while let Some(c) = chars.next() {
        let value = if !raw && c == '\\' { rust_string_escape(&mut chars) } else { Some(c) };
        match value {
            Some('\\') => key.push_str("\\\\"),
            Some('\n') => key.push_str("\\n"),
            Some('\r') => key.push_str("\\r"),
            Some('\t') => key.push_str("\\t"),
            Some(c) => key.push(c),
            None => (),
        }
    }
    key
}

fn missing_tl_keys(source: &str, keys: &BTreeSet<&str>) -> BTreeSet<String> {
    let mut missing = BTreeSet::new();
    scan_literals(source, |_, translated, raw, literal| {
        if translated {
            let key = catalog_key(raw, literal);
            if !keys.contains(key.as_str()) {
                missing.insert(key);
            }
        }
    });
    missing
}

#[test]
fn every_tl_literal_has_an_english_catalog_row() {
    let keys: BTreeSet<_> = ENGLISH_CATALOG
        .lines()
        .filter_map(|line| {
            let (source, translation) = line.strip_prefix('\t')?.split_once('\t')?;
            (!source.is_empty() && !translation.is_empty()).then_some(source)
        })
        .collect();
    let base = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut failures = Vec::new();
    visit_sources(&base.join("src"), &mut |path, source| {
        for key in missing_tl_keys(source, &keys) {
            let relative = path.strip_prefix(base).expect("source under the UI crate");
            failures.push(format!("{}: {key}", relative.display()));
        }
    });
    failures.sort();
    assert!(failures.is_empty(), "Add English rows to locales/en/lantern-word.tsv:\n{}", failures.join("\n"));
}

#[test]
fn catalog_guard_reports_missing_rows() {
    let source = r###"
        // tl!("ignored")
        /* tl!("also ignored") */
        let _ = r#"tl!("not a macro")"#;
        let _ = tl!(dynamic);
        let _ = tl!("First\nSecond");
        let _ = crate::tl! /* comment */ [r#"Missing "label""#];
    "###;
    let keys = BTreeSet::from([r"First\nSecond"]);
    assert_eq!(missing_tl_keys(source, &keys), BTreeSet::from([String::from("Missing \"label\"")]));
    assert!(missing_tl_keys(source, &BTreeSet::from([r"First\nSecond", "Missing \"label\""])).is_empty());
}

#[test]
fn guard_distinguishes_labels_from_identifiers_and_comments() {
    for &name in BANNED_FEATURE_NAMES.iter().chain(BANNED) {
        assert!(banned_display(name), "{name}");
    }
    for name in ALLOWED {
        assert!(!banned_display(name), "{name}");
    }
    assert!(!banned_display("insertSmartArt"));
    assert!(!banned_display("wordArt.style"));
    assert!(!banned_display("SmartArt Design › Diagram Styles"));
    assert!(banned_display("SmartArt Design › WordArt Styles"));
    assert!(!banned_display("insert.smartArt"));
    assert_eq!(literals("// \"ignored\"\n/* \"ignored\" */ \"label\""), ["label"]);
    assert_eq!(literals("r#\"raw label\"#"), ["raw label"]);
}

#[test]
fn guard_rejects_branded_file_labels_and_help() {
    for text in [
        "Save as Word Template…",
        "Normal WORD DOCUMENT",
        "Open Word documents or Word templates.",
        "Office 2003 Default",
        "Word 2003 XML Document",
        "Compatible with Microsoft",
        "Save the Lantern Word document as a Word template.",
    ] {
        assert!(banned_display(text), "{text}");
    }
    for text in ["Lantern Word document (*.lword)", "Lantern Word's settings", "Office Open XML", "wordml2003", "office2003"] {
        assert!(!banned_display(text), "{text}");
    }
}

#[test]
fn guard_scans_production_after_test_only_items_and_parses_raw_labels() {
    let source = r###"#[cfg(test)] mod tests { let _ = "SmartArt"; }
        #[cfg(test)] use fixtures::Helper;
        fn production() { let _ = r#"WordArt"#; }
    "###;
    assert_eq!(literals(source), ["WordArt"]);
    assert!(literals(source).iter().any(|label| banned_display(label)));
    assert_eq!(literals("#[cfg(test)] mod tests; fn live() { let _ = \"SmartArt\"; }"), ["SmartArt"]);
}

#[test]
fn guard_skips_escaped_character_literals_without_hiding_labels() {
    let source = r#"let quote = '\"'; let label = "WordArt"; // "ignored""#;
    assert_eq!(literals(source), ["WordArt"]);
    assert!(literals(source).iter().any(|label| banned_display(label)));
    assert_eq!(literals(r#"let quote = '\"'; // "WordArt""#), Vec::<String>::new());
}
