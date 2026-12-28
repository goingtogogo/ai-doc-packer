//! Copies in another process that is killed half-way, and what the next start makes of them.

use super::*;
use std::fs::File;
use std::time::{Duration, Instant};

const DIR: &str = "DOC_PACKER_TEST_KILLED_COPY_DIR";
const ON_EXFAT: &str = "DOC_PACKER_TEST_KILLED_COPY_ON_EXFAT";

/// Not a test of its own: the other process of the tests below, which kill it.
#[test]
#[ignore = "started by the tests that quit half-way"]
fn copy_a_huge_file_until_killed() {
    let Some(dir) = std::env::var_os(DIR).map(PathBuf::from) else {
        return;
    };
    NO_SAFE_RENAME.set(std::env::var_os(ON_EXFAT).is_some());
    let db = IndexDb::open(&dir.join("index.sqlite")).unwrap();
    let docs = dir.join("docs");
    let files = [dir.join("huge.pdf")];
    copy_dropped_files(&db, std::slice::from_ref(&docs), &files, &docs).unwrap();
}

/// The same for a pack Apply: one small document, then the huge one.
#[test]
#[ignore = "started by the tests that quit half-way"]
fn apply_a_huge_file_until_killed() {
    let Some(dir) = std::env::var_os(DIR).map(PathBuf::from) else {
        return;
    };
    NO_SAFE_RENAME.set(std::env::var_os(ON_EXFAT).is_some());
    let db = IndexDb::open(&dir.join("index.sqlite")).unwrap();
    let letter = dir.join("letter.pdf");
    fs::write(&letter, b"letter bytes").unwrap();
    let items = [("letter", letter), ("huge", dir.join("huge.pdf"))];
    let plan = ApplyPlan {
        title: "Visa".into(),
        items: items
            .map(|(name, source)| PlanItem {
                source,
                name: name.into(),
                label: name.into(),
                not_ticked: None,
            })
            .into(),
    };
    apply::apply(&db, &plan, &dir.join("docs")).unwrap();
}

/// The same for a pack exported as one PDF of 32 MB.
#[test]
#[ignore = "started by the tests that quit half-way"]
fn export_a_huge_pdf_until_killed() {
    let Some(dir) = std::env::var_os(DIR).map(PathBuf::from) else {
        return;
    };
    NO_SAFE_RENAME.set(std::env::var_os(ON_EXFAT).is_some());
    let db = IndexDb::open(&dir.join("index.sqlite")).unwrap();
    let bytes = vec![0; 32 << 20];
    apply::export::save(&db, "Pack", &dir.join("docs"), &bytes, &[]).unwrap();
}

struct KilledCopy {
    _dir: TempDir,
    docs: PathBuf,
    db: IndexDb,
}

const COPY: &str = "copy_a_huge_file_until_killed";
const APPLY: &str = "apply_a_huge_file_until_killed";
const EXPORT: &str = "export_a_huge_pdf_until_killed";

/// Runs `what` on a file of `size` bytes in another process, and kills it as soon as `now`
/// says so.
fn kill(what: &str, size: u64, on_exfat: bool, now: impl Fn(&Path) -> bool) -> KilledCopy {
    let dir = TempDir::new().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let docs = base.join("docs");
    fs::create_dir(&docs).unwrap();
    // All zeros, so it takes no room on disk itself.
    let huge = File::create(base.join("huge.pdf")).unwrap();
    huge.set_len(size).unwrap();
    let db = IndexDb::open(&base.join("index.sqlite")).unwrap();

    let mut other_app = std::process::Command::new(std::env::current_exe().unwrap());
    other_app
        .args(["--exact", "--ignored"])
        .arg(format!("file_actions::tests::quit_half_way::{what}"))
        .env(DIR, &base)
        .stdout(std::process::Stdio::null());
    if on_exfat {
        other_app.env(ON_EXFAT, "1");
    }
    let mut other_app = other_app.spawn().unwrap();
    let started = Instant::now();
    let mut in_time = true;
    while in_time && !now(&docs) {
        std::thread::sleep(Duration::from_millis(1));
        in_time = started.elapsed() < Duration::from_secs(90);
    }
    other_app.kill().unwrap();
    other_app.wait().unwrap();
    assert!(
        in_time,
        "ran out of time: the copy did not get far enough in 90 s"
    );
    KilledCopy {
        _dir: dir,
        docs,
        db,
    }
}

#[test]
fn quitting_half_way_leaves_no_cut_off_document() {
    let killed = kill(COPY, 8 << 30, false, |docs| {
        let mut files = fs::read_dir(docs).unwrap();
        files.any(|file| file.unwrap().metadata().is_ok_and(|meta| meta.len() > 0))
    });
    let left = names(&killed.docs);
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(left[0].starts_with(".doc-packer-"), "{left:?}");
    remove_unfinished_copies(&killed.db, std::slice::from_ref(&killed.docs)).unwrap();
    assert!(names(&killed.docs).is_empty());
}

