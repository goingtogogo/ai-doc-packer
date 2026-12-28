use super::*;
use std::fs;
use tempfile::TempDir;

use crate::apply::{KeepReason, PlanItem, undo};

struct Setup {
    _dir: TempDir,
    docs: PathBuf,
    out: PathBuf,
    db: IndexDb,
}

fn setup() -> Setup {
    let dir = TempDir::new().unwrap();
    // Canonical, so paths compare equal to the logged ones (macOS /var -> /private/var).
    let root = dir.path().canonicalize().unwrap();
    let docs = root.join("docs");
    let out = root.join("out");
    fs::create_dir(&docs).unwrap();
    fs::create_dir(&out).unwrap();
    Setup {
        docs,
        out,
        db: IndexDb::open_in_memory().unwrap(),
        _dir: dir,
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

impl Setup {
    /// Writes `files` into the docs folder and plans them in that order.
    fn plan(&self, files: &[(&str, Vec<u8>)]) -> ApplyPlan {
        let items = files
            .iter()
            .map(|(name, bytes)| {
                let source = self.docs.join(name);
                fs::write(&source, bytes).unwrap();
                PlanItem {
                    source,
                    name: "document".into(),
                    label: "Document".into(),
                    not_ticked: None,
                }
            })
            .collect();
        ApplyPlan {
            title: "UK visa application".into(),
            items,
        }
    }
}

#[test]
fn a_name_clash_gets_a_suffix_and_undo_removes_only_our_file() {
    let s = setup();
    fs::write(s.out.join("uk-visa-application.pdf"), b"the user's own").unwrap();

    let (operation_id, file) = save(&s.db, "UK visa application", &s.out, b"merged", &[]).unwrap();

    assert_eq!(file.path, s.out.join("uk-visa-application-2.pdf"));
    assert_eq!(fs::read(&file.path).unwrap(), b"merged");
    let undone = undo(&s.db, operation_id).unwrap();
    assert_eq!(undone.removed, [file.path]);
    assert_eq!(names(&s.out), ["uk-visa-application.pdf"]);
    assert_eq!(
        fs::read(s.out.join("uk-visa-application.pdf")).unwrap(),
        b"the user's own"
    );
}

#[test]
fn undo_keeps_an_exported_pdf_the_user_edited() {
    let s = setup();
    let (operation_id, file) = save(&s.db, "Pack", &s.out, b"merged", &[]).unwrap();
    fs::write(&file.path, b"annotated").unwrap();

    let undone = undo(&s.db, operation_id).unwrap();

    assert!(undone.removed.is_empty());
    assert_eq!(fs::read(&file.path).unwrap(), b"annotated");
}

#[test]
fn an_exported_pdf_in_an_added_folder_is_never_indexed() {
    let mut s = setup();
    fs::write(s.docs.join("passport.pdf"), b"passport").unwrap();
    let (_, file) = save(&s.db, "Pack", &s.docs, b"merged", &[]).unwrap();
    // Also after the user renames it in Finder.
    let renamed = s.docs.join("for the upload form.pdf");
    fs::copy(&file.path, &renamed).unwrap();
    // And after the user signs it in Preview, which changes its hash.
    fs::write(&file.path, b"merged and signed").unwrap();

    s.db.reindex(&[&s.docs]).unwrap();

    let indexed: Vec<PathBuf> =
        s.db.current_files()
            .unwrap()
            .into_iter()
            .map(|found| found.path)
            .collect();
    assert_eq!(indexed, [s.docs.join("passport.pdf")]);
    // Or the folder watcher would index again and again.
    assert!(s.db.matches_disk(&[&s.docs]).unwrap());
    fs::write(s.docs.join("new.pdf"), b"new").unwrap();
    assert!(!s.db.matches_disk(&[&s.docs]).unwrap());
}

#[test]
fn an_export_that_takes_the_place_of_an_indexed_file_settles_after_one_index_run() {
    let mut s = setup();
    fs::write(s.docs.join("pack.pdf"), b"older file").unwrap();
    s.db.reindex(&[&s.docs]).unwrap();
    fs::remove_file(s.docs.join("pack.pdf")).unwrap();
    let (_, file) = save(&s.db, "Pack", &s.docs, b"merged", &[]).unwrap();
    assert_eq!(file.path.file_name().unwrap(), "pack.pdf");

    assert!(!s.db.matches_disk(&[&s.docs]).unwrap());
    s.db.reindex(&[&s.docs]).unwrap();

    assert!(s.db.files().unwrap().is_empty());
    assert!(s.db.matches_disk(&[&s.docs]).unwrap());
}

fn indexed(db: &IndexDb) -> Vec<String> {
    let files = db.current_files().unwrap();
    let names = files.iter().map(|file| crate::index::file_name(&file.path));
    names.collect()
}

#[test]
fn an_export_that_was_signed_and_then_renamed_is_never_indexed() {
    let mut s = setup();
    let (_, file) = save(&s.db, "Pack", &s.docs, b"merged", &[]).unwrap();
    s.db.reindex(&[&s.docs]).unwrap();
    fs::write(&file.path, b"merged and signed").unwrap();
    // Or no index run would see the signed one.
    assert!(!s.db.matches_disk(&[&s.docs]).unwrap());
    s.db.reindex(&[&s.docs]).unwrap();
    assert!(s.db.matches_disk(&[&s.docs]).unwrap());

    fs::rename(&file.path, s.docs.join("signed.pdf")).unwrap();
    s.db.reindex(&[&s.docs]).unwrap();

    assert!(indexed(&s.db).is_empty());
    assert!(s.db.matches_disk(&[&s.docs]).unwrap());
}

#[test]
fn a_document_saved_where_a_deleted_export_was_is_indexed() {
    let mut s = setup();
    let (_, file) = save(&s.db, "Pack", &s.docs, b"merged", &[]).unwrap();
    s.db.reindex(&[&s.docs]).unwrap();
    fs::remove_file(&file.path).unwrap();
    assert!(!s.db.matches_disk(&[&s.docs]).unwrap());
    s.db.reindex(&[&s.docs]).unwrap();
    assert!(s.db.matches_disk(&[&s.docs]).unwrap());

    fs::write(&file.path, b"my own document").unwrap();
    s.db.reindex(&[&s.docs]).unwrap();

    assert_eq!(indexed(&s.db), ["pack.pdf"]);
    // Put back from the Trash, the pack is still a pack.
    fs::write(&file.path, b"merged").unwrap();
    s.db.reindex(&[&s.docs]).unwrap();
    assert!(indexed(&s.db).is_empty());
}

#[test]
fn a_missing_source_writes_nothing() {
    let s = setup();
    let plan = s.plan(&[("a.pdf", b"x".to_vec())]);
    fs::remove_file(s.docs.join("a.pdf")).unwrap();

    let result = export_pdf(&s.db, &plan, &s.out);

    assert!(matches!(
        result,
        Err(ExportError::Apply(ApplyError::BadSource { .. }))
    ));
    assert!(names(&s.out).is_empty());
    assert_eq!(s.db.latest_apply().unwrap(), None);
}

#[cfg(not(target_os = "macos"))]
#[test]
fn off_macos_the_export_is_refused_and_writes_nothing() {
    let s = setup();
    let plan = s.plan(&[("a.pdf", b"x".to_vec())]);
    let result = export_pdf(&s.db, &plan, &s.out);
    assert!(matches!(result, Err(ExportError::NotSupported)));
    assert!(names(&s.out).is_empty());
}

/// These build real PDFs with PDFKit, so they run on macOS only (the core-macos CI job).
#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use crate::apply::merge_pdf::image::convert_image;
    use crate::apply::merge_pdf::photo_tests::jpeg_of;
    use crate::extract::pdf::tests::{build_pdf, save as pdf_bytes};
    use crate::extract::render::tests::Pixels;
    use crate::extract::{CoreGraphicsRenderer, Page, PdfRenderer as _, pdf_pages};
    use crate::preview::text_tests::damaged_note_pdf;
    use pdf_extract::{
        Dictionary, Document, EncryptionState, EncryptionVersion, Object, Permissions, Stream,
    };

    fn corpus(rel: &str) -> Vec<u8> {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/corpus/v1");
        fs::read(root.join(rel)).unwrap()
    }

    fn text_pdf(pages: &[&str]) -> Vec<u8> {
        let pages: Vec<Option<&str>> = pages.iter().map(|text| Some(*text)).collect();
        pdf_bytes(&mut build_pdf(&pages))
    }

    fn encrypted_pdf(text: &str, user_password: &str) -> Vec<u8> {
        let mut doc = build_pdf(&[Some(text)]);
        let version = EncryptionVersion::V2 {
            document: &doc,
            owner_password: "owner",
            user_password,
            key_length: 128,
            permissions: Permissions::PRINTABLE,
        };
        let state = EncryptionState::try_from(version).unwrap();
        doc.encrypt(&state).unwrap();
        pdf_bytes(&mut doc)
    }

    fn exported_pages(report: &ExportReport) -> Vec<Page> {
        pdf_pages(&fs::read(&report.file.path).unwrap()).unwrap()
    }

    fn has_text(page: &Page, expected: &str) -> bool {
        matches!(page, Page::Text(text) if text.contains(expected))
    }

    fn render(report: &ExportReport, page: u32) -> Pixels {
        let dir = TempDir::new().unwrap();
        let renderer = CoreGraphicsRenderer {
            cache_dir: dir.path().to_path_buf(),
        };
        let pdf = fs::read(&report.file.path).unwrap();
        Pixels::decode(&renderer.render_page(&pdf, page).unwrap(), dir.path())
    }

    /// A landscape JPEG, black on the left half and white on the right.
    fn half_black_jpeg() -> Vec<u8> {
        jpeg_of(400, 200, |x, _| if x < 200 { [0; 3] } else { [255; 3] })
    }

    /// `jpeg` with an EXIF block that holds only the orientation, as a phone writes it.
    fn with_orientation(jpeg: &[u8], orientation: u8) -> Vec<u8> {
        let mut exif = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0".to_vec();
        exif.extend([orientation, 0, 0, 0, 0, 0, 0]);
        let length = u16::try_from(exif.len() + 2).unwrap();
        let mut out = jpeg[..2].to_vec();
        out.extend([0xFF, 0xE1]);
        out.extend(length.to_be_bytes());
        out.extend(exif);
        out.extend(&jpeg[2..]);
        out
    }

    #[test]
    fn documents_of_every_kind_become_pages_in_pack_order() {
        let s = setup();
        let files = [
            ("a.pdf", text_pdf(&["First page", "Second page"])),
            ("b.jpg", corpus("jordan/passport-photo.jpg")),
            ("c.HEIC", corpus("jordan/IMG_0412.HEIC")),
            ("d.png", corpus("jordan/payslip-2026-10-scan.png")),
            ("e.pdf", text_pdf(&["Last page"])),
        ];
        let plan = s.plan(&files);

        let report = export_pdf(&s.db, &plan, &s.out).unwrap();

        assert_eq!(names(&s.out), ["uk-visa-application.pdf"]);
        assert_eq!(report.pages, 6);
        assert!(report.skipped.is_empty());
        assert_eq!(report.size, fs::metadata(&report.file.path).unwrap().len());
        let pages = exported_pages(&report);
        assert_eq!(pages.len(), 6);
        assert!(has_text(&pages[0], "First page"));
        assert!(has_text(&pages[1], "Second page"));
        assert!(has_text(&pages[5], "Last page"));
        for image_page in 3..=5 {
            assert!(render(&report, image_page).dark_share() > 0.001);
        }
        // Copy, never move: the originals still hold the same bytes.
        for (name, bytes) in &files {
            assert_eq!(&fs::read(s.docs.join(name)).unwrap(), bytes);
        }
        let undone = undo(&s.db, report.operation_id).unwrap();
        assert_eq!(undone.removed.len(), 1);
        assert!(names(&s.out).is_empty());
    }

    #[test]
    fn only_the_documents_in_the_pdf_must_still_be_there_for_undo() {
        let s = setup();
        let files = [
            ("a.pdf", text_pdf(&["First page"])),
            ("damaged.pdf", b"not a pdf".to_vec()),
            ("b.pdf", text_pdf(&["Last page"])),
        ];
        let report = export_pdf(&s.db, &s.plan(&files), &s.out).unwrap();
        assert_eq!(report.skipped.len(), 1);
        fs::remove_file(s.docs.join("damaged.pdf")).unwrap();
        fs::remove_file(s.docs.join("b.pdf")).unwrap();

        let undone = undo(&s.db, report.operation_id).unwrap();
        assert_eq!(undone.kept[0].reason, KeepReason::SourceGone);

        fs::write(s.docs.join("b.pdf"), &files[2].1).unwrap();
        let undone = undo(&s.db, report.operation_id).unwrap();
        assert_eq!(undone.removed, [report.file.path]);
    }

    #[test]
    fn a_photo_does_not_grow_much_in_the_pdf() {
        let s = setup();
        for (name, bytes, limit) in [
            // A JPEG goes in as it is; a HEIC is stored again as a JPEG, a larger format.
            ("a.jpg", corpus("jordan/passport-photo.jpg"), 2),
            ("b.heic", corpus("jordan/IMG_0412.HEIC"), 8),
        ] {
            let original = bytes.len() as u64;
            let report = export_pdf(&s.db, &s.plan(&[(name, bytes)]), &s.out).unwrap();
            assert!(
                report.size < original * limit,
                "{name}: {original} bytes became {}",
                report.size
            );
        }
    }

    #[test]
    fn a_photo_stored_sideways_comes_out_upright() {
        let s = setup();
        // Orientation 6: the stored left edge is the top. 8: it is the bottom.
        let left_is_top = with_orientation(&half_black_jpeg(), 6);
        let left_is_bottom = with_orientation(&half_black_jpeg(), 8);
        // As an iPhone stores a portrait photo.
        let heic = convert_image(&left_is_top, "public.heic").unwrap();
        for (name, photo, dark_at_top) in [
            ("a.jpg", left_is_top, true),
            ("b.jpg", left_is_bottom, false),
            ("c.heic", heic, true),
        ] {
            let plan = s.plan(&[(name, photo)]);
            let report = export_pdf(&s.db, &plan, &s.out).unwrap();

            let pixels = render(&report, 1);
            assert!(pixels.height > pixels.width, "portrait after turning");
            let red_at = |x: usize, y: usize| pixels.rgbx[(y * pixels.width + x) * 4];
            let middle = pixels.width / 2;
            let top_is_dark = red_at(middle, pixels.height / 4) < 128;
            let bottom_is_dark = red_at(middle, pixels.height * 3 / 4) < 128;
            assert_eq!((top_is_dark, bottom_is_dark), (dark_at_top, !dark_at_top));
        }
    }

    #[test]
    fn a_filled_form_field_becomes_part_of_the_page() {
        let s = setup();
        let mut doc = build_pdf(&[Some("Tenancy agreement")]);
        // The look of the filled field: a black box, so a render would show it too.
        let mut form = Dictionary::new();
        form.set("Type", Object::Name(b"XObject".to_vec()));
        form.set("Subtype", Object::Name(b"Form".to_vec()));
        form.set("BBox", vec![0.into(), 0.into(), 200.into(), 50.into()]);
        let look = doc.add_object(Stream::new(form, b"0 0 200 50 re f".to_vec()));
        let mut looks = Dictionary::new();
        looks.set("N", Object::Reference(look));
        let mut field = Dictionary::new();
        field.set("Type", Object::Name(b"Annot".to_vec()));
        field.set("Subtype", Object::Name(b"Widget".to_vec()));
        field.set("FT", Object::Name(b"Tx".to_vec()));
        field.set("T", Object::string_literal("signature"));
        field.set("V", Object::string_literal("Signed by Alex"));
        field.set("F", 4);
        field.set("Rect", vec![72.into(), 100.into(), 272.into(), 150.into()]);
        field.set("AP", looks);
        let field = doc.add_object(field);
        let mut acro_form = Dictionary::new();
        acro_form.set("Fields", vec![Object::Reference(field)]);
        doc.catalog_mut().unwrap().set("AcroForm", acro_form);
        let page = doc.get_pages()[&1];
        doc.get_object_mut(page)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Annots", vec![Object::Reference(field)]);

        let plan = s.plan(&[
            ("a.pdf", text_pdf(&["Cover letter"])),
            ("b.pdf", pdf_bytes(&mut doc)),
        ]);
        let report = export_pdf(&s.db, &plan, &s.out).unwrap();

        let merged = Document::load(&report.file.path).unwrap();
        let annotations = merged.get_page_annotations(merged.get_pages()[&2]).unwrap();
        assert!(annotations.is_empty());
        assert!(render(&report, 2).dark_share() > 0.01, "the look is gone");
    }

    #[test]
    fn a_locked_or_damaged_file_is_skipped_and_named() {
        let s = setup();
        let plan = s.plan(&[
            ("locked.pdf", encrypted_pdf("Secret", "user")),
            ("good.pdf", text_pdf(&["Good page"])),
            ("damaged.pdf", b"not a pdf".to_vec()),
            ("damaged.jpg", b"not a photo".to_vec()),
            ("damaged.heic", b"not a photo".to_vec()),
        ]);

        let report = export_pdf(&s.db, &plan, &s.out).unwrap();

        assert_eq!(report.pages, 1);
        assert!(has_text(&exported_pages(&report)[0], "Good page"));
        let skipped: Vec<(String, ExportSkip)> = report
            .skipped
            .iter()
            .map(|skip| (crate::index::file_name(&skip.source), skip.reason))
            .collect();
        assert_eq!(
            skipped,
            [
                ("locked.pdf".to_string(), ExportSkip::Locked),
                ("damaged.pdf".to_string(), ExportSkip::Unreadable),
                ("damaged.jpg".to_string(), ExportSkip::Unreadable),
                ("damaged.heic".to_string(), ExportSkip::Unreadable),
            ]
        );
    }

    /// PDFKit raises an exception for this note, which would close the app.
    #[test]
    fn a_document_with_a_damaged_note_is_skipped_and_the_others_are_exported() {
        let s = setup();
        let damaged = || pdf_bytes(&mut damaged_note_pdf());
        let plan = s.plan(&[
            ("first.pdf", text_pdf(&["First page"])),
            ("damaged-1.pdf", damaged()),
            ("locked.pdf", encrypted_pdf("Secret", "user")),
            ("damaged-2.pdf", damaged()),
            ("last.pdf", text_pdf(&["Last page"])),
        ]);

        let report = export_pdf(&s.db, &plan, &s.out).unwrap();

        let pages = exported_pages(&report);
        assert_eq!(pages.len(), 2);
        assert!(has_text(&pages[0], "First page") && has_text(&pages[1], "Last page"));
        let skipped: Vec<(String, ExportSkip)> = (report.skipped.iter())
            .map(|skip| (crate::index::file_name(&skip.source), skip.reason))
            .collect();
        assert_eq!(
            skipped,
            [
                ("damaged-1.pdf".to_string(), ExportSkip::Unreadable),
                ("locked.pdf".to_string(), ExportSkip::Locked),
                ("damaged-2.pdf".to_string(), ExportSkip::Unreadable),
            ]
        );

        let only_damaged = export_pdf(&s.db, &s.plan(&[("a.pdf", damaged())]), &s.out);
        let Err(ExportError::NothingToExport(skipped)) = only_damaged else {
            panic!("{only_damaged:?}");
        };
        assert_eq!(skipped[0].source, s.docs.join("a.pdf"));
        assert_eq!(skipped[0].reason, ExportSkip::Unreadable);
        assert_eq!(names(&s.out), ["uk-visa-application.pdf"]);
    }

    #[test]
    fn when_no_file_opens_nothing_is_written() {
        let s = setup();
        let plan = s.plan(&[("locked.pdf", encrypted_pdf("Secret", "user"))]);

        let result = export_pdf(&s.db, &plan, &s.out);

        assert!(matches!(result, Err(ExportError::NothingToExport(_))));
        assert!(names(&s.out).is_empty());
        assert_eq!(s.db.latest_apply().unwrap(), None);
    }

    #[test]
    fn a_pdf_that_opens_without_a_password_is_exported() {
        // Banks often encrypt with an empty password, only to forbid editing.
        let s = setup();
        let plan = s.plan(&[("statement.pdf", encrypted_pdf("Bank statement", ""))]);

        let report = export_pdf(&s.db, &plan, &s.out).unwrap();

        assert!(report.skipped.is_empty());
        assert!(has_text(&exported_pages(&report)[0], "Bank statement"));
    }

    /// The same photo twice, with another one in between.
    #[test]
    fn photos_keep_their_order_and_one_file_can_be_in_the_pack_twice() {
        let s = setup();
        let photo = |shade: u8| jpeg_of(200, 300, move |_, _| [shade; 3]);
        let (dark, light) = (photo(40), photo(200));
        let mut plan = s.plan(&[("dark.jpg", dark), ("light.jpg", light)]);
        plan.items.push(plan.items[0].clone());

        let report = export_pdf(&s.db, &plan, &s.out).unwrap();

        assert_eq!((report.pages, report.skipped.len()), (3, 0));
        let shades = [1, 2, 3].map(|page| {
            let pixels = render(&report, page);
            pixels.rgbx[(pixels.height / 2 * pixels.width + pixels.width / 2) * 4]
        });
        assert!(
            shades[0] < 80 && shades[1] > 160 && shades[2] < 80,
            "{shades:?}"
        );
        assert_eq!(undo(&s.db, report.operation_id).unwrap().removed.len(), 1);
    }
}
