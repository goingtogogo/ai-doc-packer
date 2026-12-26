//! Forms filled in with the app and then exported in a pack (#113 with ADR 0010).

use super::*;
use crate::preview::form_tests::{
    ANSWERS, DRAWN, TICK, at, entries, form_pdf, holds, id, ink, question, text,
};
use crate::preview::{BoxId, Value, fill};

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

fn join_all(forms: &[&[u8]]) -> Vec<u8> {
    let documents: Vec<_> = forms
        .iter()
        .map(|form| (FileKind::Pdf, form.to_vec()))
        .collect();
    let merged = merge(&documents).unwrap();
    assert_eq!(merged.skipped, []);
    // `form_pdf` always makes two pages.
    assert_eq!(merged.pages, 2 * forms.len());
    merged.bytes
}

/// The first page of document `number` reads and looks as it does in `form`.
fn assert_same(pdf: &[u8], number: usize, form: &[u8], values: &[(BoxId, Value)]) {
    for (box_id, value) in values {
        let there = BoxId {
            page: 2 * number,
            index: box_id.index,
        };
        let place = format!("document {number}, box {}", box_id.index);
        let (before, after) = (ink(form, *box_id), ink(pdf, there));
        // PDFKit draws a choice again, a few pixels differently, and then reads out its code.
        if matches!(value, Value::Choice(_)) {
            assert!(before > 50 && before.abs_diff(after) < 10, "{place}");
        } else {
            assert!(holds(pdf, there, value), "{place}");
            assert_eq!(before, after, "{place}");
        }
    }
}

#[test]
fn a_filled_form_shows_its_values_in_the_joined_pdf() {
    for (values, code) in [
        (answers("Anna", true, 0, true), "uk"),
        // PDFKit's own save loses every answer but the first of a question.
        (answers("Boris", false, 1, false), "fr"),
    ] {
        let filled = fill(&form(), &values).unwrap();
        let joined = join_all(&[&filled]);
        assert_same(&joined, 0, &filled, &values);
        let country = entries(&joined, "country");
        assert_eq!(
            country.get(b"V").unwrap().as_str().unwrap(),
            code.as_bytes()
        );
    }
}

/// Their boxes have the same names, and PDFKit gives boxes with one name the same ticks.
#[test]
fn copies_of_one_form_keep_their_own_values() {
    let empty = form();
    let anna = answers("Anna", true, 0, true);
    let boris = answers("Boris", false, 1, false);
    let filled = [&anna, &boris].map(|values| fill(&empty, values).unwrap());
    let joined = join_all(&[&empty, &filled[0], &filled[1], &filled[0]]);
    for index in [0, 1, 4, 5] {
        assert_eq!(ink(&joined, id(index)), 0, "the empty form, box {index}");
    }
    assert_same(&joined, 1, &filled[0], &anna);
    assert_same(&joined, 2, &filled[1], &boris);
    assert_same(&joined, 3, &filled[0], &anna);
    // Only the later ones got new names.
    for name in ["name", "name-2", "name-3", "name-4"] {
        entries(&joined, name);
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
                let joined = join_all(&[&filled, &empty, &filled]);
                for index in 0..3 {
                    let is_on = holds(&filled, id(index), &Value::Tick(true));
                    let values = [(id(index), Value::Tick(is_on))];
                    assert_same(&joined, 0, &filled, &values);
                    assert_same(&joined, 1, &empty, &[(id(index), Value::Tick(false))]);
                    assert_same(&joined, 2, &filled, &values);
                }
            }
        }
    }
}

/// Such a file is not turned down, and shows the tick that other apps show for it.
#[test]
fn a_tick_that_only_the_look_of_a_box_has_is_kept() {
    let looks = "/AP << /N << /Ja 6 0 R /Off 7 0 R >> >>";
    let form = form_pdf(&[&at(0, &format!("/FT /Btn /T (t) /AS /Ja {looks}"))], &[]);
    let joined = join_all(&[&form]);
    assert!(holds(&joined, id(0), &Value::Tick(true)));
    assert!(ink(&joined, id(0)) > 100);
}

/// Half a letter in a name ends the app if it is read as a Rust string.
#[test]
fn a_field_with_half_a_letter_in_its_name_can_be_joined() {
    let form = form_pdf(&[&at(0, "/FT /Tx /T <FEFFD800> /V (hello)")], &[]);
    let joined = join_all(&[&form, &form]);
    for page in [0, 2] {
        assert!(ink(&joined, BoxId { page, index: 0 }) > 50);
    }
}

/// The two boxes have one name but contradict each other, and only the renamed copy loses a tick.
#[test]
fn a_form_that_loses_a_tick_only_next_to_another_is_left_out_and_named() {
    let look = |name| format!("/AP << /N << /{name} 6 0 R /Off 7 0 R >> >>");
    let on = format!("/FT /Btn /T (b) /Ff 32768 /AS /Ja /V /Ja {}", look("Ja"));
    let off = format!(
        "/FT /Btn /T (b) /Ff 33587200 /AS /Off /V /Yes {}",
        look("Yes")
    );
    let form = form_pdf(&[&at(0, &on), &at(1, &off)], &[]);
    let other = form_pdf(&[&at(0, TICK)], &[]);
    let documents = [&form, &form, &other].map(|form| (FileKind::Pdf, form.clone()));
    let merged = merge(&documents).unwrap();
    assert_eq!(merged.skipped, [(1, ExportSkip::Unreadable)]);
    assert_eq!(merged.pages, 4);
}
