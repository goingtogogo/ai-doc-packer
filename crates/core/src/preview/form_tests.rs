//! Forms with the real PDFKit, so macOS only.

use pdf_extract::{Dictionary, Document, EncryptionState, EncryptionVersion, Object, Permissions};

use super::*;

/// Two pages with these boxes. The first box is object 8, and so on. Object 6 draws a tick and
/// 7 draws nothing.
pub(crate) fn form_pdf(page_1: &[&str], page_2: &[&str]) -> Vec<u8> {
    let numbers = |from: usize, count: usize| -> String {
        (from..from + count)
            .map(|number| format!("{number} 0 R "))
            .collect()
    };
    let (first, second) = (
        numbers(8, page_1.len()),
        numbers(8 + page_1.len(), page_2.len()),
    );
    let named = (8..)
        .zip(page_1.iter().chain(page_2))
        .filter(|(_, entries)| entries.contains("/T "));
    let fields: String = named.map(|(number, _)| format!("{number} 0 R ")).collect();
    let page = |notes: &str| {
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Annots [{notes}] >>")
    };
    let drawing = |content: &str| {
        let length = content.len();
        format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 20 20] /Resources << >> \
             /Length {length} >>\nstream\n{content}\nendstream"
        )
    };
    let mut objects = vec![
        format!(
            "<< /Type /Catalog /Pages 2 0 R /Perms << /UR3 << /Type /Sig >> >> /AcroForm << \
             /Fields [{fields}] /DA (/Helv 12 Tf 0 g) /XFA [(template) 6 0 R] \
             /DR << /Font << /Helv 5 0 R >> >> >> >>"
        ),
        "<< /Type /Pages /Count 2 /Kids [3 0 R 4 0 R] >>".to_string(),
        page(&first),
        page(&second),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        drawing("0 g 4 4 12 12 re f"),
        drawing("q Q"),
    ];
    let boxes = page_1.iter().chain(page_2);
    objects.extend(boxes.map(|entries| format!("<< /Type /Annot {entries} >>")));
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut starts = String::new();
    for (ix, object) in objects.iter().enumerate() {
        starts += &format!("{:010} 00000 n \n", pdf.len());
        pdf.extend(format!("{} 0 obj\n{object}\nendobj\n", ix + 1).bytes());
    }
    let (table, size) = (pdf.len(), objects.len() + 1);
    let end = format!(
        "xref\n0 {size}\n0000000000 65535 f \n{starts}\
         trailer << /Size {size} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n"
    );
    pdf.extend(end.bytes());
    pdf
}

/// A form box `row` rows from the top of the page.
pub(crate) fn at(row: usize, entries: &str) -> String {
    let bottom = 760 - 40 * row;
    let top = bottom + 20;
    format!("/Subtype /Widget /F 4 /Rect [50 {bottom} 250 {top}] {entries}")
}

pub(crate) const TICK: &str =
    "/FT /Btn /T (tick) /V /Off /AS /Off /AP << /N << /Ja 6 0 R /Off 7 0 R >> >>";

pub(crate) fn id(index: usize) -> BoxId {
    BoxId { page: 0, index }
}

pub(crate) fn text(words: &str) -> Value {
    Value::Text(words.to_string())
}

fn boxes(pdf: &[u8], page: usize) -> Vec<FormBox> {
    PreviewFile::from_pdf(pdf).unwrap().form_boxes(page)
}

fn can_fill(pdf: &[u8]) -> bool {
    PreviewFile::from_pdf(pdf).unwrap().can_fill()
}

fn holds(pdf: &[u8], id: BoxId, value: &Value) -> bool {
    let boxes = boxes(pdf, id.page);
    let found = boxes.iter().find(|form_box| form_box.id == id).unwrap();
    value.is_in(&found.kind)
}

/// The box with this name, as other apps read it.
fn entries(pdf: &[u8], name: &str) -> Dictionary {
    let doc = Document::load_mem(pdf).unwrap();
    let mut boxes = doc
        .objects
        .values()
        .filter_map(|object| object.as_dict().ok());
    let is_it = |found: &&Dictionary| {
        let found = found.get(b"T").and_then(Object::as_str);
        found.is_ok_and(|found| found == name.as_bytes())
    };
    boxes.find(is_it).unwrap().clone()
}

/// The number of dark pixels in a box, as the preview draws it.
pub(crate) fn ink(pdf: &[u8], id: BoxId) -> usize {
    ink_in(pdf, id.page, area_of(pdf, id))
}

