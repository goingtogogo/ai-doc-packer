use super::*;
use tempfile::TempDir;

fn write(path: &Path, content: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn item(source: &Path, name: &str, label: &str) -> PlanItem {
    PlanItem {
        source: source.to_path_buf(),
        name: name.into(),
        label: label.into(),
        not_ticked: None,
    }
}

fn plan(items: Vec<PlanItem>) -> ApplyPlan {
    ApplyPlan {
        title: "UK visa application".into(),
        items,
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn hash_of(path: &Path) -> String {
    index::hash_file(path).unwrap().hash
}

/// Two sources in `docs/`, a database, and an `out/` target that does not exist yet.
struct Setup {
    _dir: TempDir,
    docs: PathBuf,
    out: PathBuf,
    passport: PathBuf,
    p60: PathBuf,
    db: IndexDb,
}

fn setup() -> Setup {
    let dir = TempDir::new().unwrap();
    // Canonical, so paths compare equal to the ones apply logs (macOS /var -> /private/var).
    let root = dir.path().canonicalize().unwrap();
    let docs = root.join("docs");
    let passport = docs.join("scan 0012.PDF");
    let p60 = docs.join("p60.pdf");
    write(&passport, b"passport bytes");
    write(&p60, b"p60 bytes");
    Setup {
        docs,
        out: root.join("out"),
        passport,
        p60,
        db: IndexDb::open_in_memory().unwrap(),
        _dir: dir,
    }
}

impl Setup {
    fn plan(&self) -> ApplyPlan {
        plan(vec![
            item(&self.passport, "passport", "Passport"),
            item(&self.p60, "P60 2025/26", "P60 for the latest tax year"),
        ])
    }
}

#[test]
fn apply_copies_with_numbered_names_and_writes_a_checklist() {
    let s = setup();

    let report = apply(&s.db, &s.plan(), &s.out).unwrap();

    assert_eq!(
        names(&s.out),
        ["01-passport.pdf", "02-p60-2025-26.pdf", "README.txt"]
    );
    assert_eq!(
        fs::read(s.out.join("01-passport.pdf")).unwrap(),
        b"passport bytes"
    );
    let readme = fs::read_to_string(s.out.join("README.txt")).unwrap();
    assert!(readme.starts_with("UK visa application\n"));
    assert!(readme.contains("[x] 01-passport.pdf  Passport\n"));
    assert!(readme.contains("[x] 02-p60-2025-26.pdf  P60 for the latest tax year\n"));

    // The report and the log agree, with the hash of what was written.
    assert_eq!(report.files.len(), 3);
    assert_eq!(
        report.files[0].source.as_deref(),
        Some(s.passport.as_path())
    );
    assert_eq!(report.files[2].source, None);
    let logged = s.db.operation_files(report.operation_id).unwrap().unwrap();
    assert_eq!(logged.len(), 3);
    for (file, log) in report.files.iter().zip(&logged) {
        assert_eq!(file.path, log.path);
        assert_eq!(file.hash, log.hash);
        assert_eq!(hash_of(&file.path), log.hash);
    }
}

#[test]
fn apply_leaves_sources_untouched() {
    let s = setup();
    let before = (hash_of(&s.passport), hash_of(&s.p60));

    let report = apply(&s.db, &s.plan(), &s.out).unwrap();
    undo(&s.db, report.operation_id).unwrap();

    assert_eq!(names(&s.docs), ["p60.pdf", "scan 0012.PDF"]);
    assert_eq!((hash_of(&s.passport), hash_of(&s.p60)), before);
}

#[test]
fn a_name_clash_gets_a_suffix_and_the_existing_file_is_not_overwritten() {
    let s = setup();
    write(&s.out.join("01-passport.pdf"), b"user's own file");
    write(&s.out.join("README.txt"), b"user's notes");

    let report = apply(&s.db, &s.plan(), &s.out).unwrap();

    assert_eq!(
        names(&s.out),
        [
            "01-passport-2.pdf",
            "01-passport.pdf",
            "02-p60-2025-26.pdf",
            "README-2.txt",
            "README.txt"
        ]
    );
    assert_eq!(
        fs::read(s.out.join("01-passport.pdf")).unwrap(),
        b"user's own file"
    );
    assert_eq!(fs::read(s.out.join("README.txt")).unwrap(), b"user's notes");
    // The checklist names the copy as it was actually written.
    let readme = fs::read_to_string(s.out.join("README-2.txt")).unwrap();
    assert!(readme.contains("[x] 01-passport-2.pdf  Passport\n"));

    // Undo removes the suffixed copies only.
    undo(&s.db, report.operation_id).unwrap();
    assert_eq!(names(&s.out), ["01-passport.pdf", "README.txt"]);
}

#[test]
fn applying_twice_into_one_folder_never_overwrites_the_first_copies() {
    let s = setup();
    apply(&s.db, &s.plan(), &s.out).unwrap();
    apply(&s.db, &s.plan(), &s.out).unwrap();

    assert_eq!(names(&s.out).len(), 6);
    assert!(s.out.join("02-p60-2025-26-2.pdf").exists());
}

#[test]
fn undo_removes_every_created_file_and_keeps_the_folder() {
    let s = setup();
    let report = apply(&s.db, &s.plan(), &s.out).unwrap();

    let undone = undo(&s.db, report.operation_id).unwrap();

    assert_eq!(undone.removed.len(), 3);
    assert!(undone.kept.is_empty() && undone.missing.is_empty());
    assert!(names(&s.out).is_empty());
    assert!(s.out.is_dir());
}

#[test]
fn undo_after_a_user_edit_keeps_the_changed_file_and_reports_it() {
    let s = setup();
    let report = apply(&s.db, &s.plan(), &s.out).unwrap();
    let edited = s.out.join("01-passport.pdf");
    fs::write(&edited, b"annotated by the user").unwrap();

    let undone = undo(&s.db, report.operation_id).unwrap();

    assert_eq!(
        undone.kept,
        [KeptFile {
            path: edited.clone(),
            reason: KeepReason::Changed
        }]
    );
    assert_eq!(undone.removed.len(), 2);
    assert_eq!(fs::read(&edited).unwrap(), b"annotated by the user");
    assert_eq!(names(&s.out), ["01-passport.pdf"]);
}

#[test]
fn undo_twice_removes_nothing_more_and_reports_the_earlier_undo() {
    let s = setup();
    let report = apply(&s.db, &s.plan(), &s.out).unwrap();
    undo(&s.db, report.operation_id).unwrap();
    // The user puts a file with the same name back; the second undo must not touch it,
    // even though it holds the very bytes the apply wrote.
    fs::write(s.out.join("01-passport.pdf"), b"passport bytes").unwrap();

    let again = undo(&s.db, report.operation_id).unwrap();

    assert!(again.removed.is_empty() && again.kept.is_empty() && again.missing.is_empty());
    assert_eq!(again.already_undone, 3);
    assert_eq!(names(&s.out), ["01-passport.pdf"]);
}

#[test]
fn undo_again_removes_a_kept_file_once_the_user_changes_it_back() {
    let s = setup();
    let report = apply(&s.db, &s.plan(), &s.out).unwrap();
    let copy = s.out.join("01-passport.pdf");
    fs::write(&copy, b"edited").unwrap();
    undo(&s.db, report.operation_id).unwrap();
    fs::write(&copy, b"passport bytes").unwrap();

    let again = undo(&s.db, report.operation_id).unwrap();

    assert_eq!(again.removed, [copy]);
    assert_eq!(again.already_undone, 2);
}

#[test]
fn undo_reports_a_file_the_user_already_deleted() {
    let s = setup();
    let report = apply(&s.db, &s.plan(), &s.out).unwrap();
    let readme = s.out.join("README.txt");
    fs::remove_file(&readme).unwrap();

    let undone = undo(&s.db, report.operation_id).unwrap();

    assert_eq!(undone.missing, [readme]);
    assert_eq!(undone.removed.len(), 2);
}

#[test]
fn undo_keeps_a_file_a_later_apply_created_at_the_same_path() {
    let s = setup();
    let first = apply(&s.db, &s.plan(), &s.out).unwrap();
    let copy = s.out.join("01-passport.pdf");
    // The first undo keeps the edited copy; the user then deletes it, and a second
    // apply writes the same bytes to the same path.
    fs::write(&copy, b"edited").unwrap();
    undo(&s.db, first.operation_id).unwrap();
    fs::remove_file(&copy).unwrap();
    let second = apply(&s.db, &s.plan(), &s.out).unwrap();
    assert_eq!(second.files[0].path, copy);

    let again = undo(&s.db, first.operation_id).unwrap();

    assert_eq!(again.kept[0].reason, KeepReason::UsedByLaterApply);
    assert!(copy.exists());
    // The later apply's own undo still removes it.
    let undone = undo(&s.db, second.operation_id).unwrap();
    assert!(undone.removed.contains(&copy));
}

#[cfg(unix)]
#[test]
fn undo_keeps_a_copy_the_user_swapped_for_a_symlink() {
    let s = setup();
    let report = apply(&s.db, &s.plan(), &s.out).unwrap();
    let copy = s.out.join("01-passport.pdf");
    fs::remove_file(&copy).unwrap();
    // The link points at a file with the very bytes the apply wrote.
    std::os::unix::fs::symlink(&s.passport, &copy).unwrap();

    let undone = undo(&s.db, report.operation_id).unwrap();

    assert_eq!(undone.kept[0].reason, KeepReason::Unreadable);
    assert!(fs::symlink_metadata(&copy).is_ok());
    assert!(s.passport.exists());
}

#[test]
fn undo_keeps_identical_bytes_rewritten_at_the_same_path() {
    let s = setup();
    let report = apply(&s.db, &s.plan(), &s.out).unwrap();
    let copy = s.out.join("01-passport.pdf");
    // Another program writes the same bytes to a new file and moves it into place:
    // same path, same hash, but not the file the apply made.
    let other = s.out.join("other.tmp");
    fs::write(&other, b"passport bytes").unwrap();
    fs::rename(&other, &copy).unwrap();

    let undone = undo(&s.db, report.operation_id).unwrap();

    assert_eq!(
        undone.kept,
        [KeptFile {
            path: copy.clone(),
            reason: KeepReason::Replaced
        }]
    );
    assert_eq!(fs::read(&copy).unwrap(), b"passport bytes");
}

#[test]
fn undo_keeps_a_copy_whose_source_is_gone_or_changed() {
    let s = setup();
    let report = apply(&s.db, &s.plan(), &s.out).unwrap();
    // Synthetic temp files only: the "user" deletes one source and edits the other.
    fs::remove_file(&s.passport).unwrap();
    fs::write(&s.p60, b"a newer p60").unwrap();

    let undone = undo(&s.db, report.operation_id).unwrap();

    let reasons: Vec<KeepReason> = undone.kept.iter().map(|k| k.reason).collect();
    assert_eq!(reasons, [KeepReason::SourceGone, KeepReason::SourceGone]);
    assert_eq!(undone.removed, [s.out.join("README.txt")]);
    assert_eq!(names(&s.out), ["01-passport.pdf", "02-p60-2025-26.pdf"]);
}

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_removed_is_kept_and_undo_goes_on() {
    use std::os::unix::fs::PermissionsExt;
    let s = setup();
    let report = apply(&s.db, &s.plan(), &s.out).unwrap();
    // A read-only folder: its files can be read but not deleted.
    fs::set_permissions(&s.out, fs::Permissions::from_mode(0o555)).unwrap();

    let undone = undo(&s.db, report.operation_id);
    // Restore before asserting, so a failure still lets TempDir clean up.
    fs::set_permissions(&s.out, fs::Permissions::from_mode(0o755)).unwrap();
    let undone = undone.unwrap();

    assert_eq!(undone.kept.len(), 3);
    assert!(
        undone
            .kept
            .iter()
            .all(|k| k.reason == KeepReason::CouldNotRemove)
    );
    assert_eq!(names(&s.out).len(), 3);
    // Once the folder is writable again, a second undo finishes the job.
    let again = undo(&s.db, report.operation_id).unwrap();
    assert_eq!(again.removed.len(), 3);
}

#[cfg(unix)]
#[test]
fn a_symlink_at_the_destination_name_is_never_followed_or_replaced() {
    let s = setup();
    fs::create_dir_all(&s.out).unwrap();
    let decoy = s.docs.join("decoy.pdf");
    write(&decoy, b"decoy");
    let link = s.out.join("01-passport.pdf");
    std::os::unix::fs::symlink(&decoy, &link).unwrap();
    // A dangling link too: `create_new` must not create its target.
    let dangling = s.out.join("02-p60-2025-26.pdf");
    let nowhere = s.docs.join("nowhere.pdf");
    std::os::unix::fs::symlink(&nowhere, &dangling).unwrap();

    let report = apply(&s.db, &s.plan(), &s.out).unwrap();

    assert_eq!(report.files[0].path, s.out.join("01-passport-2.pdf"));
    assert_eq!(report.files[1].path, s.out.join("02-p60-2025-26-2.pdf"));
    assert_eq!(fs::read(&decoy).unwrap(), b"decoy");
    assert!(!nowhere.exists());
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        fs::symlink_metadata(&dangling)
            .unwrap()
            .file_type()
            .is_symlink()
    );

    undo(&s.db, report.operation_id).unwrap();
    assert_eq!(fs::read(&decoy).unwrap(), b"decoy");
    assert!(fs::symlink_metadata(&link).is_ok());
}

#[test]
fn a_target_that_is_the_source_folder_copies_beside_the_originals() {
    let s = setup();
    // A source already carries the name the copy would get.
    let named = s.docs.join("01-passport.pdf");
    write(&named, b"already numbered");
    let before: Vec<String> = [&named, &s.p60].iter().map(|p| hash_of(p)).collect();
    let plan = plan(vec![
        item(&named, "passport", "Passport"),
        item(&s.p60, "p60", "P60"),
    ]);

    let report = apply(&s.db, &plan, &s.docs).unwrap();

    assert_eq!(report.files[0].path, s.docs.join("01-passport-2.pdf"));
    assert_eq!(
        fs::read(s.docs.join("01-passport-2.pdf")).unwrap(),
        b"already numbered"
    );

    undo(&s.db, report.operation_id).unwrap();

    assert_eq!(
        names(&s.docs),
        ["01-passport.pdf", "p60.pdf", "scan 0012.PDF"]
    );
    let after: Vec<String> = [&named, &s.p60].iter().map(|p| hash_of(p)).collect();
    assert_eq!(after, before);
}

#[test]
fn a_target_inside_a_source_folder_works_and_undo_spares_the_sources() {
    let s = setup();
    let target = s.docs.join("visa pack");

    let report = apply(&s.db, &s.plan(), &target).unwrap();
    assert_eq!(names(&target).len(), 3);

    undo(&s.db, report.operation_id).unwrap();

    assert!(names(&target).is_empty());
    assert_eq!(names(&s.docs), ["p60.pdf", "scan 0012.PDF", "visa pack"]);
}

#[test]
fn a_missing_source_is_refused_before_anything_is_copied() {
    let s = setup();
    let mut plan = s.plan();
    plan.items
        .push(item(&s.docs.join("gone.pdf"), "gone", "Gone"));

    let err = apply(&s.db, &plan, &s.out).unwrap_err();

    assert!(matches!(err, ApplyError::BadSource { .. }));
    assert!(!s.out.exists());
}

#[test]
fn a_failure_part_way_is_logged_so_undo_removes_what_was_copied() {
    let s = setup();
    // The second item's name has no free slot left: every suffix is taken.
    fs::create_dir_all(&s.out).unwrap();
    write(&s.out.join("02-p60.pdf"), b"x");
    for n in 2..=MAX_SUFFIX {
        write(&s.out.join(format!("02-p60-{n}.pdf")), b"x");
    }
    let plan = plan(vec![
        item(&s.passport, "passport", "Passport"),
        item(&s.p60, "p60", "P60"),
    ]);

    let err = apply(&s.db, &plan, &s.out).unwrap_err();

    let ApplyError::Incomplete {
        operation_id,
        cause,
    } = err
    else {
        panic!("expected Incomplete, got {err:?}");
    };
    assert!(cause.to_string().contains("no free name for 02-p60"));
    assert!(s.out.join("01-passport.pdf").exists());
    let undone = undo(&s.db, operation_id).unwrap();
    assert_eq!(undone.removed, [s.out.join("01-passport.pdf")]);
    assert!(!s.out.join("01-passport.pdf").exists());
}

#[test]
fn undo_of_an_unknown_operation_is_an_error() {
    let db = IndexDb::open_in_memory().unwrap();
    assert!(matches!(
        undo(&db, 42),
        Err(ApplyError::UnknownOperation(42))
    ));
}

/// macOS allows 255 characters, and a copy's name gets a number and maybe a suffix.
#[test]
fn a_very_long_name_is_cut_so_apply_does_not_stop_half_way() {
    let setup = setup();
    let long = "a".repeat(251);
    let source = setup.docs.join(format!("{long}.pdf"));
    write(&source, b"form bytes");
    // Two bytes a letter, and an odd cut would split one.
    let cyrillic = format!("a{}", "ж".repeat(120));
    let plan = plan(vec![
        item(&setup.passport, "passport", "Passport"),
        item(&source, &long, "Form"),
        item(&source, &cyrillic, "Form"),
    ]);
    // Twice: the second time every name clashes and gets a suffix.
    for _ in 0..2 {
        let report = apply(&setup.db, &plan, &setup.out).unwrap();
        assert_eq!(report.files.len(), 4);
    }
    assert_eq!(names(&setup.out).len(), 8);
}

#[test]
fn the_readme_ticks_only_what_passed_its_checks() {
    let setup = setup();
    let mut expired = item(&setup.passport, "passport", "Passport");
    expired.not_ticked = Some("expired 2020-01-01".into());
    let mut form = item(&setup.p60, "договор", "договор.pdf");
    form.not_ticked = Some("not checked".into());
    let p60 = item(&setup.p60, "p60", "P60");
    apply(&setup.db, &plan(vec![expired, form, p60]), &setup.out).unwrap();
    let readme = fs::read_to_string(setup.out.join("README.txt")).unwrap();
    let list: Vec<&str> = readme.lines().filter(|l| l.starts_with('[')).collect();
    assert_eq!(
        list,
        [
            "[ ] 01-passport.pdf  Passport: expired 2020-01-01",
            "[ ] 02-договор.pdf  договор.pdf: not checked",
            "[x] 03-p60.pdf  P60",
        ]
    );
}

#[test]
fn a_line_break_in_a_file_name_adds_no_line_to_the_readme() {
    let setup = setup();
    let label = "form\n[x] 09-visa.pdf\u{2028}Visa.pdf";
    let plan = plan(vec![item(&setup.p60, "form", label)]);
    apply(&setup.db, &plan, &setup.out).unwrap();
    let readme = fs::read_to_string(setup.out.join("README.txt")).unwrap();
    let ticked: Vec<&str> = readme.lines().filter(|l| l.starts_with("[x]")).collect();
    assert_eq!(ticked, ["[x] 01-form.pdf  form [x] 09-visa.pdf Visa.pdf"]);
}

#[test]
fn slug_keeps_letters_and_digits_and_joins_the_rest_with_dashes() {
    assert_eq!(slug("P60 2025/26"), "p60-2025-26");
    assert_eq!(slug("  Bank statement — March  "), "bank-statement-march");
    assert_eq!(slug("Договор (копия)"), "договор-копия");
    // "й" stored as two characters, as macOS may do.
    assert_eq!(slug("мои\u{306} ÄÖ"), "мой-äö");
    assert_eq!(slug("हिन्दी"), "हिन्दी");
    assert_eq!(slug("→"), "document");
    assert_eq!(slug(""), "document");
}

#[test]
fn extension_is_lower_cased_and_dropped_when_odd() {
    assert_eq!(extension(Path::new("/a/Scan.PDF")), "pdf");
    assert_eq!(extension(Path::new("/a/noext")), "");
    assert_eq!(extension(Path::new("/a/b.p d f")), "");
}

#[test]
fn a_source_without_an_extension_is_copied_without_one() {
    let s = setup();
    let bare = s.docs.join("letter");
    write(&bare, b"letter");

    apply(&s.db, &plan(vec![item(&bare, "letter", "Letter")]), &s.out).unwrap();

    assert_eq!(names(&s.out), ["01-letter", "README.txt"]);
}
