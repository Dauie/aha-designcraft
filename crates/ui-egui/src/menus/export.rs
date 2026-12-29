use std::{cell::Cell, path::Path, rc::Rc, sync::Arc};

use designcraft_engine::SaveFormat;

use super::{DesignApp, Value, json};
use crate::{
    BrowserSaveOutcome,
    app::file_dialogs::{Bound, with_path},
};

/// Both the native Save continuation and explicit control paths use this same result handler.
pub(super) fn export_book_pdf(app: &mut DesignApp, p: &Value) -> Result<Value, String> {
    let Some(path) = p.get("path").and_then(Value::as_str) else {
        return app.ask_save("Book.pdf", Bound::App, |app, path| export_book_pdf(app, &json!({"path":path})));
    };
    let result = app.run("book.exportPdf", json!({"path":path}));
    if let Err(error) = &result {
        app.ui.dialog = Some(crate::dialogs::Dialog::new(
            "alert",
            json!({
                "title":"Export Book to PDF…", "file":path, "message":error
            }),
        ));
    }
    result
}

pub(super) const BROWSER_SAVE_PENDING: &str = "A save is already in progress";

pub(super) fn browser_save_pending(app: &DesignApp, uid: u64) -> bool {
    app.web_saves.iter().any(|save| save.uid == uid)
}

/// A request keeps its snapshot and close continuation until the browser answers.
pub(crate) struct BrowserSave {
    uid: u64,
    epoch: u64,
    revision: u64,
    snapshot: Arc<designcraft_doc::Document>,
    answer: Rc<Cell<Option<BrowserSaveOutcome>>>,
    after: Option<super::run::After>,
}

/// Ask about IDML loss first. Run a close continuation only after the picker writes the file.
pub(super) fn save_document_web(app: &mut DesignApp, save_as: bool, name: Option<String>, after: Option<super::run::After>) -> Result<Value, String> {
    use super::run::LossyAnswer;
    let st = app.session.active().ok_or("no document")?;
    let uid = st.uid;
    let kept = if save_as { None } else { st.browser_save_suggestion.as_deref().or(st.path.as_deref()) };
    let format = name
        .as_deref()
        .or(kept)
        .and_then(|path| Path::new(path).extension()?.to_str())
        .and_then(|ext| [SaveFormat::Designcraft, SaveFormat::Idml].into_iter().find(|f| ext.eq_ignore_ascii_case(f.extension())))
        .unwrap_or(app.session.prefs.save_format);
    super::run::guard_idml_loss(app, format == SaveFormat::Idml, move |app, answer| {
        let result = match answer {
            LossyAnswer::SaveAnyway => save_browser(app, format, save_as, name, after),
            LossyAnswer::SaveAsDesigncraft => save_browser(app, SaveFormat::Designcraft, true, None, after),
            LossyAnswer::Cancel => {
                app.browser_save_unconfirmed(uid);
                Ok(Value::Null)
            }
        };
        if result.is_err() {
            app.browser_save_unconfirmed(uid);
        }
        result
    })
}

/// A path supplied to a browser command is a name suggestion, never permission to write that path.
pub(super) fn web_save_name(path: &str, ext: &str) -> Result<String, String> {
    let name = path.rsplit(['/', '\\']).next().filter(|name| !matches!(*name, "" | "." | "..")).ok_or("no file name")?;
    Ok(super::run::with_save_extension(name, ext))
}