#[test]
fn quitting_during_the_second_write_on_exfat_never_makes_a_cut_off_document() {
    let mut killed = kill(COPY, 256 << 20, true, |docs| {
        fs::metadata(docs.join("huge.pdf")).is_ok_and(|meta| meta.len() > 1 << 20)
    });
    let docs = killed.docs.clone();
    let cut_off = fs::metadata(docs.join("huge.pdf")).unwrap().len();
    assert!(cut_off < 256 << 20, "it was not cut off");

    // The start-up check may run before the clean-up, and `docpack index` runs without it.
    killed.db.reindex(&[&docs]).unwrap();
    assert!(killed.db.files().unwrap().is_empty());
    assert!(killed.db.matches_disk(&[&docs]).unwrap());

    remove_unfinished_copies(&killed.db, std::slice::from_ref(&docs)).unwrap();
    assert!(names(&docs).is_empty(), "{:?}", names(&docs));
    assert!(killed.db.half_written_copies().unwrap().is_empty());
    assert!(killed.db.unfinished_copies().unwrap().is_empty());
}

/// The added folders do not hold the pack folder here: the user may pick any folder.
fn check_killed_apply(mut killed: KilledCopy) {
    let docs = killed.docs.clone();
    let letter = docs.join("01-letter.pdf");
    let theirs = docs.join(".doc-packer-notes.part");
    fs::write(&theirs, b"looks like ours, but is not").unwrap();
    killed.db.reindex(&[&docs]).unwrap();
    let indexed: Vec<PathBuf> = (killed.db.files().unwrap().into_iter())
        .map(|file| file.path)
        .collect();
    assert_eq!(indexed, std::slice::from_ref(&letter));

    remove_unfinished_copies(&killed.db, &[]).unwrap();
    assert_eq!(names(&docs), [".doc-packer-notes.part", "01-letter.pdf"]);
    assert!(killed.db.half_written_copies().unwrap().is_empty());
    assert!(killed.db.unfinished_copies().unwrap().is_empty());

    // The file that was finished is logged, so the cut-short Apply can still be undone.
    let operation = killed.db.latest_apply().unwrap().unwrap();
    let undone = apply::undo(&killed.db, operation).unwrap();
    assert_eq!(undone.removed, [letter]);
}

#[test]
fn quitting_during_an_apply_leaves_only_whole_documents_that_undo_removes() {
    check_killed_apply(kill(APPLY, 8 << 30, false, |docs| {
        let mut files = fs::read_dir(docs).unwrap();
        files.any(|file| {
            file.unwrap()
                .metadata()
                .is_ok_and(|meta| meta.len() > 1 << 20)
        })
    }));
}

#[test]
fn quitting_during_the_second_write_of_an_apply_leaves_only_whole_documents() {
    check_killed_apply(kill(APPLY, 256 << 20, true, |docs| {
        fs::metadata(docs.join("02-huge.pdf")).is_ok_and(|meta| meta.len() > 1 << 20)
    }));
}

#[test]
fn quitting_during_an_export_leaves_no_pdf_that_could_be_indexed() {
    for on_exfat in [false, true] {
        let mut killed = kill(EXPORT, 1, on_exfat, |docs| {
            let mut files = fs::read_dir(docs).unwrap();
            files.any(|file| {
                let file = file.unwrap();
                let named = file.file_name() == "pack.pdf";
                named == on_exfat && file.metadata().is_ok_and(|meta| meta.len() > 1 << 20)
            })
        });
        let docs = killed.docs.clone();
        assert!(!names(&docs).is_empty(), "it was killed too early");
        killed.db.reindex(&[&docs]).unwrap();
        assert!(killed.db.files().unwrap().is_empty());
        assert!(killed.db.matches_disk(&[&docs]).unwrap());

        remove_unfinished_copies(&killed.db, &[]).unwrap();
        assert!(names(&docs).is_empty(), "{:?}", names(&docs));
    }
}

/// `visa/letter.pdf` holding `now`, marked as cut off half-way from a complete hidden copy.
fn half_written_letter(s: &Setup, now: &[u8]) -> (PathBuf, PathBuf) {
    use std::io::Write;
    let mut hidden = running_copy(s);
    hidden.file.write_all(b"letter bytes").unwrap();
    let letter = s.path("visa/letter.pdf");
    fs::write(&letter, now).unwrap();
    let ino = Stamp::at(&letter).unwrap().id.1;
    let (hidden_text, to_text) = (hidden.path.to_str().unwrap(), letter.to_str().unwrap());
    s.db.log_half_written(1, hidden_text, to_text, ino).unwrap();
    (letter, app_is_gone(hidden))
}

