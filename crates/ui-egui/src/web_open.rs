//! File > Open in Folio adds a tab. Keep the picked handle (not its bytes) through the save question.
use std::{cell::Cell, rc::Rc};

use serde_json::{Value, json};

use crate::DesignApp;

pub type BrowserOpenFn = Box<dyn FnMut(Box<dyn FnOnce(Result<Option<BrowserOpenSelection>, String>)>) -> Result<(), String>>;
pub type BrowserReadFn = Box<dyn FnOnce(Box<dyn FnOnce(Result<BrowserOpened, String>)>)>;
pub type RememberOpenFn = Box<dyn FnOnce(Option<u64>, u64)>;

pub struct BrowserOpenSelection {
    pub name: String,
    pub read: BrowserReadFn,
}

pub struct BrowserOpened {
    pub bytes: Vec<u8>,
    pub remember: Option<RememberOpenFn>,
}

type Answer<T> = Rc<Cell<Option<Result<T, String>>>>;

#[derive(Default)]
pub(crate) struct State {
    picking: Option<Answer<Option<BrowserOpenSelection>>>,
    chosen: Option<(u64, BrowserOpenSelection)>,
    ready: Option<BrowserOpenSelection>,
    reading: Option<(String, Answer<BrowserOpened>)>,
}

impl State {
    fn pending(&self) -> bool {
        self.picking.is_some() || self.chosen.is_some() || self.ready.is_some() || self.reading.is_some()
    }
    pub(crate) fn reading(&self) -> bool {
        self.reading.is_some()
    }
}

pub(crate) fn pick(app: &mut DesignApp) -> Result<Value, String> {
    if app.web_open.pending() {
        return Err("Open is already in progress".into());
    }
    let picker = app.services.browser_open.as_mut().ok_or("no browser file picker service")?;
    let ctx = app.egui_ctx.clone();
    let answer = Answer::default();
    let out = answer.clone();
    picker(Box::new(move |picked| {
        out.set(Some(picked));
        if let Some(ctx) = ctx {
            ctx.request_repaint();
        }
    }))?;
    app.web_open.picking = Some(answer);
    Ok(json!({"pending":"browserOpen"}))
}

pub(crate) fn cancel(app: &mut DesignApp) {
    app.web_open.chosen = None;
}

pub(crate) fn answer(app: &mut DesignApp, skip_save: bool) -> Result<Value, String> {
    let Some((uid, picked)) = app.web_open.chosen.take() else { return Ok(Value::Null) };
    if skip_save {
        app.web_open.ready = Some(picked);
    } else {
        let index = app.session.documents().iter().position(|d| d.uid == uid).ok_or("The document to save is closed")?;
        app.run("file.activate", json!({"index":index}))?;
        crate::menus::save_then(app, move |app| {
            app.web_open.ready = Some(picked);
            Ok(Value::Null)
        })?;
    }
    Ok(Value::Null)
}

pub(crate) fn poll(app: &mut DesignApp) {
    if app.web_saves.pending() || app.ui.dialog.is_some() {
        return;
    }
    if let Some(answer) = app.web_open.picking.as_ref().and_then(|answer| answer.take()) {
        app.web_open.picking = None;
        match answer {
            Ok(Some(picked)) => {
                if let Some(st) = app.session.active().filter(|d| d.is_dirty()) {
                    app.web_open.chosen = Some((st.uid, picked));
                    app.ui.dialog = Some(crate::dialogs::Dialog::new(
                        "openBrowserDocument",
                        json!({
                            "message":"Save changes to the current document before opening another one?"
                        }),
                    ));
                } else {
                    app.web_open.ready = Some(picked);
                }
            }
            Ok(None) => {}
            Err(error) => app.status_error("Open", error),
        }
    }
    if let Some(picked) = app.web_open.ready.take() {
        let ctx = app.egui_ctx.clone();
        let answer = Answer::default();
        let out = answer.clone();
        (picked.read)(Box::new(move |read| {
            out.set(Some(read));
            if let Some(ctx) = ctx {
                ctx.request_repaint();
            }
        }));
        app.web_open.reading = Some((picked.name, answer));
    }
    if let Some(result) = app.web_open.reading.as_ref().and_then(|(_, answer)| answer.take())
        && let Some((name, _)) = app.web_open.reading.take()
    {
        if let Err(error) = result.and_then(|opened| install(app, name, opened)) {
            app.status_error("Open", error);
        }
    }
}

fn install(app: &mut DesignApp, name: String, opened: BrowserOpened) -> Result<(), String> {
    if opened.bytes.len() as u64 > crate::BROWSER_DOCUMENT_MAX_BYTES {
        return Err("The file is too large to open in the browser.".into());
    }
    // Only writable formats can become a Save target. An InDesign file or zipped package is imported.
    let can_reuse = crate::browser_document_rules(&name).check(&name, opened.bytes.len() as u64).is_ok();
    let same_name: Vec<_> = app.session.documents().iter().filter(|d| d.path.as_deref() == Some(&name)).map(|d| d.uid).collect();
    let before = app.session.documents().len();
    app.open_named_file("file.openBytes", json!({"name":name, "base64":designcraft_engine::cmd::base64_encode(&opened.bytes)}), name.clone())?;
    if can_reuse
        && app.session.documents().len() > before
        && let Some(st) = app.session.active_mut()
        && same_name.len() <= 1
        && let Some(remember) = opened.remember
    {
        let uid = st.uid;
        st.path = Some(name);
        // The shared ledger's Open operation replaces an owner by document ID. A second tab with
        // this basename cannot keep an ambiguous reused handle; a later Save must pick its target.
        remember(same_name.first().copied(), uid);
    }
    Ok(())
}