pub(crate) fn area_of(pdf: &[u8], id: BoxId) -> Area {
    let boxes = boxes(pdf, id.page);
    let found = boxes.iter().find(|form_box| form_box.id == id);
    found.unwrap().area
}

pub(crate) fn ink_in(pdf: &[u8], page: usize, area: Area) -> usize {
    let file = PreviewFile::from_pdf(pdf).unwrap();
    let pixels = file.draw(page, 600, 0).unwrap();
    let is_inside = |ix: usize| {
        let x = (ix as u32 % pixels.width) as f64 / f64::from(pixels.width);
        let y = (ix as u32 / pixels.width) as f64 / f64::from(pixels.height);
        (area.left..area.left + area.width).contains(&x)
            && (area.top..area.top + area.height).contains(&y)
    };
    let pixels = pixels.bgra.as_chunks::<4>().0.iter().enumerate();
    pixels
        .filter(|(ix, pixel)| pixel[1] < 128 && is_inside(*ix))
        .count()
}

#[test]
fn text_is_filled_in_drawn_and_read_back() {
    let one_line = at(0, "/FT /Tx /T (name)");
    let many_lines = at(1, "/FT /Tx /T (address) /Ff 4096 /V (old)");
    let pdf = form_pdf(&[&one_line, &many_lines], &[]);
    let values = [(id(0), text("Лейла Ağaç")), (id(1), text("1 Road\nTown €"))];
    let filled = fill(&pdf, &values).unwrap();
    for (id, value) in &values {
        assert!(!holds(&pdf, *id, value));
        assert!(holds(&filled, *id, value));
    }
    assert_eq!(ink(&pdf, id(0)), 0);
    assert!(ink(&filled, id(0)) > 50);
    // Emptied again.
    let emptied = fill(&filled, &[(id(0), text(""))]).unwrap();
    assert!(holds(&emptied, id(0), &text("")));
    assert_eq!(ink(&emptied, id(0)), 0);
}

#[test]
fn a_tick_stays_ticked_in_this_app_and_in_others() {
    let bare = at(1, "/FT /Btn /T (bare)");
    let tick = at(0, TICK);
    let pdf = form_pdf(&[&tick, &bare], &[]);
    let on = fill(
        &pdf,
        &[(id(0), Value::Tick(true)), (id(1), Value::Tick(true))],
    )
    .unwrap();
    for (index, name, state) in [(0, "tick", "Ja"), (1, "bare", "Yes")] {
        assert!(holds(&pdf, id(index), &Value::Tick(false)));
        assert!(holds(&on, id(index), &Value::Tick(true)));
        assert!(ink(&on, id(index)) > 100, "{name}");
        let entries = entries(&on, name);
        for key in [b"AS".as_slice(), b"V"] {
            assert_eq!(
                entries.get(key).unwrap().as_name().unwrap(),
                state.as_bytes()
            );
        }
        // The saved copy can be opened and unticked.
        let off = fill(&on, &[(id(index), Value::Tick(false))]).unwrap();
        assert!(holds(&off, id(index), &Value::Tick(false)));
        assert_eq!(ink(&off, id(index)), 0, "{name}");
    }
}

#[test]
fn only_one_answer_of_a_question_stays_on() {
    let answer = |row, name| {
        let drawings = format!("/AP << /N << /{name} 6 0 R /Off 7 0 R >> >>");
        at(row, &format!("/Parent 10 0 R /AS /Off {drawings}"))
    };
    let (yes, no) = (answer(0, "A"), answer(1, "B"));
    // Object 10 holds the question. It is on no page of its own, so it is no box.
    let question = "/Subtype /None /FT /Btn /Ff 49152 /T (q) /V /Off /Kids [8 0 R 9 0 R]";
    let pdf = form_pdf(&[&yes, &no, question], &[]);
    let kinds = boxes(&pdf, 0).into_iter().map(|form_box| form_box.kind);
    let off = BoxKind::Tick {
        on: false,
        can_untick: false,
    };
    assert!(kinds.collect::<Vec<_>>() == vec![off; 2]);

    let values = [(id(0), Value::Tick(true)), (id(1), Value::Tick(true))];
    let filled = fill(&pdf, &values).unwrap();
    assert!(holds(&filled, id(0), &Value::Tick(false)));
    assert!(holds(&filled, id(1), &Value::Tick(true)));
    let answer = entries(&filled, "q").get(b"V").cloned();
    assert_eq!(answer.unwrap().as_name().unwrap(), b"B");
}

