//! Forms filled in with the app and then exported in a pack (#113 with ADR 0010).

use pdf_extract::{Dictionary, Document, Object, Permissions, Stream};

use super::*;
use crate::extract::pdf::tests::{build_pdf, save};
use crate::extract::{Page as TextPage, pdf_pages};
use crate::preview::form_tests::{
    ANSWERS, DRAWN, TICK, area_of, at, form_pdf, id, ink, ink_in, protected, question, text,
};
use crate::preview::{Area, BoxId, PreviewFile, Value, fill};

const CHOICE: usize = 3;

/// A text, a tick, a tick without a drawing, a choice, and a question with two answers.
fn form() -> Vec<u8> {
    let options = "/Opt [[(uk) (United Kingdom)] [(fr) (France)]]";
    let answer = |row, name| {
        let drawings = format!("/AP << /N << /{name} 6 0 R /Off 7 0 R >> >>");
        at(row, &format!("/Parent 14 0 R /AS /Off {drawings}"))
    };
    let boxes = [
        at(0, "/FT /Tx /T (name)"),
        at(1, TICK),
        at(2, "/FT /Btn /T (bare)"),
        at(
            CHOICE,
            &format!("/FT /Ch /Ff 131072 /T (country) {options}"),
        ),
        answer(4, "A"),
        answer(5, "B"),
        "/Subtype /None /FT /Btn /Ff 49152 /T (q) /V /Off /Kids [12 0 R 13 0 R]".to_string(),
    ];
    form_pdf(&boxes.each_ref().map(String::as_str), &[])
}

fn answers(name: &str, tick: bool, country: usize, is_first: bool) -> Vec<(BoxId, Value)> {
    vec![
        (id(0), text(name)),
        (id(1), Value::Tick(tick)),
        (id(2), Value::Tick(tick)),
        (id(CHOICE), Value::Choice(country)),
        (id(if is_first { 4 } else { 5 }), Value::Tick(true)),
    ]
}

fn merge_all(forms: &[&[u8]]) -> Vec<u8> {
    let documents: Vec<_> = forms
        .iter()
        .map(|form| (FileKind::Pdf, form.to_vec()))
        .collect();
    let merged = merge(documents).unwrap();
    assert_eq!(merged.skipped, []);
    // `form_pdf` always makes two pages.
    assert_eq!(merged.pages, 2 * forms.len());
    merged.bytes
}

/// The first page of document `number` has the ink of `form` in each of its first boxes.
fn assert_same(pdf: &[u8], number: usize, form: &[u8], boxes: usize) {
    for index in 0..boxes {
        let mut area = area_of(form, id(index));
        // Without the arrow that a list has on screen.
        if boxes > CHOICE && index == CHOICE {
            area = Area {
                width: area.width * 0.8,
                ..area
            };
        }
        let (before, after) = (ink_in(form, 0, area), ink_in(pdf, 2 * number, area));
        assert!(
            before.abs_diff(after) <= before / 10,
            "document {number}, box {index}: {before} became {after}"
        );
    }
}

fn words(pdf: &[u8], page: usize) -> String {
    match &pdf_pages(pdf).unwrap()[page] {
        TextPage::Text(text) => text.clone(),
        _ => String::new(),
    }
}

#[test]
fn a_filled_form_shows_its_values_as_text_on_the_page() {
    for (values, name, country) in [
        (answers("Anna", true, 0, true), "Anna", "United Kingdom"),
        (answers("Boris", false, 1, false), "Boris", "France"),
    ] {
        let filled = fill(&form(), &values).unwrap();
        let merged = merge_all(&[&filled]);
        assert_same(&merged, 0, &filled, 6);
        let words = words(&merged, 0);
        assert!(words.contains(name) && words.contains(country), "{words}");
    }
}

