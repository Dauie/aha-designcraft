use std::{cell::RefCell, rc::Rc};

use craft_keymap::CommandRef;
use serde_json::{Value, json};

use crate::{BrowserSaveOutcome, DesignApp, Services, control};

#[test]
fn open_reads_the_picked_handle_only_after_save_and_remembers_the_result() {
    use crate::{BrowserOpenSelection, BrowserOpened};
    let (mut app, _) = web_app();
    let history = Rc::new(RefCell::new(Vec::new()));
    let writes = Rc::new(RefCell::new(Vec::new()));
    let (log, received) = (history.clone(), writes.clone());
    let file = Rc::new(RefCell::new(Vec::new()));
    app.services.browser_save = Some(Box::new(move |_, _, _, _| {
        log.borrow_mut().push("permission");
        let received = received.clone();
        Box::new(move |bytes, finish| received.borrow_mut().push((bytes, finish)))
    }));
    let (log, disk) = (history.clone(), file.clone());
    app.services.browser_open = Some(Box::new(move |picked| {
        log.borrow_mut().push("pick");
        let (log, disk) = (log.clone(), disk.clone());
        picked(Ok(Some(BrowserOpenSelection {
            name: "Layout.designcraft".into(),
            read: Box::new(move |done| {
                log.borrow_mut().push("read");
                done(Ok(BrowserOpened { bytes: disk.borrow().clone(), remember: Some(Box::new(move |_, _| log.borrow_mut().push("remember"))) }));
            }),
        })));
        Ok(())
    }));
    app.run("file.new", json!({"title":"Layout"})).unwrap();
    app.run("frame.create", json!({"rect":[24,24,144,90]})).unwrap();
    app.run("app.openDialog", json!({})).unwrap();
    crate::web_open::poll(&mut app);
    assert_eq!(*history.borrow(), ["pick"]);
    assert_eq!(app.ui.dialog.as_ref().unwrap().id, "openBrowserDocument");
    crate::dialogs::confirm(&mut app).unwrap();
    assert_eq!(*history.borrow(), ["pick", "permission"]);
    let (bytes, finish) = writes.borrow_mut().pop().unwrap();
    *file.borrow_mut() = bytes.as_ref().clone();
    finish(written("Layout.designcraft"));
    super::finish_browser_saves(&mut app, true);
    crate::web_open::poll(&mut app);
    assert_eq!(*history.borrow(), ["pick", "permission", "read", "remember"]);
    assert_eq!(app.session.documents().len(), 2, "Open does not replace a Folio tab");
    let opened = app.session.active().unwrap();
    assert!(opened.doc.spreads.iter().any(|s| !s.items.is_empty()));
    assert!(!opened.is_dirty());
}

#[test]
fn a_second_save_waits_for_the_receipt_and_contains_the_later_edit() {
    let (mut app, _) = web_app();
    let writes = Rc::new(RefCell::new(Vec::new()));
    let received = writes.clone();
    app.services.browser_save = Some(crate::services::mock_browser_save(move |_, save_as, name, bytes, finish| {
        received.borrow_mut().push((save_as, name, bytes, finish));
    }));
    app.run("file.new", json!({"title": "Layout"})).unwrap();
    app.run("frame.create", json!({"rect": [24, 24, 144, 90]})).unwrap();
    app.run("app.save", json!({})).unwrap();
    let (_, _, first, finish) = writes.borrow_mut().pop().unwrap();
    app.run("frame.create", json!({"rect": [36, 36, 156, 102]})).unwrap();
    app.run("app.saveDialog", json!({"path":"Second.designcraft"})).unwrap();
    assert!(writes.borrow().is_empty());
    finish(written("First.designcraft"));
    super::finish_browser_saves(&mut app, true);
    assert!(app.ui.status.contains("earlier version"));
    assert!(app.has_unsaved_work());
    let (save_as, name, second, finish) = writes.borrow_mut().pop().unwrap();
    assert!(save_as);
    assert_eq!(name, "Second.designcraft");
    let items = |bytes: &[u8]| designcraft_engine::cmd::from_bytes(bytes).unwrap().spreads[0].items.len();
    assert_eq!(items(&second), items(&first) + 1);
    finish(written(&name));
    super::finish_browser_saves(&mut app, true);
    assert!(!app.has_unsaved_work());
}