#[test]
fn a_half_written_name_that_holds_the_users_own_file_is_kept_and_listed() {
    // The same inode each time: exFAT gives a new file the number of a deleted one.
    for theirs in [&b"their own letter"[..], b"letter by", b"letter bytes"] {
        let mut s = Setup::new();
        let (letter, hidden) = half_written_letter(&s, theirs);
        remove_unfinished_copies(&s.db, &s.roots()).unwrap();
        assert_eq!(fs::read(&letter).ok(), kept(theirs));
        assert!(!hidden.exists());

        let root = s.root.clone();
        s.db.reindex(&[&root]).unwrap();
        assert_eq!(s.indexed_paths().contains(&letter), letter.exists());
    }
}

/// Only the real start of the copy is ours to remove; the whole copy is a good document.
fn kept(theirs: &[u8]) -> Option<Vec<u8>> {
    (theirs != b"letter by").then(|| theirs.to_vec())
}

#[test]
fn a_new_file_at_a_half_written_name_is_listed_even_before_the_next_start() {
    let mut s = Setup::new();
    let (letter, _) = half_written_letter(&s, b"letter");
    file_safety::save_as_new(&letter, b"letter");
    let root = s.root.clone();
    s.db.reindex(&[&root]).unwrap();
    assert!(s.indexed_paths().contains(&letter));
    remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    assert_eq!(fs::read(&letter).unwrap(), b"letter");
}

#[test]
fn a_cut_short_copy_is_kept_when_its_original_is_gone_or_changed() {
    let change: [fn(&Path); 3] = [
        |letter| fs::remove_file(letter).unwrap(),
        |letter| fs::write(letter, b"LETTER BYTES").unwrap(),
        // Every byte is still there, but it is not the same document any more.
        |letter| fs::write(letter, b"letter bytes and a signature").unwrap(),
    ];
    for change in change {
        let s = Setup::new();
        let original = s.outside.join("letter.pdf");
        let (cut_off, hidden) = half_written_letter(&s, b"letter by");
        change(&original);
        let kept = remove_unfinished_copies(&s.db, &s.roots()).unwrap();
        let expected = KeptCopy {
            is_pack_pdf: false,
            original: original.clone(),
            hidden: hidden.clone(),
            cut_off: Some(cut_off.clone()),
            filled: false,
        };
        assert_eq!(kept, [expected]);
        assert_eq!(fs::read(&hidden).unwrap(), b"letter bytes");
        assert!(cut_off.exists());
        // The rows stay too, so the cut-off file is still not listed, and once the original
        // is back both go.
        assert_eq!(s.db.half_written_copies().unwrap().len(), 1);
        outside_letter(&s);
        assert_eq!(remove_unfinished_copies(&s.db, &s.roots()).unwrap(), []);
        assert!(names(&s.path("visa")).is_empty());
    }
}

#[test]
fn a_hidden_copy_is_kept_on_any_disk_when_its_original_is_gone() {
    let s = Setup::new();
    let hidden = cut_off_copy(&s);
    let original = s.outside.join("letter.pdf");
    fs::remove_file(&original).unwrap();
    let kept = remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    let expected = KeptCopy {
        is_pack_pdf: false,
        original,
        hidden: hidden.clone(),
        cut_off: None,
        filled: false,
    };
    assert_eq!(kept, [expected]);
    assert!(hidden.exists());
    assert_eq!(s.db.unfinished_copies().unwrap(), [hidden]);

    // Nothing was written yet, so there is nothing to lose.
    let s = Setup::new();
    let empty = app_is_gone(running_copy(&s));
    fs::remove_file(s.outside.join("letter.pdf")).unwrap();
    assert_eq!(remove_unfinished_copies(&s.db, &s.roots()).unwrap(), []);
    assert!(!empty.exists());
}

#[test]
fn a_hidden_copy_is_no_proof_of_itself() {
    let s = Setup::new();
    let hidden = cut_off_copy(&s);
    let original = s.outside.join("letter.pdf");
    fs::remove_file(&original).unwrap();
    fs::hard_link(&hidden, &original).unwrap();
    assert_eq!(
        remove_unfinished_copies(&s.db, &s.roots()).unwrap().len(),
        1
    );
    assert!(hidden.exists());
}

#[test]
fn a_half_written_file_outside_the_allowed_folders_or_still_being_written_is_kept() {
    let s = Setup::new();
    let (cut_off, _) = half_written_letter(&s, b"letter by");
    // `visa` is no longer in an added folder.
    remove_unfinished_copies(&s.db, std::slice::from_ref(&s.outside)).unwrap();
    assert!(cut_off.exists());

    let other_app = File::open(&cut_off).unwrap();
    other_app.lock().unwrap();
    remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    assert!(cut_off.exists());
    assert_eq!(s.db.half_written_copies().unwrap().len(), 1);

    other_app.unlock().unwrap();
    remove_unfinished_copies(&s.db, &s.roots()).unwrap();
    assert!(!cut_off.exists());
}
