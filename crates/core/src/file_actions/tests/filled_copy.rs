//! "Save a filled copy" (ADR 0010).

use super::*;

const FILLED: &[u8] = b"passport bytes and what the user typed %%EOF";

fn save(s: &Setup) -> ActionReport {
    save_filled_copy(&s.db, &s.roots(), &s.path("passport.pdf"), FILLED).unwrap()
}

#[test]
fn a_filled_copy_is_saved_next_to_the_original_which_never_changes() {
    let mut s = Setup::new();
    let original = s.path("passport.pdf");
    let before = Stamp::at(&original).unwrap();
    let report = save(&s);
    let copy = s.path("passport (filled).pdf");
    let done = DoneFile {
        from: original.clone(),
        to: copy.clone(),
    };
    assert_eq!(report.done, [done]);
    assert_eq!(fs::read(&copy).unwrap(), FILLED);
    assert_eq!(fs::read(&original).unwrap(), b"passport bytes");
    assert!(before.still_at(&original));
    assert!(s.db.unfinished_copies().unwrap().is_empty());

    // The next re-index finds it as new, so it gets a label like any other document.
    let root = s.root.clone();
    assert_eq!(s.indexed_paths(), std::slice::from_ref(&original));
    s.db.reindex(&[&root]).unwrap();
    assert_eq!(s.indexed_paths(), [copy, original]);
}

#[test]
fn a_filled_copy_never_overwrites() {
    let s = Setup::new();
    save(&s);
    let first = s.path("passport (filled).pdf");
    fs::write(&first, b"edited since").unwrap();
    assert_eq!(save(&s).done[0].to, s.path("passport (filled)-2.pdf"));
    assert_eq!(fs::read(&first).unwrap(), b"edited since");
}

#[test]
fn a_filled_copy_is_saved_only_inside_an_added_folder() {
    let s = Setup::new();
    let letter = outside_letter(&s);
    let refused = save_filled_copy(&s.db, &s.roots(), &letter, FILLED).unwrap_err();
    assert!(matches!(refused, ActionError::TargetOutside { .. }));
    // Also not through a folder that was swapped for a link to elsewhere.
    fs::write(s.path("visa/form.pdf"), b"form").unwrap();
    let moved_out = swap_visa_for_a_link_outside(&s);
    let refused = save_filled_copy(&s.db, &s.roots(), &s.path("visa/form.pdf"), FILLED);
    assert!(matches!(refused, Err(ActionError::TargetOutside { .. })));
    assert_eq!(names(&moved_out), ["form.pdf"]);
}

#[test]
fn a_form_with_a_very_long_name_can_be_saved() {
    let s = Setup::new();
    for (letter, kept) in [('a', 238), ('😀', 119)] {
        let long: String = std::iter::repeat_n(letter, 251 / letter.len_utf16()).collect();
        let form = s.path(&format!("{long}.pdf"));
        fs::write(&form, b"form").unwrap();
        for ending in ["", "-2"] {
            let report = save_filled_copy(&s.db, &s.roots(), &form, FILLED).unwrap();
            let start: String = std::iter::repeat_n(letter, kept).collect();
            let name = format!("{start} (filled){ending}.pdf");
            assert_eq!(report.done[0].to, s.path(&name));
        }
    }
}

#[test]
fn undo_never_touches_a_filled_copy() {
    let s = Setup::new();
    let copy = s.path("passport (filled).pdf");
    let report = save(&s);
    let reason = |roots: &[PathBuf]| {
        let undone = undo_action(&s.db, roots, report.operation_id).unwrap();
        assert_eq!(undone.kind, ActionKind::Fill);
        assert!(undone.undone.is_empty());
        assert_eq!(undone.kept[0].path, copy);
        undone.kept[0].reason.clone()
    };
    let before = Stamp::at(&copy).unwrap();
    assert_eq!(reason(&s.roots()), UndoKeep::OnlyCopy);
    assert_eq!(reason(&[]), UndoKeep::OnlyCopy);
    assert!(before.still_at(&copy));
    fs::remove_file(&copy).unwrap();
    assert_eq!(reason(&s.roots()), UndoKeep::Gone);
}

/// The save of a filled copy up to where the app quit, with `written` of its bytes there.
fn quit_while_saving(s: &Setup, written: &[u8]) -> PathBuf {
    use std::io::Write;
    let original = s.path("passport.pdf");
    let mut hidden = start_copy(&fill_job(s, original.to_str().unwrap())).unwrap();
    hidden.file.write_all(written).unwrap();
    app_is_gone(hidden)
}

fn fill_job<'a>(s: &'a Setup, original: &'a str) -> Job<'a> {
    let folder = s.root.to_str().unwrap();
    Job {
        operation_id: s.db.start_action(ActionKind::Fill, folder).unwrap(),
        content: Content::Filled {
            original,
            pdf: FILLED,
        },
        stem: "passport (filled)",
        ..copy_job(s, original, &s.root)
    }
}

