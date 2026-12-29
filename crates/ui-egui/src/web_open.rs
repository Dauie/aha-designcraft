//! File > Open in Folio reads the picked file into a new tab without changing the open documents.
use std::{cell::Cell, rc::Rc};

use craft_file_formats::{Format, detect};
use designcraft_engine::SaveFormat;
use serde_json::{Value, json};

use crate::DesignApp;

pub type BrowserOpenFn = Box<dyn FnMut(Box<dyn FnOnce(Result<Option<BrowserOpenSelection>, String>)>) -> Result<(), String>>;
pub type BrowserReadFn = Box<dyn FnOnce(Box<dyn FnOnce(Result<BrowserOpened, String>)>)>;
pub type RememberOpenFn = Box<dyn FnOnce(u64)>;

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
    reading: Option<(String, Answer<BrowserOpened>)>,
}

impl State {
    fn pending(&self) -> bool {
        self.picking.is_some() || self.reading.is_some()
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

pub(crate) fn poll(app: &mut DesignApp) {
    if app.web_saves.pending() || app.ui.dialog.is_some() {
        return;
    }
    if let Some(answer) = app.web_open.picking.as_ref().and_then(|answer| answer.take()) {
        app.web_open.picking = None;
        match answer {
            Ok(Some(picked)) => read(app, picked),
            Ok(None) => {}
            Err(error) => app.status_error("Open", error),
        }
    }
    if let Some(result) = app.web_open.reading.as_ref().and_then(|(_, answer)| answer.take())
        && let Some((name, _)) = app.web_open.reading.take()
    {
        if let Err(error) = result.and_then(|opened| install(app, name, opened)) {
            app.status_error("Open", error);
        }
    }
}

fn read(app: &mut DesignApp, picked: BrowserOpenSelection) {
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

fn install(app: &mut DesignApp, name: String, opened: BrowserOpened) -> Result<(), String> {
    if opened.bytes.len() as u64 > crate::BROWSER_DOCUMENT_MAX_BYTES {
        return Err("The file is too large to open in the browser.".into());
    }
    // The bytes decide what was opened; the name decides what Save would write. Match the
    // engine's IDML exception: only real IDML named .idml, with Save Format set to IDML.
    let can_reuse = crate::browser_document_rules(&name).check(&name, opened.bytes.len() as u64).is_ok()
        && match detect("", &opened.bytes) {
            Some(Format::DesignCraft | Format::DesignCraftJson) => SaveFormat::of_path(&name) == SaveFormat::Designcraft,
            Some(Format::Idml) => app.session.prefs.save_format.keeps_open_idml(&name),
            _ => false,
        };
    let same_name = app.session.documents().iter().any(|d| d.title().eq_ignore_ascii_case(&name));
    let before = app.session.documents().len();
    app.open_named_file("file.openBytes", json!({"name":name, "base64":designcraft_engine::cmd::base64_encode(&opened.bytes)}), name.clone())?;
    if can_reuse
        && app.session.documents().len() > before
        && let Some(st) = app.session.active_mut()
        && let Some(remember) = opened.remember
    {
        st.path = Some(name);
        // A matching name does not identify a file. Keep the existing tab's ownership in the
        // ledger; the newly opened tab must pick a target on its first Save.
        if !same_name {
            remember(st.uid);
        }
    }
    Ok(())
}