#[test]
fn copies_of_one_form_keep_their_own_values() {
    let empty = form();
    let anna = fill(&empty, &answers("Anna", true, 0, true)).unwrap();
    let boris = fill(&empty, &answers("Boris", false, 1, false)).unwrap();
    let merged = merge_all(&[&empty, &anna, &boris, &anna]);
    for (number, form) in [&empty, &anna, &boris, &anna].into_iter().enumerate() {
        assert_same(&merged, number, form, 6);
    }
}

#[test]
fn every_answer_of_a_question_survives_however_the_form_is_made() {
    let together = ANSWERS | 1 << 25;
    // With `together`, and for tick boxes (0), the boxes of one name go on as one.
    for flags in [ANSWERS, together, 0] {
        for drawing in ["", DRAWN] {
            let empty = question(flags, [drawing; 3]);
            for picked in 0..3 {
                let filled = fill(&empty, &[(id(picked), Value::Tick(true))]).unwrap();
                assert!(ink(&filled, id(picked)) > 0);
                let merged = merge_all(&[&filled, &empty, &filled]);
                assert_same(&merged, 0, &filled, 3);
                assert_same(&merged, 1, &empty, 3);
                assert_same(&merged, 2, &filled, 3);
            }
        }
    }
}

/// Half a letter in a name ends the app if it is read as a Rust string.
#[test]
fn a_field_with_half_a_letter_in_its_name_is_exported() {
    let form = form_pdf(&[&at(0, "/FT /Tx /T <FEFFD800> /V (hello)")], &[]);
    assert_same(&merge_all(&[&form, &form]), 1, &form, 1);
}

pub(super) fn turned(pdf: &[u8], degrees: i64) -> Vec<u8> {
    let mut doc = Document::load_mem(pdf).unwrap();
    let page = doc.get_pages()[&1];
    let page = doc.get_object_mut(page).unwrap().as_dict_mut().unwrap();
    page.set("Rotate", degrees);
    save(&mut doc)
}

/// In the preview and in the export. PDFKit itself leaves it out on a page that is turned.
#[test]
fn a_signature_shows_on_a_turned_page_too() {
    let signed = "/FT /Sig /T (s) /V << /Type /Sig >> /AP << /N 6 0 R >>";
    let upright = form_pdf(&[&at(0, signed)], &[]);
    // The top left corner, where the box is.
    let corner = Area {
        left: 0.0,
        top: 0.0,
        width: 0.5,
        height: 0.2,
    };
    let expected = ink_in(&upright, 0, corner);
    assert!(expected > 100);
    for turns in 0..4u8 {
        let form = turned(&upright, 90 * i64::from(turns));
        // A page on its side is drawn smaller here.
        for pdf in [&form, &merge_all(&[&form])] {
            let found = ink_in(pdf, 0, corner.turned(turns));
            assert!(found > expected / 2, "{turns} turns: {found}");
        }
    }
}

#[test]
fn a_signature_left_of_and_below_zero_shows_too() {
    let signed = "/Subtype /Widget /F 4 /Rect [-250 -350 -50 -290] /FT /Sig /T (s) \
                  /V << /Type /Sig >> /AP << /N 6 0 R >>";
    let mut doc = Document::load_mem(&form_pdf(&[signed], &[])).unwrap();
    let page = doc.get_pages()[&1];
    let page = doc.get_object_mut(page).unwrap().as_dict_mut().unwrap();
    let corners = [-300, -400, 300, 400];
    page.set("MediaBox", corners.map(Object::from).to_vec());
    let whole = Area {
        left: 0.0,
        top: 0.0,
        width: 1.0,
        height: 1.0,
    };
    let form = save(&mut doc);
    assert!(ink_in(&form, 0, whole) > 100);
    assert!(ink_in(&merge_all(&[&form]), 0, whole) > 100);
}