#[test]
fn the_next_start_keeps_a_whole_filled_copy_and_removes_a_cut_off_one() {
    let s = Setup::new();
    let clean_up = || remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    let cut_off = quit_while_saving(&s, &FILLED[..9]);
    assert!(clean_up().is_empty());
    assert!(!cut_off.exists());

    let hidden = quit_while_saving(&s, FILLED);
    let kept = KeptCopy {
        original: s.path("passport.pdf"),
        is_pack_pdf: false,
        hidden: hidden.clone(),
        cut_off: None,
        filled: true,
    };
    // Each start says so again, until the user has dealt with it.
    for _ in 0..2 {
        assert_eq!(clean_up(), std::slice::from_ref(&kept));
        assert_eq!(fs::read(&hidden).unwrap(), FILLED);
    }
    fs::rename(&hidden, s.path("passport (filled).pdf")).unwrap();
    assert!(clean_up().is_empty());
    assert!(s.db.unfinished_copies().unwrap().is_empty());
}

#[test]
fn a_filled_copy_that_cannot_be_read_at_the_start_stays() {
    use std::os::unix::fs::PermissionsExt;
    let s = Setup::new();
    let hidden = quit_while_saving(&s, FILLED);
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o000)).unwrap();
    remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    assert!(hidden.exists());
    assert_eq!(s.db.unfinished_copies().unwrap(), [hidden]);
}

/// The footer says where the hidden copy is, so the user may sign or edit it before they give
/// it a name.
#[test]
fn a_hidden_filled_copy_that_was_edited_is_never_removed() {
    let s = Setup::new();
    let hidden = quit_while_saving(&s, FILLED);
    let longer = [FILLED, b" signed"].concat();
    for edited in [b"signed %%EOF".as_slice(), &longer] {
        fs::write(&hidden, edited).unwrap();
        let kept = remove_unfinished_copies(&s.db, &s.roots()).unwrap();
        assert_eq!(kept[0].hidden, hidden);
        assert_eq!(fs::read(&hidden).unwrap(), edited);
    }

    // Also if the disk made a second write of it necessary, and that one is whole.
    let same_size = [b'x'; FILLED.len()];
    for edited in [b"signed %%EOF".as_slice(), &same_size] {
        let s = Setup::new();
        let (hidden, _) = quit_in_the_second_write(&s, FILLED);
        fs::write(&hidden, edited).unwrap();
        remove_unfinished_copies(&s.db, &s.roots()).unwrap();
        assert_eq!(fs::read(&hidden).unwrap(), edited);
    }
}

/// A quit on an exFAT disk, where the whole hidden copy is copied once more to its real name.
fn quit_in_the_second_write(s: &Setup, written: &[u8]) -> (PathBuf, PathBuf) {
    let hidden = quit_while_saving(s, FILLED);
    let named = s.path("passport (filled).pdf");
    fs::write(&named, written).unwrap();
    let ino = Stamp::at(&named).unwrap().id.1;
    let [hidden_text, named_text] = [&hidden, &named].map(|path| path.to_str().unwrap());
    s.db.log_half_written(1, hidden_text, named_text, ino)
        .unwrap();
    (hidden, named)
}

#[test]
fn a_quit_in_the_second_write_leaves_one_whole_filled_copy() {
    let s = Setup::new();
    let (hidden, named) = quit_in_the_second_write(&s, &FILLED[..9]);
    let kept = remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].filled);
    assert_eq!(kept[0].cut_off.as_ref(), Some(&named));
    assert_eq!(fs::read(&hidden).unwrap(), FILLED);

    let s = Setup::new();
    let (hidden, named) = quit_in_the_second_write(&s, FILLED);
    let kept = remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    assert!(kept.is_empty(), "{kept:?}");
    assert!(!hidden.exists());
    assert_eq!(fs::read(&named).unwrap(), FILLED);
    // Same size, but not the same bytes: the hidden one is the only whole one.
    let s = Setup::new();
    let (hidden, _) = quit_in_the_second_write(&s, &[b'x'; FILLED.len()]);
    remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    assert_eq!(fs::read(&hidden).unwrap(), FILLED);
}

#[test]
fn a_folder_that_takes_no_files_is_named_as_the_problem_and_nothing_is_left() {
    use std::os::unix::fs::PermissionsExt;
    let s = Setup::new();
    let set_mode = |mode| fs::set_permissions(&s.root, fs::Permissions::from_mode(mode)).unwrap();
    set_mode(0o555);
    let report = save(&s);
    set_mode(0o755);
    assert!(report.done.is_empty());
    assert_eq!(report.skipped[0].reason, SkipReason::FolderRefused);
    assert_eq!(names(&s.root), ["passport.pdf", "visa"]);
    assert!(s.db.unfinished_copies().unwrap().is_empty());
}
