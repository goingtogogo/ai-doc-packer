//! A form box has a value and a look, and they can disagree. PDFKit draws the value; other apps
//! show the look. What the user sent and what they saw would then differ, so such a form is left
//! out of the PDF.

use objc2::AnyThread as _;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2_foundation::{NSData, NSString};
use objc2_pdf_kit::{
    PDFAnnotation, PDFDocument, PDFPage, PDFWidgetCellState, PDFWidgetControlType,
};
use pdf_extract::{Dictionary, Document, Object, ObjectId, Stream};

use super::ExportSkip;
use crate::preview::{guarded, is_hidden, notes, string_value, to_text, widgets};

mod same;

const OFF: &[u8] = b"Off";

/// Left, bottom, right and top, in the page's own points. PDFKit leaves some boxes out, so they
/// can only be told apart by their place.
type Place = [f64; 4];

/// What PDFKit draws in a box.
enum Drawn {
    Tick(bool),
    Text(String),
}

/// `pages` are all pages of `pdf`, which is `None` if it could be read by PDFKit only.
pub(super) fn check(pages: &[&PDFPage], pdf: Option<Document>) -> Result<(), ExportSkip> {
    let boxes_of = |page: &&PDFPage| -> Vec<(Place, Drawn)> {
        let boxes = widgets(notes(page));
        boxes.iter().filter_map(|widget| drawn(widget)).collect()
    };
    let drawn: Vec<Vec<(Place, Drawn)>> = pages.iter().map(boxes_of).collect();
    if drawn.iter().all(Vec::is_empty) {
        return Ok(());
    }
    let pdf = pdf.ok_or(ExportSkip::Unchecked)?;
    // The text PDFKit draws in a box, and the look of the same box.
    let mut texts: Vec<(&str, ObjectId)> = Vec::new();
    for (drawn, page) in drawn.iter().zip(pdf.page_iter()) {
        let looks = looks(&pdf, page);
        for (place, drawn) in drawn {
            let here = looks.iter().filter(|(at, _)| is_same_place(at, place));
            for (_, look) in here {
                match (drawn, look) {
                    (Drawn::Tick(drawn), Look::Tick(look)) if drawn != look => {
                        return Err(ExportSkip::UnclearTick);
                    }
                    (Drawn::Text(value), Look::Text(look)) => texts.push((value, *look)),
                    _ => {}
                }
            }
        }
    }
    if texts.is_empty() {
        return Ok(());
    }
    let looks = texts.iter().map(|(_, look)| *look).collect();
    let looks = texts_of(pdf, looks).ok_or(ExportSkip::Unchecked)?;
    let mut pairs = texts.iter().zip(&looks);
    if pairs.all(|((value, _), look)| agree(value, look)) {
        Ok(())
    } else {
        Err(ExportSkip::UnclearText)
    }
}

fn is_same_place(a: &Place, b: &Place) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.1)
}

/// An empty look is normal: other apps then make a new one from the value.
fn agree(value: &str, look: &str) -> bool {
    if value.trim().is_empty() || look.trim().is_empty() {
        return look.trim().is_empty();
    }
    same::is_same_answer(value, look)
}

/// `None` for a hidden or damaged box, and for one that has neither a tick nor a text.
fn drawn(widget: &PDFAnnotation) -> Option<(Place, Drawn)> {
    // SAFETY: plain reads on the thread that owns the document. The kind of field is asked with
    // `msg_send`, as a damaged box has none and the crate's own method panics on that.
    guarded(|| unsafe {
        let field: Option<Retained<NSString>> = msg_send![widget, widgetFieldType];
        if !widget.shouldDisplay() || is_hidden(widget) {
            return None;
        }
        let drawn = match to_text(&*field?).as_str() {
            "/Btn" if widget.widgetControlType() != PDFWidgetControlType::PushButtonControl => {
                Drawn::Tick(widget.buttonWidgetState() == PDFWidgetCellState::OnState)
            }
            // The look of a password is a row of stars.
            "/Tx" if !widget.isPasswordField() => Drawn::Text(string_value(widget)),
            _ => return None,
        };
        let place = widget.bounds();
        let (left, bottom) = (place.origin.x, place.origin.y);
        let (right, top) = (left + place.size.width, bottom + place.size.height);
        Some(([left, bottom, right, top], drawn))
    })
    .flatten()
}

