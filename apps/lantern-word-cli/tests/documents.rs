// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! `lantern-word-cli run` with documents opened along the way: `file.new` and `file.open` open
//! another document and make it active, and `--save` saves the active one.

use std::path::Path;
use std::process::{Command, Output};

fn run(args: &[&str], out: &Path) -> Output {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_lantern-word-cli"));
    cli.arg("run").args(args).arg("--save").arg(out);
    cli.output().unwrap()
}

#[test]
fn run_saves_the_document_opened_last() {
    let dir = std::env::temp_dir().join(format!("lantern-word-cli-documents-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (src, out) = (dir.join("opened.txt"), dir.join("out.txt"));
    std::fs::write(&src, "Opened\n").unwrap();
    let open = format!(r#"file.open={{"path":{}}}"#, serde_json::json!(src.to_string_lossy()));

    // A script that starts a new document and types into it saves that document.
    let made = run(&["--template", "sample", "--cmd", "file.new", "--cmd", r#"text.insert={"text":"Fresh"}"#], &out);
    let fresh = std::fs::read_to_string(&out).unwrap_or_default();
    // A file opened after typing is what is saved; the typed document stays out of it.
    let opened = run(&["--template", "blank", "--cmd", r#"text.insert={"text":"Typed"}"#, "--cmd", &open, "--cmd", "caret.docEnd"], &out);
    let reopened = std::fs::read_to_string(&out).unwrap_or_default();
    // A run starts with one open document.
    let mut cli = Command::new(env!("CARGO_BIN_EXE_lantern-word-cli"));
    let listed = cli.args(["run", "--template", "sample", "--print", "--cmd", "view.switchWindows"]).output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    assert!(made.status.success(), "stderr: {}", String::from_utf8_lossy(&made.stderr));
    assert_eq!(fresh.trim(), "Fresh");
    assert!(opened.status.success(), "stderr: {}", String::from_utf8_lossy(&opened.stderr));
    assert_eq!(reopened.trim(), "Opened");
    assert!(listed.status.success(), "stderr: {}", String::from_utf8_lossy(&listed.stderr));
    let stdout = String::from_utf8_lossy(&listed.stdout);
    assert_eq!(stdout.matches("\"id\"").count(), 1, "{stdout}");
}

struct TempFile(std::path::PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn cli_converts_a_legacy_native_file_to_lantern_word_and_reads_it_back() {
    let stem = std::env::temp_dir().join(format!("lantern-word-cli-native-{}", std::process::id()));
    let source = TempFile(stem.with_extension("wcraft.json"));
    let target = TempFile(stem.with_extension("lword"));
    let doc = lantern_word_doc::Document::from_text("Legacy document");
    let original = serde_json::to_vec(&doc).unwrap();
    std::fs::write(&source.0, &original).unwrap();

    let cli = || Command::new(env!("CARGO_BIN_EXE_lantern-word-cli"));
    let converted = cli().arg("convert").arg(&source.0).arg(&target.0).output().unwrap();
    assert!(converted.status.success(), "{}", String::from_utf8_lossy(&converted.stderr));
    assert!(std::fs::read(&target.0).unwrap().starts_with(b"LANTERN-WORD/1\n"));
    assert_eq!(std::fs::read(&source.0).unwrap(), original);

    let reopened = cli().arg("text").arg(&target.0).output().unwrap();
    assert!(reopened.status.success(), "{}", String::from_utf8_lossy(&reopened.stderr));
    assert_eq!(String::from_utf8(reopened.stdout).unwrap().trim(), "Legacy document");
}

#[test]
fn failed_run_commands_still_exit_with_an_error() {
    let script = TempFile(std::env::temp_dir().join(format!("lantern-word-cli-run-error-{}.json", std::process::id())));
    std::fs::write(&script.0, r#"{"commands":["no.such.command"]}"#).unwrap();
    let script_path = script.0.to_string_lossy();
    let cases = [(["run", "--cmd", "no.such.command"], "no.such.command:"), (["run", "--script", &script_path], "command 1 (no.such.command):")];
    for (args, expected) in cases {
        let out = Command::new(env!("CARGO_BIN_EXE_lantern-word-cli")).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty(), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.starts_with("lantern-word-cli: ") && stderr.contains(expected), "{stderr}");
        assert!(!stderr.contains("lantern-word-cli: warning:"), "{stderr}");
    }
}