/// Three answers of one question, each with its own entries besides the usual ones.
pub(crate) fn question(flags: u32, answers: [&str; 3]) -> Vec<u8> {
    let answers = [0, 1, 2].map(|row| at(row, &format!("/Parent 11 0 R {}", answers[row])));
    let kids = "/Kids [8 0 R 9 0 R 10 0 R]";
    let question = format!("/Subtype /None /FT /Btn /Ff {flags} /T (q) /V /Off {kids}");
    form_pdf(&[&answers[0], &answers[1], &answers[2]], &[&question])
}

pub(crate) const ANSWERS: u32 = 1 << 15;
pub(crate) const DRAWN: &str = "/AS /Off /AP << /N << /Yes 6 0 R /Off 7 0 R >> >>";

fn ticked(pdf: &[u8]) -> Vec<bool> {
    let is_on = |ix| holds(pdf, id(ix), &Value::Tick(true));
    (0..3).map(is_on).collect()
}

#[test]
fn one_answer_never_ticks_the_others() {
    for drawing in ["", DRAWN] {
        let pdf = question(ANSWERS, [drawing; 3]);
        let filled = fill(&pdf, &[(id(1), Value::Tick(true))]).unwrap();
        assert_eq!(ticked(&filled), [false, true, false]);
        for (ix, is_on) in [false, true, false].into_iter().enumerate() {
            assert_eq!(ink(&filled, id(ix)) > 100, is_on, "{ix} of {drawing:?}");
        }
        // The copy can be opened and answered again.
        let again = fill(&filled, &[(id(2), Value::Tick(true))]).unwrap();
        assert_eq!(ticked(&again), [false, false, true]);
    }
}

#[test]
fn answers_go_together_only_if_the_form_says_so() {
    let together = ANSWERS | 1 << 25;
    // Tick boxes with one name are one box in several places.
    for flags in [together, 0] {
        let pdf = question(flags, [DRAWN; 3]);
        let filled = fill(&pdf, &[(id(1), Value::Tick(true))]).unwrap();
        assert_eq!(ticked(&filled), [true; 3]);
    }
}

#[test]
fn a_change_to_another_box_is_noticed() {
    let (first, tick) = (at(0, "/FT /Tx /T (first)"), at(1, TICK));
    let locked = at(2, "/FT /Tx /T (locked) /Ff 1");
    let pdf = |first: &str| form_pdf(&[first, &tick, &locked], &[]);
    let before = pdf(&first);
    let noticed = |after: &[u8], values: &[(BoxId, Value)]| {
        let [before, after] = [&before, after].map(|pdf| PreviewFile::from_pdf(pdf).unwrap());
        !super::forms::only_these_changed(&before, &after, values)
    };
    let wanted = [(id(0), text("x"))];
    let filled = fill(&before, &wanted).unwrap();
    assert!(!noticed(&filled, &wanted));
    assert!(noticed(&filled, &[(id(0), text("y"))]));
    let more = fill(&filled, &[(id(1), Value::Tick(true))]).unwrap();
    assert!(noticed(&more, &wanted));
    let other_locked = String::from_utf8(before.clone()).unwrap();
    let other_locked = other_locked.replace("/Ff 1 ", "/Ff 1 /V (new) ");
    assert!(noticed(other_locked.as_bytes(), &[]));

    // Two answers on, as an app would read them.
    let answers = |second: &str| {
        let answer = |name: &str| format!("/AS /Off /AP << /N << /{name} 6 0 R /Off 7 0 R >> >>");
        let pdf = question(ANSWERS, [&answer("A"), &answer(second), &answer("C")]);
        let pdf = String::from_utf8(pdf)
            .unwrap()
            .replace("/V /Off", "/V /A  ");
        PreviewFile::from_pdf(pdf.as_bytes()).unwrap()
    };
    let is_fine = |second| {
        let picked = [(id(0), Value::Tick(true))];
        super::forms::only_these_changed(&answers("B"), &answers(second), &picked)
    };
    assert!(is_fine("B") && !is_fine("A"));
}