fn save_browser(
    app: &mut DesignApp,
    format: SaveFormat,
    save_as: bool,
    name: Option<String>,
    after: Option<super::run::After>,
) -> Result<Value, String> {
    let st = app.session.active().ok_or("no document")?;
    if browser_save_pending(app, st.uid) {
        return Err(BROWSER_SAVE_PENDING.into());
    }
    let extension = format.extension();
    let kept =
        st.browser_save_suggestion.as_deref().or(st.path.as_deref()).filter(|name| {
            !save_as && Path::new(name).extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
        });
    // The picker compares the retained name verbatim. Only sanitize a new suggestion.
    let name = name.or_else(|| kept.map(str::to_owned)).unwrap_or_else(|| {
        let title = st.doc.title.replace(['/', '\\'], "_");
        format!("{title}.{extension}")
    });
    let answer = Rc::default();
    let save = BrowserSave {
        uid: st.uid,
        epoch: st.identity_epoch,
        revision: st.revision,
        snapshot: st.preview_stash.as_ref().unwrap_or(&st.doc).clone(),
        answer: Rc::clone(&answer),
        after,
    };
    let bytes = document_save_bytes(app, format)?;
    if let Some(start) = app.services.browser_save.as_mut() {
        start(save.uid, save_as, name, bytes, Box::new(move |outcome| answer.set(Some(outcome))));
        app.web_saves.push(save);
        return Ok(json!({"pending": "browserSave"}));
    }
    let download = app.services.download.as_mut().ok_or("no download service")?;
    download(&name, &bytes).map_err(|e| format!("could not download {name}: {e}"))?;
    app.browser_save_unconfirmed(save.uid);
    Ok(json!({"downloaded": name}))
}

fn document_save_bytes(app: &mut DesignApp, format: SaveFormat) -> Result<Vec<u8>, String> {
    let command = match format {
        SaveFormat::Idml => "file.exportIdml",
        SaveFormat::Designcraft => "file.serialize",
    };
    let ser = encode_export(app, command, json!({}))?;
    let base64 = ser["base64"].as_str().filter(|data| !data.is_empty()).ok_or("no document bytes")?;
    Ok(designcraft_engine::cmd::base64_decode(base64))
}

/// Save a Copy downloads a separate file; neither a successful handoff nor a failure changes the original.
pub(super) fn download_save_copy(app: &mut DesignApp, name: &str) -> Result<Value, String> {
    let bytes = document_save_bytes(app, SaveFormat::of_path(name))?;
    let download = app.services.download.as_mut().ok_or("no download service")?;
    download(name, &bytes).map_err(|e| format!("could not download {name}: {e}"))?;
    app.status(crate::i18n::tr(&app.ui.language, "Download started: {name}").replace("{name}", name));
    Ok(json!({"downloaded": name}))
}

pub(crate) fn finish_browser_saves(app: &mut DesignApp, input_settled: bool) {
    let mut i = 0;
    while i < app.web_saves.len() {
        let Some(outcome) = app.web_saves[i].answer.take() else {
            i += 1;
            continue;
        };
        // A continuation may close the document. Wait until the real UI has applied input.
        // Don't settle a later receipt ahead of this one: it may displace this file's owner.
        if !input_settled && app.web_saves[i].after.is_some() {
            app.web_saves[i].answer.set(Some(outcome));
            break;
        }
        let save = app.web_saves.remove(i);
        match outcome {
            BrowserSaveOutcome::File { name, suggested_name, displaced } => {
                if let Some(other) = displaced.and_then(|uid| app.session.document_mut(uid)) {
                    other.path = None;
                    other.browser_save_suggestion = None;
                    // Another document now owns the written file. No file holds this baseline.
                    other.saved_doc = Arc::new((*other.saved_doc).clone());
                }
                if let Some(st) = app.session.document_mut(save.uid).filter(|st| st.identity_epoch == save.epoch) {
                    // The tab shows the actual file. A foreign suffix isn't reusable, but the
                    // queue supplies a separate suggestion in the format actually written.
                    st.path = Some(name.clone());
                    st.browser_save_suggestion = suggested_name;
                    st.saved_doc = save.snapshot;
                    st.saved_revision = save.revision;
                    app.status(crate::i18n::tr(&app.ui.language, "Saved to {path}").replace("{path}", &name));
                    if let Some(after) = save.after
                        && let Err(error) = after(app)
                    {
                        app.status_error("Save", error);
                    }
                } else {
                    app.browser_save_unconfirmed(save.uid);
                }
            }
            BrowserSaveOutcome::Downloaded => app.browser_save_unconfirmed(save.uid),
            BrowserSaveOutcome::Cancelled => {
                app.browser_save_unconfirmed(save.uid);
                app.status("Save canceled");
            }
            BrowserSaveOutcome::Failed(error) => {
                app.browser_save_unconfirmed(save.uid);
                app.status_error("Can't Save the File", error);
            }
        }
    }
}

