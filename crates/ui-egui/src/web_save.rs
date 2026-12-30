//! Folio's document identities, save formats and UI continuations around the shared browser writer.
use std::{
    cell::Cell,
    collections::{HashSet, VecDeque},
    rc::Rc,
    sync::Arc,
};

use designcraft_engine::SaveFormat;
use serde_json::{Value, json};

use crate::{
    BrowserSaveOutcome as Receipt, BrowserWriteFn, DesignApp,
    browser_write_queue::{PendingRequests, ProjectRules},
    menus::{self, After, LossyAnswer},
};

pub(crate) const BROWSER_SAVE_PENDING: &str = "A save is already in progress";
const EARLIER: &str = "The file contains an earlier version; newer changes aren't saved yet.";
const UNWRITTEN: &str = "The file was not saved. The file you picked may now be empty.";
const DOWNLOAD: &str = "The download has started. Aha Folio can't check whether it was kept.";

// The existing browser file-read bound (also used by Drop). Do not change the limit of the format itself.
pub const BROWSER_DOCUMENT_MAX_BYTES: u64 = u32::MAX as u64;

pub fn browser_document_rules(name: &str) -> ProjectRules {
    ProjectRules { suffix: SaveFormat::of_path(name).extension(), max_bytes: Some(BROWSER_DOCUMENT_MAX_BYTES) }
}

#[derive(PartialEq)]
enum Action {
    Save,
    SaveAs,
    Copy,
}

struct Save {
    uid: u64,
    epoch: u64,
    action: Action,
    name: Option<String>,
    after: Option<After>,
    deferred: bool,
}

struct Snapshot {
    save: Save,
    name: String,
    doc: Arc<designcraft_doc::Document>,
    revision: u64,
    bytes: Rc<Vec<u8>>,
}

struct Writing {
    snapshot: Snapshot,
    answer: Rc<Cell<Option<Receipt>>>,
}

#[derive(Default)]
pub(crate) struct State {
    queue: PendingRequests<Save>,
    loss_prompt: bool,
    writing: Option<Writing>,
    gesture: Option<Snapshot>,
    gesture_prompt: bool,
    close: VecDeque<u64>,
    repick: HashSet<u64>,
}

impl State {
    fn busy(&self) -> bool {
        self.loss_prompt || self.writing.is_some() || self.gesture.is_some()
    }
    pub(crate) fn pending(&self) -> bool {
        self.busy() || !self.queue.is_empty()
    }
}

pub(crate) fn defer_close(app: &mut DesignApp, index: Option<usize>) -> bool {
    if !app.web_saves.pending() {
        return false;
    }
    let Some(uid) = index.or(app.session.active_index()).and_then(|i| app.session.documents().get(i)).map(|d| d.uid) else { return false };
    if !app.web_saves.close.contains(&uid) {
        app.web_saves.close.push_back(uid);
    }
    app.status(BROWSER_SAVE_PENDING);
    true
}

pub(crate) fn web_save_name(path: &str, ext: &str) -> Result<String, String> {
    let name = path.rsplit(['/', '\\']).next().filter(|name| !matches!(*name, "" | "." | "..")).ok_or("no file name")?;
    Ok(menus::with_save_extension(name, ext))
}

pub(crate) fn save_document_web(app: &mut DesignApp, save_as: bool, name: Option<String>, after: Option<After>) -> Result<Value, String> {
    request(app, if save_as { Action::SaveAs } else { Action::Save }, name, after)
}

pub(crate) fn save_copy(app: &mut DesignApp, name: String) -> Result<Value, String> {
    request(app, Action::Copy, Some(name), None)
}

fn request(app: &mut DesignApp, action: Action, name: Option<String>, after: Option<After>) -> Result<Value, String> {
    if app.web_open.reading() {
        return Err("Wait for the browser to finish opening the file.".into());
    }
    let st = app.session.active().ok_or("no document")?;
    let deferred = app.web_saves.pending();
    let save = Save { uid: st.uid, epoch: st.identity_epoch, action, name, after, deferred };
    app.web_saves.queue.push_or_merge(save, |a, b| {
        a.action == Action::Save && b.action == Action::Save && a.uid == b.uid && a.epoch == b.epoch && a.after.is_none() && b.after.is_none()
    });
    if deferred {
        return Ok(json!({"pending":"browserSave"}));
    }
    drive(app)
}

fn document_index(app: &DesignApp, save: &Save) -> Option<usize> {
    app.session.documents().iter().position(|d| d.uid == save.uid && d.identity_epoch == save.epoch)
}