#[test]
fn a_signed_form_is_not_filled() {
    let name = at(0, "/FT /Tx /T (name)");
    let empty = at(1, "/FT /Sig /T (signature)");
    let signature = "/V << /Type /Sig /ByteRange [0 1 2 3] /Contents <00> >>";
    let signed = at(1, &format!("/FT /Sig /T (signature) {signature}"));
    // The kind of field can be on its parent.
    let above = at(1, &format!("/Parent 10 0 R /T (signature) {signature}"));
    let parent = "/Subtype /None /FT /Sig /Kids [9 0 R]";
    // As signing apps write it: the signature is an object of its own.
    let elsewhere = at(1, "/FT /Sig /T (signature) /V 10 0 R");
    let object = "/Type /Sig /ByteRange [0 1 2 3] /Contents <00>";
    let wanted = [(id(0), text("x"))];
    let unsigned = form_pdf(&[&name, &empty], &[]);
    assert!(may_change(&unsigned) && fill(&unsigned, &wanted).is_ok());
    for pdf in [
        form_pdf(&[&name, &signed], &[]),
        form_pdf(&[&name, &above], &[parent]),
        form_pdf(&[&name, &elsewhere], &[object]),
    ] {
        assert!(!may_change(&pdf));
        assert_eq!(fill(&pdf, &wanted), Err(CantFill));
    }
    assert!(!may_change(b"not a PDF"));
}

#[test]
fn a_choice_with_the_same_words_twice_can_be_made() {
    let options = "/FT /Ch /T (town) /Opt [[(a) (Newport)] [(b) (Newport)]]";
    let pdf = form_pdf(&[&at(0, options)], &[]);
    let filled = fill(&pdf, &[(id(0), Value::Choice(1))]).unwrap();
    let code = entries(&filled, "town").get(b"V").cloned().unwrap();
    assert_eq!(code.as_str().unwrap(), b"b");
}

#[test]
fn a_choice_shows_its_words_and_saves_its_code() {
    let country = "/FT /Ch /Ff 131072 /T (country) /V (fr) /I [1] \
                   /Opt [[(uk) (United Kingdom)] [(fr) (France)]]";
    let number = at(1, "/FT /Ch /T (number) /Opt [(One) (Two)]");
    let country = at(0, country);
    let pdf = form_pdf(&[&country, &number], &[]);
    assert!(holds(&pdf, id(0), &Value::Choice(1)));
    let filled = fill(
        &pdf,
        &[(id(0), Value::Choice(0)), (id(1), Value::Choice(1))],
    )
    .unwrap();
    assert!(holds(&filled, id(0), &Value::Choice(0)));
    assert!(holds(&filled, id(1), &Value::Choice(1)));
    let country = entries(&filled, "country");
    assert_eq!(country.get(b"V").unwrap().as_str().unwrap(), b"uk");
    assert!(!country.has(b"I"));
    assert!(ink(&filled, id(0)) > 50);
}

#[test]
fn boxes_of_one_field_show_the_same_text_on_every_page() {
    let first = at(0, "/Parent 9 0 R");
    let question = "/Subtype /None /FT /Tx /T (name) /Kids [8 0 R 10 0 R]";
    let second = at(3, "/Parent 9 0 R");
    let pdf = form_pdf(&[&first, question], &[&second]);
    let on_page_2 = BoxId { page: 1, index: 0 };
    let filled = fill(&pdf, &[(id(0), text("first")), (on_page_2, text("last"))]).unwrap();
    for id in [id(0), on_page_2] {
        assert!(holds(&filled, id, &text("last")));
        assert!(ink(&filled, id) > 50);
    }
}

#[test]
fn passwords_signatures_buttons_and_locked_boxes_are_left_alone() {
    let left_alone = [
        "/FT /Tx /T (password) /Ff 8192",
        "/FT /Sig /T (signature)",
        "/FT /Btn /T (send) /Ff 65536 /A << /S /SubmitForm /F (https://example.com) >>",
        "/FT /Tx /T (locked) /Ff 1 /V (fixed)",
        "/T (nothing)",
    ];
    let left_alone: Vec<String> = (0..).zip(left_alone).map(|(row, it)| at(row, it)).collect();
    let hidden = at(6, "/FT /Tx /T (hidden)").replace("/F 4", "/F 2");
    let huge = at(7, "/FT /Tx /T (huge) /DA (/Helv 99999999999 Tf 0 g)");
    let last = at(8, "/FT /Tx /T (last)");
    let mut all: Vec<&str> = left_alone.iter().map(String::as_str).collect();
    all.extend([hidden.as_str(), &huge, &last]);
    let pdf = form_pdf(&all, &[]);
    let found: Vec<BoxId> = boxes(&pdf, 0).iter().map(|form_box| form_box.id).collect();
    assert_eq!(found, [id(7)]);
    for index in 0..7 {
        assert_eq!(fill(&pdf, &[(id(index), text("x"))]), Err(CantFill));
    }
}