#[test]
fn continue_writes_the_already_encoded_snapshot_and_leaves_later_changes_unsaved() {
    let (mut app, _) = web_app();
    let writes = Rc::new(RefCell::new(Vec::new()));
    let received = writes.clone();
    app.services.browser_save = Some(crate::services::mock_browser_save(move |_, _, _, bytes, finish| {
        received.borrow_mut().push((bytes, finish));
    }));
    app.run("file.new", json!({"title":"Layout"})).unwrap();
    app.run("frame.create", json!({"rect":[24,24,144,90]})).unwrap();
    app.run("app.save", json!({})).unwrap();
    let (first, finish) = writes.borrow_mut().pop().unwrap();
    finish(BrowserSaveOutcome::NeedsGesture);
    super::finish_browser_saves(&mut app, true);
    assert_eq!(app.ui.dialog.as_ref().unwrap().id, "continueBrowserSave");
    assert!(app.has_unsaved_work());
    app.run("frame.create", json!({"rect":[36,36,156,102]})).unwrap();
    crate::dialogs::confirm(&mut app).unwrap();
    let (second, finish) = writes.borrow_mut().pop().unwrap();
    assert!(Rc::ptr_eq(&first, &second), "Continue must not encode again");
    finish(written("Layout.designcraft"));
    super::finish_browser_saves(&mut app, true);
    assert!(app.has_unsaved_work());
    assert!(app.ui.status.contains("earlier version"));
}

#[test]
fn browser_save_checks_its_format_and_the_existing_browser_open_budget() {
    let max = crate::BROWSER_DOCUMENT_MAX_BYTES;
    for name in ["Layout.designcraft", "Exchange.IDML"] {
        let rules = crate::browser_document_rules(name);
        assert!(rules.check(name, max).is_ok());
        assert!(rules.check(name, max + 1).is_err());
        assert!(rules.check("Layout.other", 1).is_err());
    }
    assert!(crate::browser_document_rules("Layout.designcraft").check("Layout.idml", 1).is_err());
}

fn written(name: &str) -> BrowserSaveOutcome {
    BrowserSaveOutcome::File { name: name.into(), suggested_name: None, displaced: None }
}

#[test]
fn equal_waiting_saves_merge_before_a_page_close() {
    let (mut app, _) = web_app();
    let writes = Rc::new(RefCell::new(Vec::new()));
    let received = writes.clone();
    app.services.browser_save = Some(crate::services::mock_browser_save(move |_, _, name, _, finish| received.borrow_mut().push((name, finish))));
    app.run("file.new", json!({"title": "Layout"})).unwrap();
    app.run("app.save", json!({})).unwrap();
    let (_, finish) = writes.borrow_mut().pop().unwrap();
    for _ in 0..3 {
        app.run("app.save", json!({})).unwrap();
    }
    assert!(writes.borrow().is_empty());
    let close = page(&mut app, "command", json!({"command":"file.close"}));
    assert_eq!(close["result"]["waitingForSave"], true, "{close}");
    assert!(app.has_unsaved_work());
    finish(written("First.designcraft"));
    super::finish_browser_saves(&mut app, true);
    assert_eq!(app.session.documents().len(), 1);
    let (name, finish) = writes.borrow_mut().pop().unwrap();
    finish(written(&name));
    super::finish_browser_saves(&mut app, true);
    assert!(writes.borrow().is_empty(), "one waiting Save, not three");
    assert!(app.session.documents().is_empty());
}

