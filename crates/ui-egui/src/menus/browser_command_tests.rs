use std::{cell::RefCell, rc::Rc};

use craft_keymap::CommandRef;
use serde_json::{Value, json};

use crate::{BrowserSaveOutcome, DesignApp, Services, control};

#[test]
fn browser_open_reads_and_remembers_a_new_tab_without_saving_the_dirty_tab() {
    use crate::{BrowserOpenSelection, BrowserOpened};
    let bytes = disk_layout();
    let (mut app, downloads) = web_app();
    let history = Rc::new(RefCell::new(Vec::new()));
    let log = history.clone();
    app.services.browser_save = Some(Box::new(|_, _, _, _| panic!("Open must not start a save")));
    app.services.browser_open = Some(Box::new(move |picked| {
        log.borrow_mut().push("pick");
        let (log, bytes) = (log.clone(), bytes.clone());
        picked(Ok(Some(BrowserOpenSelection {
            name: "From disk.designcraft".into(),
            read: Box::new(move |done| {
                log.borrow_mut().push("read");
                done(Ok(BrowserOpened { bytes, remember: Some(Box::new(move |_| log.borrow_mut().push("remember"))) }));
            }),
        })));
        Ok(())
    }));
    app.run("file.new", json!({"title": "Unsaved layout"})).unwrap();
    app.run("frame.create", json!({"rect": [36, 36, 156, 102]})).unwrap();
    let original = app.session.active().unwrap();
    assert!(original.is_dirty());
    let original_uid = original.uid;
    let original_doc = original.doc.clone();

    app.run("app.openDialog", json!({})).unwrap();
    crate::web_open::poll(&mut app);
    assert_eq!(*history.borrow(), ["pick", "read", "remember"]);
    assert!(app.ui.dialog.is_none(), "Open needs no save answer");
    assert!(downloads.borrow().is_empty());
    assert_eq!(app.session.documents().len(), 2, "Open does not replace a Folio tab");
    let original = app.session.documents().iter().find(|d| d.uid == original_uid).unwrap();
    assert!(original.is_dirty() && std::sync::Arc::ptr_eq(&original.doc, &original_doc));
    let opened = app.session.active().unwrap();
    assert_ne!(opened.uid, original_uid);
    assert_eq!(opened.path.as_deref(), Some("From disk.designcraft"));
    assert!(opened.doc.spreads.iter().any(|s| !s.items.is_empty()));
    assert!(!opened.is_dirty());
    assert!(app.has_unsaved_work(), "the original tab still needs the leave warning");
}

fn disk_layout() -> Vec<u8> {
    let mut source = designcraft_engine::Session::new();
    source.execute("file.new", &json!({"title": "From disk"})).unwrap();
    source.execute("frame.create", &json!({"rect": [24, 24, 144, 90]})).unwrap();
    designcraft_engine::cmd::to_bytes(&source.active().unwrap().doc).unwrap()
}

#[test]
fn browser_open_only_reuses_real_idml_when_the_name_and_save_preference_allow_it() {
    use crate::{BrowserOpenSelection, BrowserOpened};
    use std::cell::Cell;

    let mut source = designcraft_engine::Session::new();
    source.execute("file.new", &json!({"title": "From InDesign"})).unwrap();
    let idml = designcraft_idml::export_idml(&source.active().unwrap().doc);
    for (name, preference, suggested, in_place) in [
        ("Import.idml", "designcraft", "Import.designcraft", false),
        ("Import.designcraft", "idml", "Import.designcraft.idml", false),
        ("Import.idml", "idml", "Import.idml", true),
    ] {
        let (mut app, _) = web_app();
        app.run("prefs.set", json!({"saveFormat": preference})).unwrap();
        let kept = Rc::new(Cell::new(None));
        let disk = Rc::new(RefCell::new(idml.clone()));
        let (open_kept, open_disk) = (kept.clone(), disk.clone());
        app.services.browser_open = Some(Box::new(move |picked| {
            let (kept, bytes) = (open_kept.clone(), open_disk.borrow().clone());
            picked(Ok(Some(BrowserOpenSelection {
                name: name.into(),
                read: Box::new(move |done| done(Ok(BrowserOpened { bytes, remember: Some(Box::new(move |uid| kept.set(Some(uid)))) }))),
            })));
            Ok(())
        }));
        let (save_kept, save_disk) = (kept.clone(), disk.clone());
        app.services.browser_save = Some(crate::services::mock_browser_save(move |uid, save_as, name, bytes, finish| {
            assert_eq!(name, suggested);
            if !save_as && save_kept.get() == Some(uid) {
                save_disk.replace(bytes.as_ref().clone());
            }
            finish(written(&name));
        }));

        app.run("app.openDialog", json!({})).unwrap();
        crate::web_open::poll(&mut app);
        let opened = app.session.active().unwrap();
        assert_eq!(opened.path.as_deref(), in_place.then_some(name));
        assert_eq!(kept.get(), in_place.then_some(opened.uid));
        app.run("frame.create", json!({"rect": [36, 36, 156, 102]})).unwrap();
        app.run("app.save", json!({})).unwrap();
        super::finish_browser_saves(&mut app, true);
        assert_eq!(*disk.borrow() != idml, in_place, "opening {name} with the {preference} preference");
        assert!(!app.has_unsaved_work());
    }
}