/// `Print` is flag 4 and `NoView` is 32. PDFKit would go by `Print` here.
#[test]
fn a_page_shows_the_notes_that_show_on_screen() {
    let note = |flags| {
        let place = "/Subtype /Stamp /Rect [50 600 250 700] /AP << /N 6 0 R >>";
        form_pdf(&[&format!("{place} /F {flags}")], &[])
    };
    let place = Area {
        left: 0.0,
        top: 0.0,
        width: 0.5,
        height: 0.4,
    };
    for (flags, is_shown) in [(0, true), (4, true), (2, false), (6, false), (36, false)] {
        let merged = merge_all(&[&note(flags)]);
        assert_eq!(ink_in(&merged, 0, place) > 100, is_shown, "flags {flags}");
    }
}

fn is_noticed(document: &[u8], finished: &[u8]) -> bool {
    let document = open(FileKind::Pdf, document.to_vec()).ok().unwrap();
    let finished = merge_all(&[finished]);
    let different = different_documents(&finished, &[(5, document)]).unwrap();
    if !different.is_empty() {
        assert_eq!(different, [(5, ExportSkip::LooksDifferent)]);
    }
    !different.is_empty()
}

#[test]
fn a_document_with_a_wrong_missing_or_extra_answer_is_named() {
    let empty = form();
    let fill = |value| fill(&empty, &[value]).unwrap();
    let anna = fill((id(0), text("Anna")));
    let one = fill((id(0), text("1")));
    let tick = fill((id(1), Value::Tick(true)));
    let bare = fill((id(2), Value::Tick(true)));
    let uk = fill((id(CHOICE), Value::Choice(0)));
    let france = fill((id(CHOICE), Value::Choice(1)));
    for form in [&empty, &anna, &one, &tick, &bare, &uk, &france] {
        assert!(!is_noticed(form, form));
    }
    for (name, form, other) in [
        ("text", &anna, &empty),
        ("another text", &anna, &one),
        ("one digit", &one, &empty),
        ("tick", &tick, &empty),
        ("bare tick", &bare, &empty),
        ("choice", &uk, &france),
    ] {
        assert!(is_noticed(form, other), "{name}: missing or wrong");
        assert!(is_noticed(other, form), "{name}: extra or wrong");
    }
}

/// PDFKit draws the value, and other apps show the look (`/AS`).
#[test]
fn a_form_with_a_tick_that_apps_disagree_about_is_left_out_and_named() {
    let looks = "/AP << /N << /Ja 6 0 R /Off 7 0 R >> >>";
    let boxes = |entries: &str| at(0, &format!("/FT /Btn /T (t) {looks} {entries}"));
    let good = form_pdf(&[&at(0, TICK)], &[]);
    let ticked = "/V /Ja /AS /Ja";
    for (entries, is_unclear) in [
        (ticked, false),
        ("/V /Off /AS /Off", false),
        // Without a look there is nothing to disagree with.
        ("/V /Ja", false),
        ("/V /Off /AS /Ja", true),
        ("/V /Ja /AS /Off", true),
    ] {
        let form = form_pdf(&["/Subtype /Link /Rect [0 0 9 9]"], &[&boxes(entries)]);
        let documents = [&good, &form].map(|form| (FileKind::Pdf, form.clone()));
        let expected = is_unclear.then_some((1, ExportSkip::UnclearTick));
        let skipped = merge(documents.to_vec()).unwrap().skipped;
        assert_eq!(skipped, Vec::from_iter(expected), "{entries}");
    }
    // PDFKit leaves out the box without a place, so the order alone is not enough.
    let broken = boxes("").replace("[50 760 250 780]", "null");
    let form = form_pdf(
        &[
            &broken,
            &at(1, &format!("/FT /Btn /T (u) {looks} {ticked}")),
        ],
        &[],
    );
    merge_all(&[&form, &turned(&form, 90)]);
    let hidden = boxes("/V /Off /AS /Ja").replace("/F 4", "/F 2");
    merge_all(&[&form_pdf(&[&hidden], &[])]);
}