/// Asks where to save `name`, then runs `export` with `p` and the chosen path.
#[track_caller]
fn ask_then_export(
    app: &mut DesignApp,
    name: &str,
    p: Value,
    export: impl FnOnce(&mut DesignApp, &Value) -> Result<Value, String> + 'static,
) -> Result<Value, String> {
    app.ask_save(name, Bound::Document, move |app, path| export(app, &with_path(&p, "path", path)))
}

pub(super) fn export_png(app: &mut DesignApp, p: &Value) -> Result<Value, String> {
    let st = app.session.active().ok_or("no document")?;
    let page = crate::control::page_index(p, crate::canvas::current_page(app).unwrap_or(0), st.doc.page_count())?;
    let Some(path) = p.get("path").and_then(Value::as_str).map(str::to_string) else {
        // The page in view now is the one exported once the dialog answers.
        let name = format!("{}-p{}.png", st.doc.title, page + 1);
        let mut q = if p.is_object() { p.clone() } else { json!({}) };
        q["page"] = json!(page);
        return ask_then_export(app, &name, q, export_png);
    };
    let scale = p.get("scale").and_then(Value::as_f64).unwrap_or(2.0);
    let mut r = designcraft_render::Renderer::new();
    let img = r
        .render_page(
            &st.doc,
            &app.session.cache,
            page,
            scale,
            false,
            &designcraft_render::RenderOptions { printing_only: true, rich_black: app.session.prefs.rich_black_output, ..Default::default() },
        )
        .ok_or("no such page")?;
    let png = img.to_png();
    match app.services.write.as_mut() {
        Some(w) => w(&path, &png).map(|_| json!({"path": path, "width": img.width, "height": img.height})),
        None => Err("no writer".into()),
    }
}

/// File › Export Images…: pages or spreads as image files through `file.exportPng` or
/// `file.exportJpeg` (`format`: "png" or "jpeg"; the other options are theirs). Without a path it
/// asks where to save; several images become numbered files beside that name, and the files of
/// those that already exist are replaced only once the user has agreed. With a path it writes at
/// once.
pub(crate) fn export_images(app: &mut DesignApp, p: &Value) -> Result<Value, String> {
    let st = app.session.active().ok_or("no document")?;
    let png = p.get("format").and_then(Value::as_str) == Some("png");
    if p.get("path").and_then(Value::as_str).is_none() {
        let name = format!("{}.{}", st.doc.title, if png { "png" } else { "jpg" });
        return ask_then_export(app, &name, p.clone(), export_images_chosen);
    }
    write_image_files(app, p)
}

/// The images of an Export Images with `p`'s options, as the engine would number them, or why it
/// would refuse them: what the dialog checks before it asks for a file name.
pub(crate) fn image_labels(app: &DesignApp, p: &Value) -> Result<Vec<String>, String> {
    use designcraft_engine::EngineError;
    let png = p.get("format").and_then(Value::as_str) == Some("png");
    let mut params = if p.is_object() { p.clone() } else { json!({}) };
    if let Some(o) = params.as_object_mut() {
        o.remove("format");
    }
    designcraft_engine::cmd::image_labels(&app.session, png, &params).map_err(|e| match e {
        EngineError::BadParams { msg, .. } => msg,
        e => e.to_string(),
    })
}

/// The name is chosen: the numbered files that exist already are replaced only when the user says
/// so, as the Save panel's own question covers just the name it was given.
fn export_images_chosen(app: &mut DesignApp, p: &Value) -> Result<Value, String> {
    let files = image_files(app, p);
    let p = p.clone();
    app.ask_replace_files(Bound::Document, &files, move |app, _| write_image_files(app, &p))
}

/// The files an Export Images of `p` (with its path) would write besides the path itself, which is the name the Save
/// panel already asked about: the numbered files of several images. Options the engine refuses give none: they are
/// refused again, with their message, when it writes.
fn image_files(app: &DesignApp, p: &Value) -> Vec<String> {
    let Some(path) = p.get("path").and_then(Value::as_str) else { return Vec::new() };
    let Ok(labels) = image_labels(app, p) else { return Vec::new() };
    let numbered = labels.len() > 1;
    labels.iter().map(|label| designcraft_engine::cmd::image_file_name(path, label, numbered)).filter(|file| file != path).collect()
}