#[test]
fn same_named_open_does_not_drop_the_other_tabs_protection_from_a_failed_picker() {
    use crate::{BrowserOpenSelection, BrowserOpened};
    let (mut app, _) = web_app();
    let owner = Rc::new(std::cell::Cell::new(None));
    let written_owner = owner.clone();
    app.services.browser_save = Some(crate::services::mock_browser_save(move |uid, save_as, name, _, finish| {
        if save_as {
            finish(BrowserSaveOutcome::PickerUnwritten { affected: written_owner.take().into_iter().collect() });
        } else {
            written_owner.set(Some(uid));
            finish(written(&name));
        }
    }));
    let remember_owner = owner.clone();
    let other_file = disk_layout();
    app.services.browser_open = Some(Box::new(move |picked| {
        let (bytes, remember_owner) = (other_file.clone(), remember_owner.clone());
        picked(Ok(Some(BrowserOpenSelection {
            name: "Layout.designcraft".into(),
            read: Box::new(move |done| {
                done(Ok(BrowserOpened { bytes, remember: Some(Box::new(move |uid| remember_owner.set(Some(uid)))) }));
            }),
        })));
        Ok(())
    }));
    app.run("file.new", json!({"title": "Layout"})).unwrap();
    app.run("frame.create", json!({"rect": [36, 36, 156, 102]})).unwrap();
    app.run("app.save", json!({})).unwrap();
    super::finish_browser_saves(&mut app, true);
    let a = app.session.active().unwrap().uid;
    assert_eq!(owner.get(), Some(a));
    assert!(!app.has_unsaved_work());

    app.run("app.openDialog", json!({})).unwrap();
    crate::web_open::poll(&mut app);
    let b = app.session.active().unwrap().uid;
    assert_ne!(a, b);
    assert!(!app.has_unsaved_work());
    app.run("app.saveDialog", json!({})).unwrap(); // B picks A's file; the stream doesn't close.
    super::finish_browser_saves(&mut app, true);
    let a = app.session.document_mut(a).unwrap();
    assert!(a.is_dirty() && a.path.is_none(), "A still owned the picked file and lost its baseline");
    assert!(app.session.active().unwrap().is_dirty());
    assert!(app.has_unsaved_work());
}

#[test]
fn replacing_a_save_question_cancels_it_and_unblocks_later_save_and_close_commands() {
    for needs_gesture in [false, true] {
        let (mut app, _) = web_app();
        let writes = Rc::new(RefCell::new(Vec::new()));
        let received = writes.clone();
        app.services.browser_save = Some(crate::services::mock_browser_save(move |_, _, name, _, finish| received.borrow_mut().push((name, finish))));
        app.run("file.new", json!({"title": "Layout"})).unwrap();
        app.run("frame.create", json!({"rect": [24, 24, 144, 90], "content": "text", "text": "Hello"})).unwrap();
        if needs_gesture {
            app.run("app.save", json!({})).unwrap();
            let (_, finish) = writes.borrow_mut().pop().unwrap();
            finish(BrowserSaveOutcome::NeedsGesture);
            super::finish_browser_saves(&mut app, true);
            assert_eq!(app.ui.dialog.as_ref().unwrap().id, "continueBrowserSave");
        } else {
            app.run("note.new", json!({"text": "Do not lose this"})).unwrap();
            app.run("app.saveDialog", json!({"path": "Layout.idml"})).unwrap();
            assert_eq!(app.ui.dialog.as_ref().unwrap().id, "idmlLoss");
        }
        app.run("app.saveDialog", json!({"path": "Waiting.designcraft"})).unwrap();
        assert!(writes.borrow().is_empty());
        assert_eq!(page(&mut app, "command", json!({"command": "app.menus"}))["ok"], true);
        super::finish_browser_saves(&mut app, false);
        assert_eq!(app.ui.dialog.as_ref().unwrap().id, "menus");
        assert!(app.ui.status.contains("Save cancelled"));
        assert!(app.lossy_save.is_none());
        assert_eq!(page(&mut app, "ui.dialog.cancel", json!({}))["ok"], true);
        assert!(app.has_unsaved_work());
        super::finish_browser_saves(&mut app, true);
        let (name, finish) = writes.borrow_mut().pop().unwrap();
        assert_eq!(name, "Waiting.designcraft");
        finish(written(&name));
        super::finish_browser_saves(&mut app, true);
        assert_eq!(page(&mut app, "command", json!({"command": "file.close"}))["ok"], true);
        assert!(app.session.documents().is_empty());
    }
}

