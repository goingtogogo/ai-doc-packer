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

struct KilledCopy {
    _dir: TempDir,
    docs: PathBuf,
    db: IndexDb,
}

/// Copies a file of `size` bytes in another process, and kills it as soon as `now` says so.
fn kill_a_copy(size: u64, on_exfat: bool, now: impl Fn(&Path) -> bool) -> KilledCopy {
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
        .arg("file_actions::tests::quit_half_way::copy_a_huge_file_until_killed")
        .env(DIR, &base)
        .stdout(std::process::Stdio::null());
    if on_exfat {
        other_app.env(ON_EXFAT, "1");
    }
    let mut other_app = other_app.spawn().unwrap();
    let started = Instant::now();
    while !now(&docs) && started.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(1));
    }
    other_app.kill().unwrap();
    other_app.wait().unwrap();
    KilledCopy {
        _dir: dir,
        docs,
        db,
    }
}

#[test]
fn quitting_half_way_leaves_no_cut_off_document() {
    let killed = kill_a_copy(8 << 30, false, |docs| {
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
    let mut killed = kill_a_copy(256 << 20, true, |docs| {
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