/// What other apps show in a box.
enum Look {
    Tick(bool),
    /// The drawing that holds the text.
    Text(ObjectId),
}

fn looks(pdf: &Document, page: ObjectId) -> Vec<(Place, Look)> {
    let notes = pdf.get_dictionary(page).ok();
    let notes = notes.and_then(|page| entry(pdf, page, b"Annots")?.as_array().ok());
    let notes = notes.into_iter().flatten();
    let notes = notes.filter_map(|note| pdf.dereference(note).ok()?.1.as_dict().ok());
    notes.filter_map(|note| look(pdf, note)).collect()
}

fn look(pdf: &Document, note: &Dictionary) -> Option<(Place, Look)> {
    let normal = entry(pdf, note, b"AP")?.as_dict().ok()?.get(b"N").ok()?;
    let look = match pdf.dereference(normal).ok()? {
        (Some(id), Object::Stream(_)) => Look::Text(id),
        (_, Object::Dictionary(states)) => {
            let state = entry(pdf, note, b"AS")?.as_name().ok()?;
            Look::Tick(state != OFF && states.has(state))
        }
        _ => return None,
    };
    let sides = entry(pdf, note, b"Rect")?.as_array().ok()?.iter();
    let sides = sides.map(|side| Some(f64::from(pdf.dereference(side).ok()?.1.as_float().ok()?)));
    let [x1, y1, x2, y2] = sides.collect::<Option<Vec<f64>>>()?.try_into().ok()?;
    Some(([x1.min(x2), y1.min(y2), x1.max(x2), y1.max(y2)], look))
}

fn entry<'a>(pdf: &'a Document, from: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    Some(pdf.dereference(from.get(key).ok()?).ok()?.1)
}

/// The text of each look. PDFKit reads text from pages only, so each look becomes a page of a
/// new PDF.
fn texts_of(mut pdf: Document, looks: Vec<ObjectId>) -> Option<Vec<String>> {
    // Long answers run out of their box, so the pages are much larger.
    let area: Vec<Object> = [-9000, -9000, 9000, 9000].map(Object::from).to_vec();
    let fonts = form_resources(&pdf);
    let tree = pdf.new_object_id();
    let mut pages = Vec::new();
    for look in &looks {
        let drawing = pdf.get_object_mut(*look).ok()?.as_stream_mut().ok()?;
        drawing.dict.set("BBox", area.clone());
        let mut resources = fonts.clone();
        resources.set(
            "XObject",
            Dictionary::from_iter([("Look", Object::from(*look))]),
        );
        let content = pdf.add_object(Stream::new(Dictionary::new(), b"/Look Do".to_vec()));
        let mut page = Dictionary::new();
        page.set("Type", "Page");
        page.set("Parent", tree);
        page.set("MediaBox", area.clone());
        page.set("Resources", resources);
        page.set("Contents", content);
        pages.push(Object::from(pdf.add_object(page)));
    }
    let mut all = Dictionary::new();
    all.set("Type", "Pages");
    all.set("Count", pages.len() as i64);
    all.set("Kids", pages);
    pdf.set_object(tree, all);
    let mut root = Dictionary::new();
    root.set("Type", "Catalog");
    root.set("Pages", tree);
    let root = pdf.add_object(root);
    pdf.trailer = Dictionary::from_iter([("Root", Object::from(root))]);
    pdf.prune_objects();
    let mut bytes = Vec::new();
    pdf.save_to(&mut bytes).ok()?;
    // SAFETY: plain PDFKit calls; page indexes are below the page count.
    guarded(|| unsafe {
        let data = NSData::with_bytes(&bytes);
        let pages = PDFDocument::initWithData(PDFDocument::alloc(), &data)?;
        let text = |index| Some(to_text(&*pages.pageAtIndex(index)?.string()?));
        let texts = (0..pages.pageCount()).map(|index| text(index).unwrap_or_default());
        let texts: Vec<String> = texts.collect();
        (texts.len() == looks.len()).then_some(texts)
    })
    .flatten()
}

/// The fonts that a look may use without naming them itself.
fn form_resources(pdf: &Document) -> Dictionary {
    let form = pdf.catalog().ok();
    let form = form.and_then(|catalog| entry(pdf, catalog, b"AcroForm")?.as_dict().ok());
    let resources = form.and_then(|form| entry(pdf, form, b"DR")?.as_dict().ok());
    resources.cloned().unwrap_or_default()
}