/// Writes the images of `p` at its `path`.
fn write_image_files(app: &mut DesignApp, p: &Value) -> Result<Value, String> {
    let png = p.get("format").and_then(Value::as_str) == Some("png");
    let path = p.get("path").and_then(Value::as_str).ok_or("no file name")?.to_string();
    let mut params = if p.is_object() { p.clone() } else { json!({}) };
    if let Some(o) = params.as_object_mut() {
        o.remove("format");
        o.remove("path");
    }
    let cmd = if png { "file.exportPng" } else { "file.exportJpeg" };
    let r = write_images(app, cmd, params, &path)?;
    let files = r["files"].as_array().map_or(0, Vec::len);
    let msg = crate::i18n::tr(&app.ui.language, "Exported {count} image file(s)").replace("{count}", &files.to_string());
    app.status(msg);
    show_export_warnings(app, &path, &r);
    Ok(r)
}

/// The images `cmd` makes, written at `path` (numbered beside it when there are several). The
/// engine writes them where there is a file system; on the web they come back as bytes and go
/// through the download writer.
fn write_images(app: &mut DesignApp, cmd: &str, mut params: Value, path: &str) -> Result<Value, String> {
    if !app.services.is_web() {
        params["path"] = json!(path);
        return app.run(cmd, params);
    }
    let r = encode_export(app, cmd, params)?;
    let images = r["images"].as_array().filter(|images| !images.is_empty()).ok_or("no images to download")?;
    let numbered = images.len() > 1;
    let mut files = Vec::new();
    for image in images {
        let pages: Vec<u64> = image["pages"].as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
        let label = match (pages.first(), pages.last()) {
            (Some(a), Some(b)) if a != b => format!("{a}-{b}"),
            (Some(a), _) => a.to_string(),
            _ => String::new(),
        };
        let name = designcraft_engine::cmd::image_file_name(path, &label, numbered);
        let bytes = decoded_export(image)?;
        let w = app.services.write.as_mut().ok_or("no writer")?;
        w(&name, &bytes)?;
        files.push(json!({"path": name, "page": image["page"], "pages": image["pages"], "bytes": bytes.len()}));
    }
    Ok(json!({"files": files, "pages": r["pages"], "warnings": r["warnings"]}))
}

/// Export IDML: native paths go through the engine's checked writer; the web
/// exports bytes through the platform download writer.
pub(super) fn export_idml(app: &mut DesignApp, p: &Value) -> Result<Value, String> {
    if app.services.is_web() {
        return export_bytes(app, p, "idml", "file.exportIdml");
    }
    let st = app.session.active().ok_or("no document")?;
    let Some(path) = p.get("path").and_then(Value::as_str).map(str::to_string) else {
        let name = format!("{}.idml", st.doc.title);
        return ask_then_export(app, &name, p.clone(), export_idml);
    };
    let r = app.run("file.exportIdml", with_path(p, "path", path.clone()))?;
    show_export_warnings(app, &path, &r);
    Ok(r)
}

/// Export EPUB / Text: ask for a path (default extension `ext`), run `cmd` without one and write
/// what it returns (`base64` or `text`) with the platform writer.
/// File › Export EPUB…: export through `file.exportEpub` (the first page as its cover) to `path`,
/// else to a file the user picks.
pub(crate) fn export_epub(app: &mut DesignApp, p: &Value) -> Result<Value, String> {
    let mut q = if p.is_object() { p.clone() } else { json!({}) };
    if let Some(o) = q.as_object_mut() {
        o.entry("cover").or_insert(json!(true));
    }
    export_bytes(app, &q, "epub", "file.exportEpub")
}