#[test]
fn browser_page_close_asks_on_every_try_after_an_unconfirmed_save() {
    for receipt in [BrowserSaveOutcome::Downloaded("Layout.designcraft".into()), BrowserSaveOutcome::PickerUnwritten { affected: vec![] }] {
        let (mut app, _) = web_app();
        let (mut receipt, original) = (Some(receipt), "Edited layout");
        app.services.browser_save = Some(crate::services::mock_browser_save(move |_, _, _, _, finish| finish(receipt.take().unwrap())));
        app.run("file.new", json!({"title": original})).unwrap();
        app.run("frame.create", json!({"rect": [36, 36, 156, 102]})).unwrap();
        app.run("app.save", json!({})).unwrap();
        super::finish_browser_saves(&mut app, true);
        let uid = app.session.active().unwrap().uid;
        app.run("file.new", json!({"title": "Other tab"})).unwrap();
        for method in ["command", "engine.execute", "ui.menu.invoke"] {
            let reply = page(&mut app, method, json!({"command": "file.close", "params": {"index": 0}}));
            assert_eq!(reply["ok"], true, "{reply}");
            let prompt = app.ui.dialog.as_ref().unwrap();
            assert_eq!(prompt.id, "closeDocument");
            assert_eq!(prompt.fields["uid"], uid);
            assert!(app.session.documents()[0].is_dirty() && app.has_unsaved_work());
            assert_eq!(app.session.documents().len(), 2);
            if method == "ui.menu.invoke" {
                break;
            }
            assert_eq!(page(&mut app, "ui.dialog.cancel", json!({}))["ok"], true);
        }
        app.ui.dialog.as_mut().unwrap().fields.insert("discard".into(), json!(true));
        assert_eq!(page(&mut app, "ui.dialog.confirm", json!({}))["ok"], true);
        assert_eq!(app.session.documents().len(), 1, "the already-answered close does not ask again");
        assert_eq!(app.session.active().unwrap().doc.title, "Other tab");
    }
}

#[test]
fn browser_page_menu_close_without_arguments_also_protects_the_active_tab() {
    let (mut app, _) = web_app();
    app.run("file.new", json!({})).unwrap();
    app.run("frame.create", json!({"rect": [36, 36, 156, 102]})).unwrap();
    let reply = page(&mut app, "ui.menu.invoke", json!({"command": "file.close"}));
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(app.ui.dialog.as_ref().unwrap().id, "closeDocument");
    assert!(app.has_unsaved_work());
}

#[test]
fn browser_page_revert_cannot_replace_an_edited_tab_or_one_with_a_write_pending() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Layout.designcraft");
    std::fs::write(&path, disk_layout()).unwrap();
    for (method, params) in [
        ("command", json!({"command": "file.revert"})),
        ("engine.execute", json!({"command": "file.revert", "params": {}})),
        ("ui.menu.invoke", json!({"command": "file.revert"})),
        ("ui.menu.invoke", json!({"command": "file.revert", "params": {}})),
    ] {
        let (mut app, _) = web_app();
        app.session.execute("file.open", &json!({"path": path})).unwrap();
        // Even a clean tab must not be replaced while a write is outstanding.
        app.services.browser_save = Some(crate::services::mock_browser_save(|_, _, _, _, _| {}));
        app.run("app.save", json!({})).unwrap();
        assert!(app.web_saves.pending());
        let doc = app.session.active().unwrap().doc.clone();
        let reply = page(&mut app, method, params.clone());
        assert_eq!(reply["ok"], false, "{method}: {reply}");
        assert!(std::sync::Arc::ptr_eq(&app.session.active().unwrap().doc, &doc));

        // Fresh app with no pending write: the unsaved edit still cannot be replaced.
        let (mut app, _) = web_app();
        app.session.execute("file.open", &json!({"path": path})).unwrap();
        app.run("frame.create", json!({"rect": [36, 36, 156, 102]})).unwrap();
        let doc = app.session.active().unwrap().doc.clone();
        let reply = page(&mut app, method, params);
        assert_eq!(reply["ok"], false, "{method}: {reply}");
        assert!(std::sync::Arc::ptr_eq(&app.session.active().unwrap().doc, &doc));
        assert!(app.has_unsaved_work());
    }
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
