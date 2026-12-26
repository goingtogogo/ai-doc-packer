//! PDFKit draws a changed note again on a thread of its own. A damaged note raises an exception
//! there that nothing can catch, so these run in other processes.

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

/// Not a test of its own: the other process of the test below.
#[test]
#[ignore = "started by the test of damaged notes"]
fn hold_a_drawn_pdf() {
    let Some(path) = std::env::var_os(PDF).map(PathBuf::from) else {
        return;
    };
    let good = save(&mut build_pdf(&[Some("good")]));
    let documents = [good, std::fs::read(path).unwrap()].map(|bytes| (FileKind::Pdf, bytes));
    let merged = merge(&documents).unwrap();
    // `merge` lets go of its documents, so the same is done again with one that stays open.
    let held = open(FileKind::Pdf, &documents[1].1).ok();
    let held: Vec<_> = held.map(|document| (0, document)).into_iter().collect();
    if let Drawn::Finished(bytes) = draw_all(&held).unwrap() {
        assert!(different_documents(&bytes, &held).unwrap().is_empty());
    }
    std::thread::sleep(HOLD);
    println!("skipped {}", merged.skipped.len());
}

/// How many documents were skipped, or `None` if macOS ended the process.
fn skipped_in_another_process(pdf: &[u8]) -> Option<usize> {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("note.pdf");
    std::fs::write(&path, pdf).unwrap();
    let name = "apply::merge_pdf::tests::hold_a_drawn_pdf";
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

fn with_flags(flags: i64) -> Vec<u8> {
    let mut entries = Dictionary::new();
    entries.set("F", flags);
    save(&mut damaged_note_pdf_with(entries))
}

/// The note is damaged, but how it looks is stored in the file.
fn with_its_own_look() -> Vec<u8> {
    // `build_pdf` numbers its objects the same way each time, so the next number is known.
    let look = build_pdf(&[Some("one"), Some("two")]).add_object(Object::Null);
    let mut entries = Dictionary::new();
    let looks = Dictionary::from_iter([("N", Object::Reference(look))]);
    entries.set("AP", looks);
    let mut doc = damaged_note_pdf_with(entries);
    let mut form = Dictionary::new();
    form.set("Type", Object::Name(b"XObject".to_vec()));
    form.set("Subtype", Object::Name(b"Form".to_vec()));
    form.set("BBox", vec![0.into(), 0.into(), 50.into(), 50.into()]);
    let added = doc.add_object(Stream::new(form, b"0 0 50 50 re f".to_vec()));
    assert_eq!(added, look);
    save(&mut doc)
}

#[test]
fn a_damaged_note_leaves_its_document_out_only_if_it_shows_and_never_closes_the_app() {
    let mut broken_look = Dictionary::new();
    broken_look.set("AP", Dictionary::from_iter([("N", Object::Integer(7))]));
    let cases = [
        ("plain", save(&mut damaged_note_pdf()), 1),
        (
            "broken look",
            save(&mut damaged_note_pdf_with(broken_look)),
            1,
        ),
        ("hidden", with_flags(2), 0),
        ("not on screen", with_flags(32), 0),
        ("its own look", with_its_own_look(), 0),
    ];
    std::thread::scope(|scope| {
        let running = cases.map(|(name, pdf, expected)| {
            let thread = scope.spawn(move || skipped_in_another_process(&pdf));
            (name, thread, expected)
        });
        for (name, thread, expected) in running {
            assert_eq!(thread.join().unwrap(), Some(expected), "{name}");
        }
    });
}

#[test]
fn a_jpeg_goes_in_byte_for_byte() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/corpus/v1/jordan/passport-photo.jpg"
    );
    let jpeg = std::fs::read(path).unwrap();
    // The picture itself, without the header at its start.
    let picture = &jpeg[jpeg.len() / 4..jpeg.len() - 2];
    let has_picture = |pdf: &[u8]| pdf.windows(picture.len()).any(|bytes| bytes == picture);
    let photo = merge(&[(FileKind::Jpeg, jpeg.clone())]).unwrap();
    assert!(has_picture(&photo.bytes));
    // And from a PDF that holds it, such as a scan.
    let scan = merge(&[(FileKind::Pdf, photo.bytes)]).unwrap();
    assert!(has_picture(&scan.bytes));
}
