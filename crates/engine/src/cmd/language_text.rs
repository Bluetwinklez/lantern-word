// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use serde_json::{Value, json};

use crate::{CmdResult, CommandSpec, Session};

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("tools.dictate", "Dictate", "Home › Voice", |s, _| open(s, "dictate")).pure(),
        CommandSpec::new("review.translate", "Translate", "Review › Language", |s, _| open(s, "translate")).pure(),
    ]
}

fn open(s: &mut Session, tool: &str) -> CmdResult {
    let request =
        if s.prefs.text_tools_enabled { json!({"open": "languageText", "tool": tool}) } else { json!({"open": "options", "pane": "textTools"}) };
    s.push_ui_request(request.clone());
    Ok(request)
}