/// Print Booklet's OK: `file.printBooklet` with the dialog's options, to a file the user picks. A
/// failure after the save dialog reopens `dialog` with the reason, so its options aren't lost.
pub(crate) fn print_booklet(app: &mut DesignApp, p: &Value, dialog: crate::dialogs::Dialog) -> Result<Value, String> {
    if p.get("path").and_then(Value::as_str).is_some() {
        return export_bytes(app, p, "pdf", "file.printBooklet");
    }
    let name = format!("{}.pdf", app.session.active().ok_or("no document")?.doc.title);
    ask_then_export(app, &name, p.clone(), move |app, q| {
        export_bytes(app, q, "pdf", "file.printBooklet").inspect_err(|e| {
            let mut d = dialog;
            d.fields.insert("status".into(), json!(e));
            d.announce_status = true;
            app.ui.dialog = Some(d);
        })
    })
}

/// Browser callers use the same writers as the menu. Encoding alone is not a successful export.
pub(super) fn web_export(app: &mut DesignApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let ext = match id {
        "file.exportPdf" => "pdf",
        "file.printBooklet" if p.get("print").and_then(Value::as_bool) == Some(true) => {
            return Some(Err("Aha Folio can't print in the browser. Export the booklet as a PDF instead.".into()));
        }
        "file.printBooklet" => "pdf",
        "file.exportIdml" => "idml",
        "file.exportEpub" | "file.exportFixedEpub" => "epub",
        "file.exportHtml" => "html",
        "file.exportPptx" => "pptx",
        "file.exportXml" => "xml",
        "file.exportText" => match p.get("format").and_then(Value::as_str) {
            Some("rtf") => "rtf",
            _ => "txt",
        },
        "snippet.export" | "style.save" => "designcraft",
        "swatch.save" => "ase",
        "file.exportPng" | "file.exportJpeg" => {
            let mut params = p.as_object().cloned().unwrap_or_default();
            params.insert("format".into(), json!(if id == "file.exportPng" { "png" } else { "jpeg" }));
            return Some(export_images(app, &Value::Object(params)));
        }
        "preset.export" => return crate::presets_dialog::command(app, "app.exportPresets", p),
        "file.exportBatch" => return Some(crate::export_batch_dialog::export_in_browser(app, p)),
        _ => return None,
    };
    Some(export_bytes(app, p, ext, id))
}

/// Internal encoder calls deliberately bypass the browser delivery aliases.
pub(crate) fn encode_export(app: &mut DesignApp, command: &str, params: Value) -> Result<Value, String> {
    if app.services.is_web() { app.session.execute(command, &params).map_err(|e| e.to_string()) } else { app.run(command, params) }
}

fn decoded_export(result: &Value) -> Result<Vec<u8>, String> {
    let base64 = result["base64"].as_str().filter(|s| !s.is_empty()).ok_or("no export bytes")?;
    Ok(designcraft_engine::cmd::base64_decode(base64))
}

pub(super) fn export_bytes(app: &mut DesignApp, p: &Value, ext: &str, cmd: &str) -> Result<Value, String> {
    let st = app.session.active().ok_or("no document")?;
    let Some(path) = p.get("path").and_then(Value::as_str).map(str::to_string) else {
        let name = format!("{}.{ext}", st.doc.title);
        let (ext, cmd) = (ext.to_string(), cmd.to_string());
        return ask_then_export(app, &name, p.clone(), move |app, q| export_bytes(app, q, &ext, &cmd));
    };
    // The caller's options go to the engine command; the path is ours.
    let mut params = match p {
        Value::Object(o) => Value::Object(o.iter().filter(|(k, _)| k.as_str() != "path").map(|(k, v)| (k.clone(), v.clone())).collect()),
        _ => json!({}),
    };
    if cmd == "file.exportText" && params.get("format").is_none() {
        let txt = craft_file_formats::detect(&path, &[]) == Some(craft_file_formats::Format::PlainText);
        params["format"] = json!(if txt { "txt" } else { "rtf" });
    }
    let r = encode_export(app, cmd, params)?;
    let bytes = match r["text"].as_str() {
        Some(t) => t.as_bytes().to_vec(),
        None => decoded_export(&r)?,
    };
    let path = if app.services.is_web() {
        let name = path.rsplit(['/', '\\']).next().filter(|name| !name.is_empty()).ok_or("no export file name")?;
        let download = app.services.download.as_mut().ok_or("no download service")?;
        download(name, &bytes)?;
        app.status(format!("Download started: {name}"));
        name.to_owned()
    } else {
        let write = app.services.write.as_mut().ok_or("no writer")?;
        write(&path, &bytes)?;
        path
    };
    // `warnings` is always a list, empty when nothing was reported: the engine's export
    // contract pins `"warnings": []` for the page reports, and a format that has no report
    // of its own (text, XML) would otherwise answer `null` — the same thing said two ways.
    let out = json!({"path": path, "bytes": bytes.len(), "warnings": r["warnings"].as_array().cloned().unwrap_or_default()});
    show_export_warnings(app, &path, &out);
    Ok(out)
}