#[test]
fn an_open_comment_stays_out_and_its_icon_and_the_answers_stay() {
    let comment = "/Subtype /Text /Rect [500 600 520 620] /F 4 /Contents (Private) /Popup 9 0 R";
    // The window covers the text box.
    let window = "/Subtype /Popup /Rect [40 700 300 790] /Parent 8 0 R /Open true";
    let answer = at(0, "/FT /Tx /T (name) /V (hello)");
    let form = form_pdf(&[comment, window, &answer], &[]);
    let merged = merge_all(&[&form]);
    let words = words(&merged, 0);
    assert!(
        words.contains("hello") && !words.contains("Private"),
        "{words}"
    );
    let plain = form_pdf(&[&answer], &[]);
    // The preview does show the window, over the answer.
    assert_ne!(ink(&form, id(0)), ink(&plain, id(0)));
    assert_same(&merged, 0, &plain, 1);
    let icon = Area {
        left: 0.8,
        top: 0.2,
        width: 0.1,
        height: 0.1,
    };
    assert!(ink_in(&merged, 0, icon) > 10);
}

/// `form` with another look for its first box, in the form's own font.
fn with_text_look(form: &[u8], look: &str) -> Vec<u8> {
    let mut doc = Document::load_mem(form).unwrap();
    let mut entries = Dictionary::new();
    entries.set("Type", "XObject");
    entries.set("Subtype", "Form");
    entries.set("BBox", [0, 0, 200, 20].map(Object::from).to_vec());
    let content = format!("/Tx BMC q BT /Helv 12 Tf 0 g 2 6 Td ({look}) Tj ET Q EMC");
    let look = doc.add_object(Stream::new(entries, content.into_bytes()));
    let first_box = doc.get_dictionary_mut((8, 0)).unwrap();
    let looks = Dictionary::from_iter([("N", Object::Reference(look))]);
    first_box.set("AP", looks);
    save(&mut doc)
}

/// PDFKit draws the value, and other apps show the look.
#[test]
fn a_form_with_a_text_that_apps_disagree_about_is_left_out_and_named() {
    let good = form_pdf(&[&at(0, TICK)], &[]);
    for (value, look, is_unclear) in [
        ("", "Look only 900", true),
        ("/V ()", "Look only 900", true),
        ("/V (100)", "Look says 900", true),
        ("/V (Anna)", "Boris", true),
        ("/V (1234.5)", "GBP 1,234.50", false),
        ("/V (2026-12-26)", "26 Dec 2026", false),
        ("/V (Anna)", "Anna", false),
        // Other apps then make the look from the value.
        ("/V (Anna)", "", false),
        ("", "", false),
        ("/V (secret) /Ff 8192", "******", false),
    ] {
        let form = form_pdf(&[&at(0, &format!("/FT /Tx /T (t) {value}"))], &[]);
        let form = with_text_look(&form, look);
        let locked = protected(&form, Permissions::PRINTABLE);
        let documents = vec![
            (FileKind::Pdf, good.clone()),
            (FileKind::Pdf, form),
            (FileKind::Pdf, locked),
        ];
        let skipped = merge(documents).unwrap().skipped;
        let expected = [1, 2].map(|index| (index, ExportSkip::UnclearText));
        let expected = if is_unclear { &expected[..] } else { &[] };
        assert_eq!(skipped, expected, "{value} and {look}");
    }
}

#[test]
fn a_long_answer_that_runs_out_of_its_box_is_the_same_answer() {
    let long = "A very long answer ".repeat(20);
    let form = form_pdf(&[&at(0, &format!("/FT /Tx /T (t) /V ({long})"))], &[]);
    merge_all(&[&with_text_look(&form, &long)]);
}

/// PDFKit opens it, but it is not known what other apps show.
#[test]
fn a_form_that_could_not_be_checked_is_not_called_damaged() {
    let damaged_end = |mut pdf: Vec<u8>| {
        pdf.extend([b' '; 3000]);
        pdf
    };
    let ticked = damaged_end(form_pdf(&[&at(0, TICK)], &[]));
    let plain = damaged_end(form_pdf(&[], &[]));
    assert!(Document::load_mem(&ticked).is_err() && Document::load_mem(&plain).is_err());
    let documents = [ticked, plain].map(|pdf| (FileKind::Pdf, pdf));
    let merged = merge(documents.to_vec()).unwrap();
    assert_eq!(merged.skipped, [(0, ExportSkip::Unchecked)]);
    assert_eq!(merged.pages, 2);
}