#[test]
fn a_filled_form_runs_no_script() {
    let script = "/AA << /K << /S /JavaScript /JS (event.value = 'script') >> >>";
    let name = at(0, &format!("/FT /Tx /T (name) {script}"));
    let total = at(
        1,
        "/FT /Tx /T (total) /AA << /C << /S /JavaScript /JS (event.value = 7) >> >>",
    );
    let filled = fill(&form_pdf(&[&name, &total], &[]), &[(id(0), text("mine"))]).unwrap();
    assert!(holds(&filled, id(0), &text("mine")));
    assert!(holds(&filled, id(1), &text("")));
}

#[test]
fn the_old_second_copy_of_the_form_is_not_kept() {
    let name = at(0, "/FT /Tx /T (name)");
    let pdf = form_pdf(&[&name], &[]);
    let filled = fill(&pdf, &[(id(0), text("mine"))]).unwrap();
    let has = |pdf: &[u8], words: &str| pdf.windows(words.len()).any(|at| at == words.as_bytes());
    for words in ["/XFA", "/Perms"] {
        assert!(has(&pdf, words));
        assert!(!has(&filled, words));
    }
}

pub(crate) fn protected(pdf: &[u8], permissions: Permissions) -> Vec<u8> {
    let mut doc = Document::load_mem(pdf).unwrap();
    let file_id = Object::string_literal("a1b2c3d4e5f6a7b8");
    doc.trailer.set("ID", vec![file_id.clone(), file_id]);
    let version = EncryptionVersion::V2 {
        document: &doc,
        owner_password: "owner",
        user_password: "",
        key_length: 128,
        permissions,
    };
    let state = EncryptionState::try_from(version).unwrap();
    doc.encrypt(&state).unwrap();
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

#[test]
fn a_protected_form_stays_protected_or_is_not_filled_at_all() {
    let (name, tick) = (at(0, "/FT /Tx /T (name)"), at(1, TICK));
    let pdf = form_pdf(&[&name, &tick], &[]);
    let values = [(id(0), text("mine")), (id(1), Value::Tick(true))];
    let may_fill = protected(&pdf, Permissions::FILLABLE);
    let filled = fill(&may_fill, &values).unwrap();
    assert!(Document::load_mem(&filled).unwrap().was_encrypted());
    for (id, value) in &values {
        assert!(holds(&filled, *id, value));
    }
    let may_not = protected(&pdf, Permissions::PRINTABLE);
    assert!(!can_fill(&may_not) && can_fill(&may_fill));
    assert_eq!(fill(&may_not, &values), Err(CantFill));
}

/// macOS would draw it again later on a thread of its own, where it closes the app.
#[test]
fn a_file_with_a_note_that_cannot_be_drawn_is_not_filled() {
    let name = at(0, "/FT /Tx /T (name)");
    let note = "/Subtype /Ink /Rect [0 0 50 50] /InkList 7";
    let pdf = form_pdf(&[&name], &[note]);
    assert!(!can_fill(&pdf));
    assert_eq!(fill(&pdf, &[(id(0), text("x"))]), Err(CantFill));
}

#[test]
fn what_cannot_be_filled_gives_nothing() {
    let short = at(0, "/FT /Tx /T (short) /MaxLen 3");
    let tick = at(1, TICK);
    let list = at(2, "/FT /Ch /T (list) /Opt [(One) (Two)]");
    let pdf = form_pdf(&[&short, &tick, &list], &[]);
    let wrong = [
        (id(0), text("too long")),
        (id(0), Value::Tick(true)),
        (id(1), text("x")),
        (id(2), Value::Choice(2)),
        (id(9), text("x")),
        (BoxId { page: 9, index: 0 }, text("x")),
    ];
    for value in wrong {
        assert_eq!(fill(&pdf, &[value]), Err(CantFill));
    }
    assert_eq!(fill(b"not a PDF", &[]), Err(CantFill));
    assert!(fill(&pdf, &[(id(0), text("abc"))]).is_ok());
}

#[test]
fn a_box_is_where_the_reader_sees_it() {
    let pdf = form_pdf(&[&at(0, "/FT /Tx /T (name)")], &[]);
    let area = boxes(&pdf, 0)[0].area;
    let expected = Area {
        left: 50.0 / 600.0,
        top: 20.0 / 800.0,
        width: 200.0 / 600.0,
        height: 20.0 / 800.0,
    };
    for (is, should) in [
        (area.left, expected.left),
        (area.top, expected.top),
        (area.width, expected.width),
        (area.height, expected.height),
    ] {
        assert!((is - should).abs() < 1e-6);
    }
}