fn drive(app: &mut DesignApp) -> Result<Value, String> {
    let busy = app.web_saves.busy();
    let Some(save) = app.web_saves.queue.next(busy) else { return Ok(Value::Null) };
    let Some(st) = document_index(app, &save).and_then(|i| app.session.documents().get(i)) else {
        repaint(app);
        return Ok(Value::Null);
    };
    let kept = if save.action == Action::Save { st.browser_save_suggestion.as_deref().or(st.path.as_deref()) } else { None };
    let name = save
        .name
        .clone()
        .or_else(|| kept.and_then(|name| browser_document_rules(name).check(name, 0).ok().map(|()| name.to_owned())))
        .unwrap_or_else(|| {
            let title = st.doc.title.replace(['/', '\\'], "_");
            format!("{title}.{}", app.session.prefs.save_format.extension())
        });
    let uid = save.uid;
    let idml = SaveFormat::of_path(&name) == SaveFormat::Idml;
    app.web_saves.loss_prompt = true;
    let result = menus::guard_idml_loss_for(app, Some(uid), idml, move |app, answer| {
        app.web_saves.loss_prompt = false;
        let mut save = save;
        let name = match answer {
            LossyAnswer::SaveAnyway => name,
            LossyAnswer::SaveAsDesigncraft => {
                let title =
                    document_index(app, &save).and_then(|i| app.session.documents().get(i)).ok_or("no document")?.doc.title.replace(['/', '\\'], "_");
                if save.action == Action::Copy {
                    format!("{title} copy.designcraft")
                } else {
                    save.action = Action::SaveAs;
                    format!("{title}.designcraft")
                }
            }
            LossyAnswer::Cancel => {
                notice(app, "Save cancelled");
                repaint(app);
                return Ok(Value::Null);
            }
        };
        encode(app, save, name)
    });
    if result.is_err() {
        app.web_saves.loss_prompt = false;
        repaint(app);
    }
    result
}

fn begin_permission(app: &mut DesignApp, save: &Save, name: &str) -> Option<BrowserWriteFn> {
    if save.action == Action::Copy {
        return None;
    }
    let pick = save.action == Action::SaveAs || app.web_saves.repick.contains(&save.uid);
    app.services.browser_save.as_mut().map(|prepare| prepare(save.uid, pick, name, save.deferred))
}

fn encode(app: &mut DesignApp, save: Save, name: String) -> Result<Value, String> {
    let index = document_index(app, &save).ok_or("The document to save is closed")?;
    // Permission must be requested before an expensive export spends the browser's activation.
    let writer = begin_permission(app, &save, &name);
    let st = &app.session.documents()[index];
    let doc = st.preview_stash.as_ref().unwrap_or(&st.doc).clone();
    let revision = st.revision;
    let cmd = match SaveFormat::of_path(&name) {
        SaveFormat::Designcraft => "file.serialize",
        SaveFormat::Idml => "file.exportIdml",
    };
    let encoded = app.session.in_document(index, |s| s.execute(cmd, &json!({}))).map_err(|e| e.to_string())?;
    let data = encoded["base64"].as_str().filter(|data| !data.is_empty()).ok_or("no document bytes")?;
    let bytes = Rc::new(designcraft_engine::cmd::base64_decode(data));
    browser_document_rules(&name).check(&name, bytes.len() as u64).map_err(|e| e.to_string())?;
    submit(app, Snapshot { save, name, doc, revision, bytes }, writer)
}

fn submit(app: &mut DesignApp, snapshot: Snapshot, writer: Option<BrowserWriteFn>) -> Result<Value, String> {
    if let Some(writer) = writer {
        let bytes = snapshot.bytes.clone();
        let answer = Rc::new(Cell::new(None));
        app.web_saves.writing = Some(Writing { snapshot, answer: answer.clone() });
        let ctx = app.egui_ctx.clone();
        writer(
            bytes,
            Box::new(move |outcome| {
                answer.set(Some(outcome));
                if let Some(ctx) = ctx {
                    ctx.request_repaint();
                }
            }),
        );
        return Ok(json!({"pending":"browserSave"}));
    }
    let name = &snapshot.name;
    let download = app.services.download.as_mut().ok_or("no download service")?;
    download(name, &snapshot.bytes).map_err(|e| format!("could not download {name}: {e}"))?;
    notice(app, DOWNLOAD);
    repaint(app);
    Ok(json!({"downloaded":name}))
}

fn repaint(app: &DesignApp) {
    if let Some(ctx) = &app.egui_ctx {
        ctx.request_repaint();
    }
}

fn notice(app: &mut DesignApp, text: &'static str) {
    app.status_announced(crate::i18n::tr(&app.ui.language, text));
}

fn forget_file(app: &mut DesignApp, uid: u64) {
    if let Some(st) = app.session.document_mut(uid) {
        st.path = None;
        st.browser_save_suggestion = None;
        // Undo must not restore a clean baseline for a file we no longer own.
        st.saved_doc = Arc::new((*st.saved_doc).clone());
        app.web_saves.repick.insert(uid);
    }
}

