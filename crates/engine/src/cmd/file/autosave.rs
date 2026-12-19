use std::path::PathBuf;

use lantern_word_doc::{Document, InlineObject, StoryRef, Zoom};
use serde_json::Value;

use crate::{Session, io};
use super::{SaveOutput, SavePlan, export_options, is_word_2003_file, plan_save};
use crate::cmd::{insert, md_source, references::doc_property_arg};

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
    has_save_metadata_fields: bool,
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
        if prepared.has_save_metadata_fields {
            session.relayout();
        }
        Ok(())
    }
}

fn has_save_metadata_fields(doc: &Document) -> bool {
    std::iter::once(StoryRef::Body).chain(doc.parts.keys().copied().map(StoryRef::Part)).any(|story| {
        doc.para_paths(story).into_iter().filter_map(|path| doc.para(story, &path)).any(|para| {
            para.objects.iter().any(|object| {
                let InlineObject::Field { instr, locked: false, .. } = object else { return false };
                match lantern_word_layout::fields::field_name(instr).as_str() {
                    "CREATEDATE" | "SAVEDATE" | "REVNUM" | "LASTSAVEDBY" => true,
                    "DOCPROPERTY" => doc_property_arg(instr).is_some_and(|name| {
                        doc.custom_prop(&name).is_none()
                            && matches!(
                                name.trim().to_ascii_lowercase().as_str(),
                                "lastmodifiedby" | "last modified by" | "lastsavedby" | "last saved by"
                                    | "revisionnumber" | "revision number" | "revision"
                            )
                    }),
                    _ => false,
                }
            })
        })
    })
}

impl AutoSaveSnapshot {
    /// Serialize with the regular format writer and synchronize the private sibling file.
    pub fn write(mut self) -> Result<PreparedAutoSave, String> {
        let name = self.path.to_string_lossy();
        let unchanged = self.disk_stamp.ok_or_else(|| {
            let file = self.path.file_name().map_or_else(|| name.clone(), |n| n.to_string_lossy());
            format!("{file} could not be checked against the file as it was opened or saved here")
        })?;
        // Check the live document's snapshot before save-only cleanup removes temporary stories.
        let has_save_metadata_fields = has_save_metadata_fields(&self.doc);
        let staged = io::StagedSave::new(self.path.clone(), unchanged, || {
            super::check_output_password(self.password.as_ref(), &name)?;
            self.options.word2003 = self.path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("xml"))
                && is_word_2003_file(&self.path);
            super::super::insert::clean_save_snapshot(&mut self.doc, &self.temporary_headers);
            io::save_bytes_with(&name, &self.doc, self.password.as_ref().map(io::Password::as_str), &self.options)
        })?;
        Ok(PreparedAutoSave {
            staged,
            has_save_metadata_fields,
            zoom: self.doc.settings.zoom,
            modified: self.doc.core.modified,
            created: self.doc.core.created,
            author: self.doc.core.last_modified_by,
            save_revision: self.doc.core.revision,
        })
    }
}

/// Native Save or Save As input. The worker has no access to the live session.
pub struct SaveSnapshot {
    plan: SavePlan,
    doc: Document,
    temporary_headers: Vec<u32>,
    markdown: Option<md_source::FileText>,
    key: SaveKey,
}

struct SaveKey {
    document: u64,
    revision: u64,
    path: Option<PathBuf>,
    disk_stamp: Option<io::FileStamp>,
    password: Option<io::Password>,
    save_revision: u32,
}

/// The published file and save metadata to reconcile with the live document.
pub struct PreparedSave {
    plan: SavePlan,
    key: SaveKey,
    stamps: SaveStamps,
    output: SaveOutput,
}

struct SaveStamps {
    zoom: Option<Zoom>,
    modified: String,
    created: String,
    author: String,
    revision: u32,
}

impl SaveSnapshot {
    /// Prepare a user save with a known destination. The picker and copy commands use their
    /// own entry points. Markdown Source edits must be applied before taking the snapshot.
    pub fn new(session: &mut Session, id: &str, params: &Value, path: PathBuf) -> Result<Self, crate::CmdError> {
        md_source::before_command(session, id, false)?;
        let plan = plan_save(session, params, path, false, false)?;
        let markdown = (md_source::is_markdown_file(&plan.path) && !session.md_file.is_empty()).then(|| session.md_file.clone());
        let mut doc = session.doc.clone();
        Session::stamp_document(&mut doc, &session.view, &session.author);
        Ok(Self {
            plan,
            doc,
            temporary_headers: session.new_header_parts.clone(),
            markdown,
            key: SaveKey {
                document: session.document_id(),
                revision: session.rev(),
                path: session.path.clone(),
                disk_stamp: session.disk_stamp,
                password: session.password.clone(),
                save_revision: session.doc.core.revision,
            },
        })
    }

