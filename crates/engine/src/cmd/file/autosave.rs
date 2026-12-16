use std::path::PathBuf;

use lantern_word_doc::{Document, Zoom};
use serde_json::Value;

use crate::{Session, io};
use super::{export_options, is_word_2003_file};

/// The active document must still have the same identity, content and save state at commit.
/// Password and path can change independently of the document revision.
pub struct AutoSaveKey {
    document: u64,
    revision: u64,
    path: PathBuf,
    disk_stamp: Option<io::FileStamp>,
    password: Option<io::Password>,
    save_revision: u32,
}

pub struct AutoSaveSnapshot {
    doc: Document,
    temporary_headers: Vec<u32>,
    path: PathBuf,
    disk_stamp: Option<io::FileStamp>,
    password: Option<io::Password>,
    options: io::ExportOptions,
}

pub struct PreparedAutoSave {
    staged: io::StagedSave,
    zoom: Option<Zoom>,
    modified: String,
    created: String,
    author: String,
    save_revision: u32,
}

/// A DOCX copy of the current revision, carrying the document's password with it.
/// Writing it leaves the open document and its local file alone.
pub struct DocxCopy {
    doc: Document,
    temporary_headers: Vec<u32>,
    password: Option<io::Password>,
    options: io::ExportOptions,
}

impl DocxCopy {
    pub fn snapshot(session: &Session) -> Option<Self> {
        if session.md_source.is_some() {
            return None;
        }
        let mut doc = session.doc.clone();
        Session::stamp_document(&mut doc, &session.view, &session.author);
        Some(Self {
            doc,
            temporary_headers: session.new_header_parts.clone(),
            password: session.password.clone(),
            options: export_options(session, &Value::Null),
        })
    }

    pub fn bytes(mut self) -> Result<Vec<u8>, String> {
        super::super::insert::clean_save_snapshot(&mut self.doc, &self.temporary_headers);
        io::save_bytes_with("copy.docx", &self.doc, self.password.as_ref().map(io::Password::as_str), &self.options)
    }
}

impl AutoSaveKey {
    /// Snapshot a native AutoSave of the document's own file. The UI has already checked
    /// whether AutoSave is enabled and the format can preserve the whole document.
    pub fn snapshot(session: &Session) -> Option<(Self, AutoSaveSnapshot)> {
        // The Markdown Source view owns edits until its source is applied by command dispatch.
        if session.md_source.is_some() {
            return None;
        }
        let path = session.path.clone()?;
        let key = Self {
            document: session.document_id(),
            revision: session.rev(),
            path: path.clone(),
            disk_stamp: session.disk_stamp,
            password: session.password.clone(),
            save_revision: session.doc.core.revision,
        };
        let mut doc = session.doc.clone();
        Session::stamp_document(&mut doc, &session.view, &session.author);
        let snapshot = AutoSaveSnapshot {
            doc,
            temporary_headers: session.new_header_parts.clone(),
            path,
            disk_stamp: session.disk_stamp,
            password: session.password.clone(),
            options: export_options(session, &Value::Null),
        };
        Some((key, snapshot))
    }

    pub fn matches(&self, session: &Session) -> bool {
        session.document_id() == self.document
            && session.rev() == self.revision
            && session.path.as_ref() == Some(&self.path)
            && session.disk_stamp == self.disk_stamp
            && session.password == self.password
            && session.doc.core.revision == self.save_revision
            && session.md_source.is_none()
            && session.dirty
    }

    /// Recheck both the live session and the destination, then publish the worker's file.
    pub fn commit(self, session: &mut Session, prepared: PreparedAutoSave) -> Result<(), String> {
        if !self.matches(session) {
            return Ok(());
        }
        let stamp = prepared.staged.commit()?;
        session.disk_stamp = Some(stamp);
        session.doc.settings.zoom = prepared.zoom;
        session.doc.core.modified = prepared.modified;
        session.doc.core.created = prepared.created;
        session.doc.core.last_modified_by = prepared.author;
        session.doc.core.revision = prepared.save_revision;
        session.md_file = Default::default();
        session.dirty = false;
        session.relayout();
        Ok(())
    }
}

impl AutoSaveSnapshot {
    /// Serialize with the regular format writer and synchronize the private sibling file.
    pub fn write(mut self) -> Result<PreparedAutoSave, String> {
        let name = self.path.to_string_lossy();
        let unchanged = self.disk_stamp.ok_or_else(|| {
            let file = self.path.file_name().map_or_else(|| name.clone(), |n| n.to_string_lossy());
            format!("{file} could not be checked against the file as it was opened or saved here")
        })?;
        let staged = io::StagedSave::new(self.path.clone(), unchanged, || {
            super::check_output_password(self.password.as_ref(), &name)?;
            self.options.word2003 = self.path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("xml"))
                && is_word_2003_file(&self.path);
            super::super::insert::clean_save_snapshot(&mut self.doc, &self.temporary_headers);
            io::save_bytes_with(&name, &self.doc, self.password.as_ref().map(io::Password::as_str), &self.options)
        })?;
        Ok(PreparedAutoSave {
            staged,
            zoom: self.doc.settings.zoom,
            modified: self.doc.core.modified,
            created: self.doc.core.created,
            author: self.doc.core.last_modified_by,
            save_revision: self.doc.core.revision,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autosave_key_rejects_new_edits_and_save_state_changes() {
        let mut s = Session::new(Document::new());
        s.path = Some(PathBuf::from("draft.docx"));
        s.touch();
        let (key, _) = AutoSaveKey::snapshot(&s).unwrap();
        assert!(key.matches(&s));

        s.touch();
        assert!(!key.matches(&s));

        let (key, _) = AutoSaveKey::snapshot(&s).unwrap();
        s.path = Some(PathBuf::from("renamed.docx"));
        assert!(!key.matches(&s));

        let (key, _) = AutoSaveKey::snapshot(&s).unwrap();
        s.stamp_save();
        assert!(!key.matches(&s));

        let (key, _) = AutoSaveKey::snapshot(&s).unwrap();
        s.password = Some(io::Password::new("test"));
        assert!(!key.matches(&s));
    }
}