/// What an export written to `path` left out or changed (`result["warnings"]`), shown to the user
/// as an import's warnings are; scripts and the CLI read them from the result.
fn show_export_warnings(app: &mut DesignApp, path: &str, result: &Value) {
    let file = std::path::Path::new(path).file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().to_string());
    app.show_warnings("Export Warnings", &file, result);
}

/// View › Separations Preview (`view.separations`): updates the plate, the hidden plates and the
/// ink limit and reports the plates of the spread nearest the view center.
pub(super) fn separations_view(app: &mut DesignApp, p: &Value) -> Result<Value, String> {
    let toggle = match p.get("toggle") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(v) => return Err(format!("`toggle`: an ink name, not {v}")),
    };
    if toggle.is_some() && (p.get("plate").is_some() || p.get("hide").is_some() || p.get("on") == Some(&Value::Bool(false))) {
        return Err("give `toggle` alone".into());
    }
    let mut sep = app.ui.separations.clone().unwrap_or_default();
    let mut on = app.ui.separations.is_some();
    // Names given are stored by the plate the current spread prints by that name (a spot named
    // `cyan` is not process Cyan), as the panel's plate rows send them. A name the spread doesn't
    // print, or any name with no spread separated, is stored by its PDF name, a process ink's in
    // title case, so one ink is always stored under one name.
    let names_given = matches!(p.get("plate"), Some(Value::String(_))) || matches!(p.get("hide"), Some(Value::Array(_)));
    let sheet = if app.session.active().is_some() && names_given { crate::separations::current_sheet(app).ok() } else { None };
    let plate_name = |s: &str| crate::separations::stored_name_on(sheet.as_deref(), s);
    match p.get("plate") {
        Some(Value::String(s)) if s.eq_ignore_ascii_case("all") || s.is_empty() => {
            sep.plate = None;
            sep.hidden.clear();
            on = true;
        }
        Some(Value::String(s)) => {
            sep.plate = Some(plate_name(s));
            on = true;
        }
        Some(Value::Null) => {
            sep.plate = None;
            on = false;
        }
        Some(v) => return Err(format!("`plate`: an ink name, \"all\" or null, not {v}")),
        None => {}
    }
    match p.get("hide") {
        None => {}
        Some(Value::Null) => {
            sep.hidden.clear();
            on = true;
        }
        Some(v) => {
            let names = v
                .as_array()
                .and_then(|a| a.iter().map(Value::as_str).collect::<Option<Vec<_>>>())
                .ok_or_else(|| format!("`hide`: a list of ink names, not {v}"))?;
            sep.hidden.clear();
            for name in names {
                let name = plate_name(name);
                if !sep.hidden.contains(&name) {
                    sep.hidden.push(name);
                }
            }
            on = true;
        }
    }
    match p.get("inkLimit") {
        Some(Value::Null) => sep.ink_limit = None,
        Some(v) => {
            let l = v.as_f64().filter(|l| l.is_finite() && *l >= 0.0).ok_or_else(|| format!("`inkLimit`: a percentage, not {v}"))?;
            sep.ink_limit = Some(l as f32);
            on = true;
        }
        None => {}
    }
    on |= sep.ink_limit.is_some() || toggle.is_some();
    if let Some(v) = p.get("on").and_then(Value::as_bool) {
        on = v;
    }
    let mut warning = None;
    if on && let Some(name) = &toggle {
        if app.session.active().is_none() {
            return Err("no document".into());
        }
        let sheet = crate::separations::current_sheet(app)?;
        sep.toggle(name, &sheet);
        if sheet.ink(name).is_none() {
            warning = Some(format!("this spread prints no `{name}` plate"));
        }
    }
    // Turned off, the preview forgets its view: on again it starts with every plate shown.
    app.ui.separations = on.then_some(sep.clone());
    let mut out = json!({"on": on, "plate": sep.plate.as_deref().unwrap_or("all"), "inkLimit": sep.ink_limit, "hidden": sep.hidden});
    if on && app.session.active().is_some() {
        match crate::separations::current_sheet(app) {
            Ok(sheet) => {
                if let Some(name) = &sep.plate
                    && sheet.named(name).is_none()
                {
                    warning = Some(format!("this spread prints no `{name}` plate"));
                }
                out["spread"] = json!(sheet.spread);
                out["dpi"] = json!(sheet.plates.dpi);
                out["inks"] = sheet.inks().into_iter().map(|(name, spot)| json!({"name": name, "spot": spot})).collect();
                out["shown"] = json!(sep.shown(&sheet));
            }
            Err(e) => out["error"] = json!(e),
        }
    }
    if let Some(w) = warning {
        out["warning"] = json!(w);
    }
    Ok(out)
}