/// macOS leaves the missing pages out or draws blank ones.
#[test]
fn a_pdf_whose_pages_do_not_add_up_is_left_out() {
    let pages = [Some("words"); 6];
    let mut missing_page = build_pdf(&pages);
    let third = missing_page.get_pages()[&3];
    missing_page.objects.remove(&third);
    let mut too_few = build_pdf(&pages);
    let tree = too_few.catalog().unwrap().get(b"Pages").unwrap();
    let tree = tree.as_reference().unwrap();
    too_few.get_dictionary_mut(tree).unwrap().set("Count", 4);
    // Its ticks can't be matched with the pages.
    let unclear = at(
        0,
        "/FT /Btn /T (t) /V /Off /AS /Ja /AP << /N << /Ja 6 0 R /Off 7 0 R >> >>",
    );
    let mut no_type = Document::load_mem(&form_pdf(&[], &[&unclear])).unwrap();
    let first = no_type.get_pages()[&1];
    no_type.get_dictionary_mut(first).unwrap().remove(b"Type");
    let good = build_pdf(&pages);
    let documents =
        [good, missing_page, too_few, no_type].map(|mut doc| (FileKind::Pdf, save(&mut doc)));

    let merged = merge(documents.to_vec()).unwrap();

    let expected = [1, 2, 3].map(|index| (index, ExportSkip::Unreadable));
    assert_eq!(merged.skipped, expected);
    assert_eq!(merged.pages, 6);
}

#[test]
fn a_cropped_page_shows_only_what_the_reader_sees() {
    let mut doc =
        Document::load_mem(&form_pdf(&[&at(0, "/FT /Tx /T (t) /V (hello)")], &[])).unwrap();
    let page = doc.get_pages()[&1];
    let page = doc.get_dictionary_mut(page).unwrap();
    // Its box is at 50 to 250 and 760 to 780.
    page.set("CropBox", [40, 700, 300, 800].map(Object::from).to_vec());
    let form = save(&mut doc);
    for degrees in [0, 90, 180, 270] {
        let form = turned(&form, degrees);
        let merged = merge_all(&[&form]);
        let sizes = |pdf: &[u8]| PreviewFile::from_pdf(pdf).unwrap().page_sizes();
        assert_eq!(sizes(&merged), sizes(&form));
        assert_same(&merged, 0, &form, 1);
        assert!(ink(&form, id(0)) > 50);
    }
}

/// PDFKit draws a very thick frame in another place on screen than in a PDF.
#[test]
fn a_document_that_would_look_different_is_left_out_and_the_others_stay() {
    let good = form_pdf(&[&at(0, TICK)], &[]);
    let frame = "/BS << /W 30 /S /S >> /MK << /BC [0 0 0] >>";
    let thick = format!("/Subtype /Widget /FT /Tx /T (t) /F 4 /Rect [200 300 400 500] {frame}");
    let thick = form_pdf(&[&thick], &[]);
    let documents = [&good, &thick, &good].map(|pdf| (FileKind::Pdf, pdf.clone()));
    let merged = merge(documents.to_vec()).unwrap();
    assert_eq!(merged.skipped, [(1, ExportSkip::LooksDifferent)]);
    assert_eq!(merged.pages, 4);
}

#[test]
fn a_pdf_that_is_cut_short_is_left_out() {
    let pdf = save(&mut build_pdf(&[Some("words"); 6]));
    for length in [pdf.len() * 3 / 10, pdf.len() * 6 / 10, pdf.len() * 95 / 100] {
        let merged = merge(vec![(FileKind::Pdf, pdf[..length].to_vec())]).unwrap();
        assert_eq!(merged.skipped, [(0, ExportSkip::Unreadable)], "{length}");
    }
}
