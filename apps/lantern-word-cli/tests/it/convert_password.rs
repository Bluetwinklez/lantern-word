// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! #7593: `convert` of a password-protected file writes an output that can't carry the password
//! plain, as the usage text says, and one that can still with the password.
use std::process::Command;
use lantern_word_doc::{Document, StoryRef};

#[test]
fn convert_writes_plain_only_what_cannot_carry_the_password() {
    let dir = std::env::temp_dir().join(format!("wc-convert-password-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("in.docx");
    lantern_word_engine::io::save_path_with(&input, &Document::from_text("Confidential memo"), Some("fixture-memo"), &Default::default()).unwrap();
    let convert = |out: &std::path::Path| {
        let run = Command::new(env!("CARGO_BIN_EXE_lantern-word-cli"))
            .arg("convert")
            .arg(&input)
            .arg(out)
            .env("LANTERN_WORD_PASSWORD", "fixture-memo")
            .output()
            .unwrap();
        assert!(run.status.success(), "{}: {}", out.display(), String::from_utf8_lossy(&run.stderr));
    };
    let txt = dir.join("out.txt");
    convert(&txt);
    assert!(std::fs::read_to_string(&txt).unwrap().contains("Confidential memo"));
    let docx = dir.join("out.docx");
    convert(&docx);
    let (doc, encrypted) = lantern_word_engine::io::open_path_with(&docx, Some("fixture-memo")).unwrap();
    assert!(encrypted && doc.plain_text(StoryRef::Body).contains("Confidential memo"));
    std::fs::remove_dir_all(dir).unwrap();
}