/// File › Export PDF…: ask for a path, export through `file.exportPdf` and write the bytes with the
/// platform writer (a download on the web). The name the export writes under is the one the
/// document's next export proposes (#2712).
pub(crate) fn export_pdf(app: &mut DesignApp, p: &Value) -> Result<Value, String> {
    export_pdf_named(app, p, true)
}

/// As [`export_pdf`], but `remember_name` says whether the name this export reads and writes is
/// the one the document's next *Export PDF…* proposes (#2712). The interactive PDF export keeps
/// its own naming: it neither reads nor writes that memory.
pub(super) fn export_pdf_named(app: &mut DesignApp, p: &Value, remember_name: bool) -> Result<Value, String> {
    let st = app.session.active().ok_or("no document")?;
    let Some(path) = p.get("path").and_then(Value::as_str).map(str::to_string) else {
        // A supplied title names the file, as it does in the dialog; else the name the document's
        // last export saved under, unchanged (#2712); else the document's own name.
        let name = match p.get("title").and_then(Value::as_str).filter(|t| !t.is_empty()) {
            Some(title) => format!("{title}.pdf"),
            None if remember_name => app.pdf_export_name().map_or_else(|| format!("{}.pdf", st.doc.title), str::to_owned),
            None => format!("{}.pdf", st.doc.title),
        };
        return ask_then_export(app, &name, p.clone(), move |app, q| export_pdf_named(app, q, remember_name));
    };
    let mut params = if p.is_object() { p.clone() } else { json!({}) };
    if let Some(o) = params.as_object_mut() {
        o.remove("path");
    }
    // A preset or the document's stored settings supply these themselves; a default here would override them.
    let named = params.get("preset").is_some_and(|v| !v.is_null()) || params.get("useDocumentSettings").and_then(Value::as_bool) == Some(true);
    if let Some(o) = params.as_object_mut().filter(|_| !named) {
        o.entry("bleed").or_insert(json!(true));
        o.entry("tagged").or_insert(json!(true));
        if app.ui.pdf_export.uses_global_flatten() && !app.ui.flattener.is_empty() {
            o.entry("flatten").or_insert(json!(app.ui.flattener));
        }
    }
    let r = encode_export(app, "file.exportPdf", params)?;
    let bytes = decoded_export(&r)?;
    let w = app.services.write.as_mut().ok_or("no writer")?;
    w(&path, &bytes)?;
    // The name this export wrote under is the one the document's next export proposes (#2712); a
    // write that failed leaves the previous name in place.
    if remember_name {
        app.remember_pdf_export_name(&path);
    }
    let out = json!({"path": path, "bytes": bytes.len(), "pages": r["pages"], "warnings": r["warnings"]});
    show_export_warnings(app, &path, &out);
    Ok(out)
}
