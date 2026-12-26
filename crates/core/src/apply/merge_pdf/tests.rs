//! After pages are inserted, PDFKit draws their notes again on a thread of its own. A damaged
//! note raises an exception there that nothing can catch, so these run in other processes.

use super::*;
use crate::extract::pdf::tests::{build_pdf, save};
use crate::preview::text_tests::{damaged_note_pdf, damaged_note_pdf_with};
use pdf_extract::{Dictionary, Object, Stream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

const PDF: &str = "DOC_PACKER_TEST_HELD_PDF";
/// PDFKit draws the notes well within this time.
const HOLD: Duration = Duration::from_secs(3);

/// Not a test of its own: the other process of the tests below.
#[test]
#[ignore = "started by the tests of damaged notes"]
fn hold_a_joined_pdf() {
    let Some(path) = std::env::var_os(PDF).map(PathBuf::from) else {
        return;
    };
    let good = save(&mut build_pdf(&[Some("good")]));
    let documents = [good, std::fs::read(path).unwrap()].map(|bytes| (FileKind::Pdf, bytes));
    let joined = guarded(|| join(&documents, &[]));
    // Not saved: a save may finish first and hide the problem.
    std::thread::sleep(HOLD);
    let joined = joined.unwrap().unwrap();
    println!("skipped {}", joined.skipped.len());
}

/// How many documents were skipped, or `None` if macOS ended the process.
fn skipped_in_another_process(pdf: &[u8]) -> Option<usize> {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("note.pdf");
    std::fs::write(&path, pdf).unwrap();
    let name = "apply::merge_pdf::tests::hold_a_joined_pdf";
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--ignored", "--nocapture", name])
        .env(PDF, &path)
        .stderr(Stdio::null())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let skipped = text.split("skipped ").nth(1)?.split_whitespace().next()?;
    output.status.success().then(|| skipped.parse().unwrap())
}

fn flags(flags: i64) -> Dictionary {
    let mut entries = Dictionary::new();
    entries.set("F", flags);
    entries
}

#[test]
fn a_damaged_note_never_reaches_the_joined_pdf() {
    let mut broken_drawing = Dictionary::new();
    broken_drawing.set("AP", Dictionary::from_iter([("N", Object::Integer(7))]));
    let cases = [
        ("plain", damaged_note_pdf()),
        // Drawing the page leaves these two out, but PDFKit's own thread does not.
        ("hidden", damaged_note_pdf_with(flags(2))),
        ("not on screen", damaged_note_pdf_with(flags(32))),
        ("broken drawing", damaged_note_pdf_with(broken_drawing)),
    ];
    std::thread::scope(|scope| {
        let running = cases.map(|(name, mut doc)| {
            let pdf = save(&mut doc);
            (name, scope.spawn(move || skipped_in_another_process(&pdf)))
        });
        let results = running.map(|(name, thread)| (name, thread.join().unwrap()));
        let expected = ["plain", "hidden", "not on screen", "broken drawing"];
        assert_eq!(results, expected.map(|name| (name, Some(1))));
    });
}

/// It draws fine, and raises an exception only when the joined PDF is saved.
#[test]
fn a_damaged_note_with_its_own_drawing_is_found_at_the_save() {
    let mut form = Dictionary::new();
    form.set("Type", Object::Name(b"XObject".to_vec()));
    form.set("Subtype", Object::Name(b"Form".to_vec()));
    form.set("BBox", vec![0.into(), 0.into(), 50.into(), 50.into()]);
    // `build_pdf` numbers its objects the same way each time, so the next number is known.
    let mut doc = build_pdf(&[Some("one"), Some("two")]);
    let look = doc.add_object(Object::Null);
    let mut entries = Dictionary::new();
    entries.set(
        "AP",
        Dictionary::from_iter([("N", Object::Reference(look))]),
    );
    let mut doc = damaged_note_pdf_with(entries);
    let added = doc.add_object(Stream::new(form, b"0 0 50 50 re f".to_vec()));
    assert_eq!(added, look);
    let damaged = save(&mut doc);

    let good = save(&mut build_pdf(&[Some("good")]));
    let documents = [damaged.clone(), good].map(|bytes| (FileKind::Pdf, bytes));
    let merged = merge(&documents).unwrap();
    assert_eq!(merged.pages, 1);
    assert_eq!(merged.skipped, [(0, ExportSkip::Unreadable)]);
    // And its redraw does not end the process.
    assert_eq!(skipped_in_another_process(&damaged), Some(0));
}
