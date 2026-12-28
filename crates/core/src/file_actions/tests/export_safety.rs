//! A pack exported as one PDF: a quit at each step, a failed log, and originals that are gone.

use super::file_safety::{save_as_new, with_db_file};
use super::*;
use crate::apply::KeepReason;
use crate::apply::export::{ExportError, save};
use crate::db::Original;
use std::io::Write as _;
use std::time::Duration;

const PDF: &[u8] = b"%PDF all documents";

/// Two documents of the pack, outside the added folders so the index has nothing else to find.
fn originals(s: &Setup) -> Vec<Original> {
    let mut originals = Vec::new();
    for (name, bytes) in [("p60.pdf", &b"p60 bytes"[..]), ("payslip.jpg", b"payslip")] {
        let path = s.outside.join(name);
        fs::write(&path, bytes).unwrap();
        let hash = blake3::hash(bytes).to_hex().to_string();
        originals.push(Original { path, hash });
    }
    originals
}

/// Each change makes the PDF the last place a document is as it was.
const LOSE_ONE: [fn(&Path); 3] = [
    |path| fs::remove_file(path).unwrap(),
    |path| fs::write(path, b"other").unwrap(),
    |path| {
        fs::remove_file(path).unwrap();
        fs::create_dir(path).unwrap();
    },
];

/// Where a quit may stop the export, in the order the steps run.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Quit {
    OperationLogged,
    OriginalsLogged,
    HiddenEmpty,
    HiddenCutOff,
    HiddenWhole,
    /// The rename is done, but its log row was never saved.
    NamedNotLogged,
    /// exFAT: the second write, to the real name.
    SecondCutOff,
    SecondWhole,
}

const EVERY_QUIT: [Quit; 8] = [
    Quit::OperationLogged,
    Quit::OriginalsLogged,
    Quit::HiddenEmpty,
    Quit::HiddenCutOff,
    Quit::HiddenWhole,
    Quit::NamedNotLogged,
    Quit::SecondCutOff,
    Quit::SecondWhole,
];

/// What an export into `visa/` that stopped at `quit` leaves on the disk and in the log.
fn quit_export(s: &Setup, quit: Quit) {
    let visa = s.path("visa");
    let operation_id = s.db.start_apply(visa.to_str().unwrap()).unwrap();
    if quit == Quit::OperationLogged {
        return;
    }
    let hash = blake3::hash(PDF).to_hex().to_string();
    s.db.log_export(operation_id, &hash, &originals(s)).unwrap();
    if quit == Quit::OriginalsLogged {
        return;
    }
    let mut hidden = start_copy(&Job {
        db: &s.db,
        operation_id,
        content: Content::Bytes(PDF),
        folder: &visa,
        stem: "pack",
        ext: "pdf",
        log_as: LogAs::Apply,
    })
    .unwrap();
    let written = match quit {
        Quit::HiddenEmpty => 0,
        Quit::HiddenCutOff => 6,
        _ => PDF.len(),
    };
    hidden.file.write_all(&PDF[..written]).unwrap();
    let named = visa.join("pack.pdf");
    if quit == Quit::NamedNotLogged {
        fs::rename(&hidden.path, &named).unwrap();
    }
    if matches!(quit, Quit::SecondCutOff | Quit::SecondWhole) {
        let written = if quit == Quit::SecondWhole {
            PDF.len()
        } else {
            6
        };
        fs::write(&named, &PDF[..written]).unwrap();
        let ino = Stamp::at(&named).unwrap().id.1;
        let hidden = hidden.path.to_str().unwrap();
        s.db.log_half_written(operation_id, hidden, named.to_str().unwrap(), ino)
            .unwrap();
    }
    app_is_gone(hidden);
}

fn assert_not_indexed(s: &mut Setup, quit: Quit) {
    let root = s.root.clone();
    s.db.reindex(&[&root]).unwrap();
    assert_eq!(s.indexed_paths(), [s.path("passport.pdf")], "{quit:?}");
    assert!(s.db.matches_disk(&[&root]).unwrap(), "{quit:?}");
}

#[test]
fn a_quit_at_any_step_never_puts_a_pack_pdf_in_the_index() {
    for quit in EVERY_QUIT {
        let mut s = Setup::new();
        quit_export(&s, quit);
        // Before the clean-up too: the start-up index run may be first.
        assert_not_indexed(&mut s, quit);

        assert_eq!(remove_unfinished_copies(&s.db, &s.roots()).unwrap(), []);
        assert_not_indexed(&mut s, quit);
        let whole = matches!(quit, Quit::NamedNotLogged | Quit::SecondWhole);
        let expected: &[&str] = if whole { &["pack.pdf"] } else { &[] };
        assert_eq!(names(&s.path("visa")), expected, "{quit:?}");
        assert!(s.db.unfinished_copies().unwrap().is_empty(), "{quit:?}");
        assert!(s.db.half_written_copies().unwrap().is_empty(), "{quit:?}");
    }
}