fn settle(app: &mut DesignApp, input_settled: bool) {
    let Some(writing) = &app.web_saves.writing else { return };
    if !input_settled && writing.snapshot.save.after.is_some() {
        return;
    }
    let Some(receipt) = writing.answer.take() else { return };
    let Some(Writing { snapshot, .. }) = app.web_saves.writing.take() else { return };
    let uid = snapshot.save.uid;
    match receipt {
        Receipt::File { name, suggested_name, displaced } => {
            if let Some(other) = displaced {
                forget_file(app, other);
            }
            if let Some(st) = app.session.document_mut(uid).filter(|d| d.identity_epoch == snapshot.save.epoch) {
                app.web_saves.repick.remove(&uid);
                st.path = Some(name.clone());
                st.browser_save_suggestion = suggested_name;
                let current = st.revision == snapshot.revision && Arc::ptr_eq(st.preview_stash.as_ref().unwrap_or(&st.doc), &snapshot.doc);
                // Update which bytes the file contains, even if the current tab is newer.
                st.saved_doc = snapshot.doc;
                st.saved_revision = snapshot.revision;
                if current {
                    app.status_announced(crate::i18n::tr(&app.ui.language, "Saved to {path}").replace("{path}", &name));
                    if let Some(after) = snapshot.save.after
                        && let Err(error) = after(app)
                    {
                        app.status_error("Save", error);
                    }
                } else {
                    notice(app, EARLIER);
                }
            }
        }
        Receipt::Downloaded(_) => notice(app, DOWNLOAD),
        Receipt::PickerUnwritten { affected } => {
            for other in affected {
                forget_file(app, other);
            }
            forget_file(app, uid);
            notice(app, UNWRITTEN);
        }
        Receipt::PickerCancelled => {
            cancel_waiting_saves(app, uid);
            notice(app, "Save cancelled");
        }
        Receipt::Cancelled => notice(app, "Save cancelled"),
        Receipt::NeedsGesture => app.web_saves.gesture = Some(snapshot),
        Receipt::Failed(error) => app.status_error("Can't Save the File", error),
    }
    repaint(app);
}

fn cancel_waiting_saves(app: &mut DesignApp, uid: u64) {
    app.web_saves.queue.retain(|save| save.uid != uid || save.action != Action::Save);
}

pub(crate) fn answer_gesture(app: &mut DesignApp, proceed: bool) -> Result<Value, String> {
    app.web_saves.gesture_prompt = false;
    let Some(mut snapshot) = app.web_saves.gesture.take() else { return Ok(Value::Null) };
    if !proceed {
        cancel_waiting_saves(app, snapshot.save.uid);
        notice(app, "Save cancelled");
        repaint(app);
        return Ok(Value::Null);
    }
    if document_index(app, &snapshot.save).is_none() {
        repaint(app);
        return Ok(Value::Null);
    }
    snapshot.save.deferred = false;
    let writer = begin_permission(app, &snapshot.save, &snapshot.name);
    submit(app, snapshot, writer)
}

fn cancel_replaced_questions(app: &mut DesignApp) {
    let dialog = app.ui.dialog.as_ref().map(|d| d.id.as_str());
    let loss_replaced = app.web_saves.loss_prompt && dialog != Some("idmlLoss");
    let gesture_replaced = app.web_saves.gesture_prompt && dialog != Some("continueBrowserSave");
    if loss_replaced {
        app.web_saves.loss_prompt = false;
        // Drop the displaced question's continuation, which may also hold a Close request.
        app.lossy_save = None;
        notice(app, "Save cancelled");
        repaint(app);
    }
    if gesture_replaced {
        let _ = answer_gesture(app, false);
    }
}

pub(crate) fn finish_browser_saves(app: &mut DesignApp, input_settled: bool) {
    cancel_replaced_questions(app);
    settle(app, input_settled);
    if app.ui.dialog.is_some() {
        return;
    }
    if app.web_saves.gesture.is_some() {
        app.web_saves.gesture_prompt = true;
        app.ui.dialog = Some(crate::dialogs::Dialog::new(
            "continueBrowserSave",
            json!({
                "message": "The browser needs a click to continue this save."
            }),
        ));
    } else if input_settled {
        app.web_saves.repick.retain(|uid| app.session.documents().iter().any(|d| d.uid == *uid));
        if let Err(error) = drive(app) {
            app.status_error("Can't Save the File", error);
        }
        while !app.web_saves.pending() && app.ui.dialog.is_none() {
            let Some(uid) = app.web_saves.close.pop_front() else { break };
            if let Some(i) = app.session.documents().iter().position(|d| d.uid == uid) {
                menus::close_document(app, Some(i));
            }
        }
    }
}