#[test]
fn cancelling_the_first_picker_drops_waiting_plain_saves_but_not_save_as() {
    let (mut app, _) = web_app();
    let writes = Rc::new(RefCell::new(Vec::new()));
    let received = writes.clone();
    app.services.browser_save =
        Some(crate::services::mock_browser_save(move |_, save_as, _, _, finish| received.borrow_mut().push((save_as, finish))));
    app.run("file.new", json!({"title": "Layout"})).unwrap();
    app.run("app.save", json!({})).unwrap();
    let (_, finish) = writes.borrow_mut().pop().unwrap();
    app.run("app.save", json!({})).unwrap();
    app.run("app.saveDialog", json!({})).unwrap();
    finish(BrowserSaveOutcome::PickerCancelled);
    super::finish_browser_saves(&mut app, true);
    let (save_as, finish) = writes.borrow_mut().pop().unwrap();
    assert!(save_as);
    finish(written("Layout.designcraft"));
    super::finish_browser_saves(&mut app, true);
    assert!(writes.borrow().is_empty());
}

#[test]
fn a_picker_that_may_have_truncated_the_file_drops_its_clean_baseline() {
    let (mut app, _) = web_app();
    let writes = Rc::new(RefCell::new(Vec::new()));
    let received = writes.clone();
    app.services.browser_save = Some(crate::services::mock_browser_save(move |_, _, name, _, finish| received.borrow_mut().push((name, finish))));
    app.run("file.new", json!({"title": "Layout"})).unwrap();
    app.run("app.save", json!({})).unwrap();
    writes.borrow_mut().pop().unwrap().1(written("Previously written.designcraft"));
    super::finish_browser_saves(&mut app, true);
    assert!(!app.has_unsaved_work());
    app.run("app.saveDialog", json!({})).unwrap();
    let uid = app.session.active().unwrap().uid;
    writes.borrow_mut().pop().unwrap().1(BrowserSaveOutcome::PickerUnwritten { affected: vec![uid] });
    super::finish_browser_saves(&mut app, true);
    assert!(app.session.active().unwrap().path.is_none());
    assert!(app.has_unsaved_work());
    assert!(app.ui.status.contains("may now be empty"));
}

// Run the production host policy on native without a filesystem writer or browser picker.
type Downloads = Rc<RefCell<Vec<(String, Vec<u8>)>>>;

fn web_app() -> (DesignApp, Downloads) {
    let downloads = Downloads::default();
    let sink = |downloads: Downloads| {
        Box::new(move |name: &str, bytes: &[u8]| {
            downloads.borrow_mut().push((name.into(), bytes.to_vec()));
            Ok(())
        })
    };
    let services = Services { download: Some(sink(downloads.clone())), write: Some(sink(downloads.clone())), ..Default::default() };
    (DesignApp::new(designcraft_engine::Session::new(), services), downloads)
}

fn page(app: &mut DesignApp, method: &str, params: Value) -> Value {
    let (req, _) = control::ControlRequest::new(method, params);
    let control::Outcome::Done(result) = control::handle(app, &egui::Context::default(), &req) else { panic!("expected a command result") };
    result
}

#[test]
fn browser_quit_package_and_old_community_links_are_hidden_and_cannot_run() {
    let (mut app, downloads) = web_app();
    app.run("file.new", json!({})).unwrap();
    app.run("frame.create", json!({"rect": [24, 24, 144, 90]})).unwrap();
    let file_menu = page(&mut app, "ui.menu.list", json!({}))["result"].to_string();
    let commands = page(&mut app, "engine.commands", json!({}))["result"].as_array().unwrap().clone();
    for id in ["app.quit", "app.packageDialog", "file.package", "help.discord", "help.website", "help.appPage"] {
        assert!(!super::shown(&app, id));
        assert!(!file_menu.contains(id), "menu: {id}");
        assert!(!commands.iter().any(|c| c["id"] == id), "command list: {id}");
        assert!(super::command_search(&app, id).is_empty(), "search: {id}");
        assert!(app.keymap.bindable(&CommandRef::new(id)).is_none(), "shortcut catalog: {id}");
        assert!(app.run("window.setShortcut", json!({"id": id, "shortcut": "Cmd+Shift+F8", "steal": true})).is_err(), "cannot bind {id}");
        assert_eq!(page(&mut app, "ui.menu.invoke", json!({"command": id}))["ok"], false);
        assert_eq!(page(&mut app, "command", json!({"command": id}))["ok"], false);
    }
    assert_eq!(page(&mut app, "app.quit", json!({}))["ok"], false);
    assert!(!app.quit_requested && !app.quit_without_asking && app.quitting.is_none());
    assert!(app.ui.dialog.is_none() && app.ui.pending_urls.is_empty());
    assert!(downloads.borrow().is_empty());
    assert!(app.has_unsaved_work());
    // The real source link is retained, not the original project's community or installer links.
    assert!(file_menu.contains("help.github"));
    assert_eq!(app.run("help.github", json!({})).unwrap()["url"], "https://github.com/storytold/designcraft");
    let native = DesignApp::new(designcraft_engine::Session::new(), Services::default());
    assert!(super::shown(&native, "app.quit") && super::shown(&native, "app.packageDialog"));
}