    pub fn write(self) -> Result<PreparedSave, crate::CmdError> {
        let Self { mut plan, mut doc, temporary_headers, markdown, key } = self;
        let exact = markdown.as_ref().filter(|_| !plan.opts.markup).and_then(|text| text.matching_text(&doc));
        let rewritten = exact.is_none() && markdown.is_some();
        let mut notices = plan.metric_font_notices.then(Vec::new);
        let encrypted = key.password.is_some() && io::can_encrypt(&plan.path.to_string_lossy());
        let path = plan.path.clone();
        let stamp = io::StagedSave::write_manual(&path, plan.unchanged, || {
            if let Some(text) = &exact {
                return Ok(text.as_bytes().to_vec());
            }
            plan.detect_xml_format();
            insert::clean_save_snapshot(&mut doc, &temporary_headers);
            if let Some(notices) = &mut notices {
                return io::pdf_bytes_with_font_notices(&doc, &plan.opts, notices).map_err(crate::CmdError::Failed);
            }
            io::encode_save(&plan.path.to_string_lossy(), &doc, key.password.as_ref().map(io::Password::as_str), &plan.opts)
        })?;
        let stamps = SaveStamps {
            zoom: doc.settings.zoom,
            modified: doc.core.modified,
            created: doc.core.created,
            author: doc.core.last_modified_by,
            revision: doc.core.revision,
        };
        let output = SaveOutput { stamp, encrypted, exact, rewritten, notices };
        Ok(PreparedSave { plan, key, stamps, output })
    }
}

impl PreparedSave {
    /// A later edit does not invalidate an explicit Save As. Only the saved snapshot reached
    /// disk, so the live document adopts the new file and still has unsaved changes.
    pub fn finish(self, session: &mut Session) -> crate::CmdResult {
        let Self { plan, key, stamps, output } = self;
        if session.document_id() != key.document
            || session.path != key.path
            || session.disk_stamp != key.disk_stamp
            || session.password != key.password
        {
            return Err(crate::ErrorCode::SaveDestinationChanged.into());
        }
        let current = session.rev() == key.revision && !session.md_source.as_ref().is_some_and(|src| src.is_pending());
        if session.doc.core.revision == key.save_revision {
            session.doc.core.revision = stamps.revision;
        }
        if current {
            session.doc.settings.zoom = stamps.zoom;
            session.doc.core.modified = stamps.modified;
            session.doc.core.created = stamps.created;
            session.doc.core.last_modified_by = stamps.author;
        } else if plan.adopts_path {
            session.dirty = true;
        }
        Ok(plan.finish(session, output, current))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autosave_without_savedate_keeps_the_layout_cache() {
        let dir = std::env::temp_dir().join(format!("lantern-word-autosave-layout-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("draft.lword");

        for (instr, keeps_layout) in [
            ("AUTHOR", true),
            (r#"sAvEdAtE \@ "yyyy-MM-dd""#, false),
            ("REVNUM", false),
            ("LASTSAVEDBY", false),
            (r#"DOCPROPERTY "Revision Number""#, false),
        ] {
            let mut s = Session::new(Document::new());
            s.run("insert.field", &serde_json::json!({"instr": instr, "result": "Stored result"})).unwrap();
            std::fs::write(&path, io::save_bytes("draft.lword", &s.doc).unwrap()).unwrap();
            s.path = Some(path.clone());
            s.disk_stamp = io::file_stamp(&path);
            s.touch();
            let revision = s.doc.core.revision;
            let (key, snapshot) = AutoSaveKey::snapshot(&s).unwrap();
            let prepared = snapshot.write().unwrap();
            let cached = s.layout();

            key.commit(&mut s, prepared).unwrap();

            assert!(!s.dirty);
            assert_eq!(std::sync::Arc::ptr_eq(&cached, &s.layout()), keeps_layout, "{instr}");
            assert_eq!(s.doc.core.revision, revision + 1);
            assert_eq!(io::open_path(&path).unwrap().core.revision, revision + 1);
        }

        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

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