#[test]
fn the_next_start_keeps_a_cut_short_pdf_when_an_original_is_gone_or_changed() {
    for quit in [Quit::HiddenCutOff, Quit::HiddenWhole, Quit::SecondCutOff] {
        for lose in LOSE_ONE {
            let mut s = Setup::new();
            quit_export(&s, quit);
            // The second one, so every original is looked at.
            let lost = s.outside.join("payslip.jpg");
            lose(&lost);
            let before = names(&s.path("visa"));

            let kept = remove_unfinished_copies(&s.db, &s.roots()).unwrap();

            assert_eq!(kept.len(), 1, "{quit:?}");
            assert!(kept[0].is_pack_pdf);
            assert_eq!(kept[0].original, lost);
            assert_eq!(kept[0].cut_off.is_some(), quit == Quit::SecondCutOff);
            assert_eq!(names(&s.path("visa")), before);
            assert_not_indexed(&mut s, quit);
        }
    }
    // Nothing was written yet, so there is nothing to lose.
    let s = Setup::new();
    quit_export(&s, Quit::HiddenEmpty);
    fs::remove_file(s.outside.join("p60.pdf")).unwrap();
    assert_eq!(remove_unfinished_copies(&s.db, &s.roots()).unwrap(), []);
    assert!(names(&s.path("visa")).is_empty());
}

#[test]
fn undo_keeps_the_pdf_when_an_original_is_gone_or_changed() {
    for lose in LOSE_ONE {
        let s = Setup::new();
        let (operation, file) = save(&s.db, "Pack", &s.path("visa"), PDF, &originals(&s)).unwrap();
        lose(&s.outside.join("payslip.jpg"));

        let undone = apply::undo(&s.db, operation).unwrap();
        assert_eq!(undone.kept[0].reason, KeepReason::SourceGone);
        assert_eq!(fs::read(&file.path).unwrap(), PDF);

        // Once every original is back, it may go.
        let _ = fs::remove_dir(s.outside.join("payslip.jpg"));
        originals(&s);
        let undone = apply::undo(&s.db, operation).unwrap();
        assert_eq!(undone.removed, [file.path]);
    }
}

#[test]
fn undo_follows_an_original_the_user_moved_in_the_list() {
    let s = Setup::new();
    let passport = Original {
        path: s.path("passport.pdf"),
        hash: blake3::hash(b"passport bytes").to_hex().to_string(),
    };
    let (operation, file) = save(&s.db, "Pack", &s.outside, PDF, &[passport]).unwrap();
    let files = [s.path("passport.pdf")];
    move_files(&s.db, &s.roots(), &files, &s.path("visa")).unwrap();

    assert_eq!(apply::undo(&s.db, operation).unwrap().removed, [file.path]);
}

#[test]
fn undo_keeps_the_pdf_when_an_original_goes_while_it_waits_for_the_log() {
    let mut s = Setup::new();
    let other_app = with_db_file(&mut s);
    let originals = originals(&s);
    let (operation, file) = save(&s.db, "Pack", &s.path("visa"), PDF, &originals).unwrap();
    other_app.execute_batch("BEGIN IMMEDIATE").unwrap();
    let undone = std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            fs::remove_file(&originals[1].path).unwrap();
            other_app.execute_batch("COMMIT").unwrap();
        });
        apply::undo(&s.db, operation).unwrap()
    });
    assert_eq!(undone.kept[0].reason, KeepReason::SourceGone);
    assert!(file.path.exists());
}

#[test]
fn an_export_that_cannot_log_leaves_nothing_and_never_touches_the_users_file() {
    for table in [
        "operations",
        "exports",
        "export_originals",
        "file_actions",
        "operation_files",
    ] {
        for no_safe_rename in [false, true] {
            NO_SAFE_RENAME.set(no_safe_rename);
            let mut s = Setup::new();
            let other = with_db_file(&mut s);
            let theirs = s.path("visa/pack.pdf");
            fs::write(&theirs, b"their own pack").unwrap();
            other
                .execute_batch(&format!(
                    "CREATE TRIGGER no_log BEFORE INSERT ON {table}
                     BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END"
                ))
                .unwrap();

            let err = save(&s.db, "Pack", &s.path("visa"), PDF, &originals(&s)).unwrap_err();

            let while_writing = ["file_actions", "operation_files"].contains(&table);
            assert_eq!(
                matches!(err, ExportError::NotSaved(_)),
                while_writing,
                "{table}"
            );
            assert_eq!(names(&s.path("visa")), ["pack.pdf"], "{table}");
            assert_eq!(fs::read(&theirs).unwrap(), b"their own pack");
        }
    }
    NO_SAFE_RENAME.set(false);
}

