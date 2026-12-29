use std::{cell::RefCell, rc::Rc};

use craft_keymap::CommandRef;
use serde_json::{Value, json};

use crate::{DesignApp, Services, control};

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
