//! A file dropped from Finder while something else uses the index is copied by itself once
//! that work ends. Runs the real window code with no screen, on temporary folders.

use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use gpui_kit::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use tempfile::TempDir;

use crate::file_list::FileListEvent;
use crate::library::Library;
use crate::settings::{ModelChoice, ModelSetting, Settings, db_path, settings_path};
use crate::user_actions::FileAction;
use crate::workspace::Workspace;

/// `docs/` is the added folder; `letter.pdf` waits outside it, like on the desktop.
struct Setup {
    dir: TempDir,
    docs: PathBuf,
}

impl Setup {
    fn new() -> Setup {
        let dir = TempDir::new().unwrap();
        let docs = dir.path().canonicalize().unwrap().join("docs");
        fs::create_dir(&docs).unwrap();
        fs::create_dir(dir.path().join("app-data")).unwrap();
        fs::write(dir.path().join("letter.pdf"), b"letter").unwrap();
        Setup { dir, docs }
    }

    fn open_window<'a>(
        &self,
        cx: &'a mut TestAppContext,
    ) -> (Entity<Workspace>, &'a mut VisualTestContext) {
        // The folder watcher is a real thread.
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let app_data = self.dir.path().join("app-data");
        let settings = Settings {
            folders: vec![self.docs.clone()],
            model: ModelSetting::Chosen(ModelChoice::Hosted),
            ..Settings::default()
        };
        settings.save(&settings_path(&app_data)).unwrap();
        let (workspace, cx) = cx.add_window_view(|window, cx| {
            let library = cx.new(|cx| Library::new(Ok(app_data), cx));
            Workspace::new(Instant::now(), library, window, cx)
        });
        cx.run_until_parked();
        (workspace, cx)
    }

    /// What the file list sends when files are dropped on it.
    fn drop_letter(&self, workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
        let action = FileAction::CopyDropped {
            files: vec![self.dir.path().join("letter.pdf")],
            target: self.docs.clone(),
        };
        let list = workspace.read_with(cx, |workspace, _| workspace.file_list.clone());
        list.update(cx, |_, cx| cx.emit(FileListEvent::Act(action)));
    }

    fn assert_waits_then_copies(&self, workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
        let copy = self.docs.join("letter.pdf");
        workspace.update(cx, |workspace, cx| {
            assert!(workspace.index_in_use(cx), "the other work still runs");
            assert!(!workspace.waiting_drops.is_empty(), "the drop waits");
        });
        assert!(!copy.exists());

        // The work ends; the user does nothing more.
        cx.run_until_parked();

        assert_eq!(fs::read(&copy).unwrap(), b"letter");
        workspace.read_with(cx, |workspace, cx| {
            assert!(workspace.waiting_drops.is_empty());
            let footer = workspace.library.read(cx).footer();
            assert_eq!(footer.text(), "Copied to docs");
            let full = footer.hover();
            assert!(full.starts_with("Copied letter.pdf to docs"), "{full}");
        });
    }
}

#[gpui_kit::test]
fn a_drop_during_an_index_run_is_copied_when_the_run_ends(cx: &mut TestAppContext) {
    let setup = Setup::new();
    let (workspace, cx) = setup.open_window(cx);
    workspace.update(cx, |workspace, cx| {
        workspace
            .library
            .update(cx, |library, cx| library.start_sync(cx));
    });
    setup.drop_letter(&workspace, cx);
    setup.assert_waits_then_copies(&workspace, cx);
}

#[gpui_kit::test]
fn a_drop_while_the_chat_panel_works_is_copied_when_it_is_done(cx: &mut TestAppContext) {
    let setup = Setup::new();
    let (workspace, cx) = setup.open_window(cx);
    workspace.update(cx, |workspace, cx| {
        let db = workspace.library.read(cx).db_path().unwrap();
        // No such apply, so this ends at once; what counts is that the panel was busy.
        workspace
            .panel
            .update(cx, |panel, cx| panel.undo(db, Some(999), cx));
    });
    setup.drop_letter(&workspace, cx);
    setup.assert_waits_then_copies(&workspace, cx);
}

#[gpui_kit::test]
fn where_the_last_copy_is_stays_in_the_footer_through_the_first_runs(cx: &mut TestAppContext) {
    let setup = Setup::new();
    // What a quit leaves, and since then the original is gone and a new file is there.
    let hidden = setup.docs.join(".doc-packer-1.part");
    fs::write(&hidden, b"the whole lease").unwrap();
    fs::write(setup.docs.join("new.pdf"), b"new").unwrap();
    let db = db_path(&setup.dir.path().join("app-data"));
    doc_packer_core::db::IndexDb::open(&db).unwrap();
    let log = rusqlite::Connection::open(&db).unwrap();
    log.execute_batch(&format!(
        "INSERT INTO operations (id, kind, target_dir, created_at) VALUES (1, 'copy', '', 0);
         INSERT INTO file_actions (operation_id, from_path, to_path, hash, dev, ino, state)
         VALUES (1, '/gone/lease.pdf', '{}', '', 0, 0, 'copying');",
        hidden.display()
    ))
    .unwrap();

    let (workspace, cx) = setup.open_window(cx);
    workspace.update(cx, |workspace, cx| {
        workspace
            .library
            .update(cx, |library, cx| library.start_sync(cx));
    });
    cx.run_until_parked();
    workspace.update(cx, |workspace, cx| {
        workspace.library.update(cx, |library, _| {
            assert!(!library.rows().is_empty(), "the new file was found");
            let footer = library.footer();
            assert!(footer.text().contains("hidden file"), "{footer:?}");
            let full = footer.hover();
            assert!(full.contains(hidden.to_str().unwrap()), "{full}");
        });
    });

    // The user's next action takes the line, but the way to the file stays on hover.
    let list = workspace.read_with(cx, |workspace, _| workspace.file_list.clone());
    let rename = FileAction::Rename {
        file: setup.docs.join("new.pdf"),
        new_name: "newer.pdf".into(),
    };
    list.update(cx, |_, cx| cx.emit(FileListEvent::Act(rename)));
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, cx| {
        let footer = workspace.library.read(cx).footer();
        assert_eq!(footer.text(), "Renamed");
        let full = footer.hover();
        assert!(full.contains(hidden.to_str().unwrap()), "{full}");
    });

    // With nothing else to say, the footer says it again.
    workspace.update(cx, |workspace, cx| {
        workspace.file_action_starts(cx);
        let footer = workspace.library.read(cx).footer();
        assert!(footer.text().contains("hidden file"), "{footer:?}");
    });
}