#[test]
fn a_file_saved_under_the_pdfs_name_during_the_export_is_never_deleted() {
    let mut s = Setup::new();
    let other_app = with_db_file(&mut s);
    let theirs = s.path("visa/pack.pdf");
    let visa = s.path("visa");
    let hash = blake3::hash(PDF).to_hex().to_string();
    let operation_id = s.db.start_apply(visa.to_str().unwrap()).unwrap();
    s.db.log_export(operation_id, &hash, &originals(&s))
        .unwrap();
    let job = Job {
        db: &s.db,
        operation_id,
        content: Content::Bytes(PDF),
        folder: &visa,
        stem: "pack",
        ext: "pdf",
        log_as: LogAs::Apply,
    };
    let mut hidden = start_copy(&job).unwrap();
    // The log is busy until the export gives up, so it must clean up after itself.
    other_app.execute_batch("BEGIN IMMEDIATE").unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            save_as_new(&theirs, b"their own pack");
        });
        copy::finish_copy(&job, &mut hidden).unwrap_err()
    });
    assert_eq!(fs::read(&theirs).unwrap(), b"their own pack");
}

#[test]
fn a_disk_without_a_safe_rename_gets_a_suffix_and_undo_removes_only_ours() {
    let s = Setup::new();
    let theirs = s.path("visa/pack.pdf");
    fs::write(&theirs, b"their own pack").unwrap();
    NO_SAFE_RENAME.set(true);
    let (operation, file) = save(&s.db, "Pack", &s.path("visa"), PDF, &originals(&s)).unwrap();
    NO_SAFE_RENAME.set(false);
    assert_eq!(file.path, s.path("visa/pack-2.pdf"));
    assert_eq!(fs::read(&file.path).unwrap(), PDF);

    assert_eq!(apply::undo(&s.db, operation).unwrap().removed, [file.path]);
    assert_eq!(names(&s.path("visa")), ["pack.pdf"]);
    assert_eq!(fs::read(&theirs).unwrap(), b"their own pack");
}

#[test]
fn a_pack_pdf_dragged_in_from_finder_is_copied_but_never_indexed() {
    let mut s = Setup::new();
    let (_, file) = save(&s.db, "Pack", &s.outside, PDF, &originals(&s)).unwrap();
    let visa = s.path("visa");
    let report = copy_dropped_files(&s.db, &s.roots(), &[file.path], &visa).unwrap();
    assert_eq!(report.done.len(), 1);
    assert_eq!(names(&visa), ["pack.pdf"]);
    let root = s.root.clone();
    s.db.reindex(&[&root]).unwrap();
    assert_eq!(s.indexed_paths(), [s.path("passport.pdf")]);
}

/// One start can find both, and each keeps its own rule.
#[test]
fn a_filled_form_always_stays_and_a_pack_pdf_only_if_an_original_is_lost() {
    const FILLED: &[u8] = b"form with what the user typed %%EOF";
    for is_lost in [false, true] {
        let s = Setup::new();
        let form = s.path("passport.pdf");
        let mut hidden = start_copy(&Job {
            db: &s.db,
            operation_id: s.db.start_action(ActionKind::Fill, "/docs").unwrap(),
            content: Content::Filled {
                original: form.to_str().unwrap(),
                pdf: FILLED,
            },
            folder: &s.root,
            stem: "passport (filled)",
            ext: "pdf",
            log_as: LogAs::UserCopy {
                add_to_index: false,
            },
        })
        .unwrap();
        hidden.file.write_all(FILLED).unwrap();
        let filled = app_is_gone(hidden);
        quit_export(&s, Quit::HiddenWhole);
        if is_lost {
            fs::remove_file(s.outside.join("p60.pdf")).unwrap();
        }

        let mut kept = remove_unfinished_copies(&s.db, &s.roots()).unwrap();

        kept.sort_by_key(|kept| kept.is_pack_pdf);
        assert_eq!(kept.len(), if is_lost { 2 } else { 1 });
        assert!(kept[0].filled && !kept[0].is_pack_pdf);
        assert_eq!(kept[0].hidden, filled);
        assert_eq!(fs::read(&filled).unwrap(), FILLED);
        assert_eq!(names(&s.path("visa")).len(), usize::from(is_lost));
        if is_lost {
            assert!(kept[1].is_pack_pdf && !kept[1].filled);
        }
    }
}