#[test]
fn dont_save_only_discards_that_tab_and_does_not_disarm_later_edits() {
    let (mut app, _) = web_app();
    for title in ["Keep", "Discard"] {
        app.run("file.new", json!({"title": title})).unwrap();
        app.run("frame.create", json!({"rect": [24, 24, 144, 90]})).unwrap();
    }
    let discard_active = |app: &mut DesignApp| {
        super::close_document(app, None);
        app.ui.dialog.as_mut().unwrap().fields.insert("discard".into(), json!(true));
        crate::dialogs::confirm(app).unwrap();
    };
    discard_active(&mut app);
    assert_eq!(app.session.documents().len(), 1);
    assert_eq!(app.session.active().unwrap().doc.title, "Keep");
    assert!(app.has_unsaved_work(), "another dirty tab still needs the leave warning");
    discard_active(&mut app);
    assert!(!app.has_unsaved_work());
    app.run("file.new", json!({"title": "Later"})).unwrap();
    app.run("frame.create", json!({"rect": [24, 24, 144, 90]})).unwrap();
    assert!(app.has_unsaved_work(), "the browser leave warning is rearmed by new work");
}

#[test]
fn browser_export_commands_download_bytes_instead_of_reporting_an_engine_path() {
    let (mut app, downloads) = web_app();
    let dir = tempfile::tempdir().unwrap();
    app.run("file.new", json!({"title": "Layout"})).unwrap();
    let item = app.run("frame.create", json!({"rect": [24, 24, 144, 90]})).unwrap()["id"].clone();
    app.run("selection.set", json!({"ids": [item]})).unwrap();
    let idml = dir.path().join("Export.idml");
    let snippet = dir.path().join("Selection.designcraft");
    let preset = dir.path().join("Preset.json");
    app.run("file.savePreset", json!({"name": "Handout", "width": 400, "height": 600})).unwrap();
    for (command, params, name) in [
        ("file.exportIdml", json!({"path": idml}), "Export.idml"),
        ("snippet.export", json!({"path": snippet}), "Selection.designcraft"),
        ("preset.export", json!({"path": preset, "kind": "document", "name": "Handout"}), "Preset.json"),
        ("file.exportPdf", json!({}), "Layout.pdf"),
    ] {
        let reply = page(&mut app, "command", json!({"command": command, "params": params}));
        assert_eq!(reply["ok"], true, "{command}: {reply}");
        let (actual, bytes) = downloads.borrow_mut().pop().unwrap_or_else(|| panic!("{command} did not download {name}"));
        assert_eq!(std::path::Path::new(&actual).file_name().unwrap(), name);
        match command {
            "file.exportIdml" => assert!(designcraft_idml::is_idml(&bytes)),
            "snippet.export" => assert!(designcraft_engine::cmd::is_document(&bytes)),
            "preset.export" => assert!(serde_json::from_slice::<Value>(&bytes).is_ok()),
            _ => assert!(bytes.starts_with(b"%PDF-")),
        }
        assert!(downloads.borrow().is_empty(), "one download per single-file export");
    }
    assert!(!idml.exists() && !snippet.exists() && !preset.exists());
    assert!(app.has_unsaved_work(), "export never saves the source document");
}
