//! Filling in a PDF's form boxes, in memory only. The file itself is only read. The bytes that
//! come out are what the preview shows, what is printed and what "Save a filled copy" writes.
//!
//! PDFKit draws a changed box again a moment later on a thread of its own, where an exception
//! would close the app. So a changed document never leaves `fill`: it is turned into bytes at
//! once, which does that drawing here, and those bytes are opened as a new document.

use std::collections::HashMap;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSArray, NSNumber, NSString};
use objc2_pdf_kit::{
    PDFAnnotation, PDFAnnotationKeyFlags, PDFDocument, PDFPage, PDFWidgetCellState,
    PDFWidgetControlType,
};

use super::macos::{PreviewFile, guarded, notes, pdf_page};
use super::text::{kind_of, to_text};
use super::{BoxId, BoxKind, CantFill, FormBox, Value, tick};

/// More boxes on one page would make every frame slow.
const MAX_BOXES: usize = 1_000;
/// In points. macOS makes letters that don't fit smaller step by step, for ever if they are huge.
const MAX_LETTERS: f64 = 1_000.0;

impl PreviewFile {
    /// The boxes on `page` the user may fill in, if the file [can be](Self::can_fill). Password
    /// boxes, signatures, buttons and read-only boxes are left out.
    pub fn form_boxes(&self, page: usize) -> Vec<FormBox> {
        let boxes = self.on_page(page, |pdf_page, frame| {
            let boxes = widgets(notes(pdf_page)).into_iter().enumerate();
            let boxes = boxes.filter_map(|(index, widget)| {
                // One by one, so a damaged box doesn't take the others with it.
                let kind = guarded(|| box_kind(&widget))??;
                let id = BoxId { page, index };
                let field = guarded(|| field_name(&widget, id))?;
                // SAFETY: a plain read on the thread that owns the document.
                let area = frame.to_area(guarded(|| unsafe { widget.bounds() })?);
                area.is_usable().then_some(FormBox {
                    id,
                    field,
                    area,
                    kind,
                })
            });
            boxes.take(MAX_BOXES).collect::<Vec<_>>()
        });
        boxes.unwrap_or_default()
    }

    /// False if the PDF's own rules forbid it, or if macOS can't draw one of its notes. Takes a
    /// while in a long file, as it draws every page that has notes.
    pub fn can_fill(&self) -> bool {
        // SAFETY: a plain read.
        let allowed = |doc| guarded(|| unsafe { PDFDocument::allowsFormFieldEntry(doc) });
        self.pdf().and_then(allowed) == Some(true) && self.can_draw_notes()
    }
}

/// False if someone has signed the PDF: a changed copy would break the signature.
pub fn may_change(original: &[u8]) -> bool {
    tick::may_change(original)
}

/// The PDF `original` with these values in its boxes. A later value wins over an earlier one of
/// the same field, as with the ticks of one question. Nothing comes out unless every value can
/// be read back from the new PDF and all other boxes are as they were.
pub fn fill(original: &[u8], values: &[(BoxId, Value)]) -> Result<Vec<u8>, CantFill> {
    let before = PreviewFile::from_pdf(original).map_err(|_| CantFill)?;
    if !before.can_fill() || !may_change(original) {
        return Err(CantFill);
    }
    let typed = guarded(|| type_in(&before, values)).flatten();
    let filled = tick::finish(&typed.ok_or(CantFill)?, values).ok_or(CantFill)?;
    let after = PreviewFile::from_pdf(&filled).map_err(|_| CantFill)?;
    if same_document(&before, &after) && only_these_changed(&before, &after, values) {
        Ok(filled)
    } else {
        Err(CantFill)
    }
}

/// Lets PDFKit write and draw the texts and choices. `tick` does the rest, as PDFKit saves a
/// ticked box so that it reads as not ticked later.
fn type_in(file: &PreviewFile, values: &[(BoxId, Value)]) -> Option<Vec<u8>> {
    let doc = file.pdf()?;
    for (id, value) in values {
        let widget = widget(file, *id)?;
        let text = match (value, box_kind(&widget)?) {
            (Value::Text(text), BoxKind::Text { .. }) => text.clone(),
            (Value::Choice(chosen), BoxKind::Choice { options, .. }) => {
                options.get(*chosen)?.clone()
            }
            (Value::Tick(_), BoxKind::Tick { .. }) => continue,
            _ => return None,
        };
        // SAFETY: a plain PDFKit call on the thread that owns the document.
        unsafe { widget.setWidgetStringValue(Some(&NSString::from_str(&text))) };
    }
    // SAFETY: as above. This also draws the changed boxes, here and not later.
    Some(unsafe { doc.dataRepresentation() }?.to_vec())
}

fn same_document(before: &PreviewFile, after: &PreviewFile) -> bool {
    let facts = |file: &PreviewFile| {
        let doc = file.pdf()?;
        // SAFETY: plain reads.
        guarded(|| unsafe { (doc.pageCount(), doc.isEncrypted(), doc.allowsPrinting()) })
    };
    let facts_before = facts(before);
    facts_before.is_some() && facts_before == facts(after)
}

/// What a box holds, also one the user can't fill in.
#[derive(PartialEq)]
struct Reading {
    /// The full name of its field, or its place if it has none. Boxes of one field share a value.
    field: String,
    text: String,
    is_on: bool,
    /// What the box calls "ticked".
    on_name: String,
    /// An answer that goes on together with others of its name, or a tick box.
    goes_with_others: bool,
}

/// `None` for a damaged box.
fn read(widget: &PDFAnnotation, id: BoxId) -> Option<Reading> {
    // SAFETY: plain reads on the thread that owns the document.
    guarded(|| unsafe {
        let is_answer = widget.widgetControlType() == PDFWidgetControlType::RadioButtonControl;
        Reading {
            field: field_name(widget, id),
            text: string_value(widget),
            is_on: widget.buttonWidgetState() == PDFWidgetCellState::OnState,
            on_name: to_text(&widget.buttonWidgetStateString()),
            goes_with_others: !is_answer || widget.radiosInUnison(),
        }
    })
}

/// Every form box of the document.
fn read_all(file: &PreviewFile) -> Option<HashMap<BoxId, Option<Reading>>> {
    let doc = file.pdf()?;
    // SAFETY: a plain read.
    let pages = guarded(|| unsafe { doc.pageCount() })?;
    let mut readings = HashMap::new();
    for page in 0..pages {
        let boxes = pdf_page(doc, page).map(|page| widgets(notes(&page)));
        for (index, widget) in boxes.unwrap_or_default().iter().enumerate() {
            let id = BoxId { page, index };
            readings.insert(id, read(widget, id));
        }
    }
    Some(readings)
}

/// Each field has the last value given to it, and every other box is as it was. Without this a
/// form could be saved with both Yes and No ticked.
pub(super) fn only_these_changed(
    before: &PreviewFile,
    after: &PreviewFile,
    values: &[(BoxId, Value)],
) -> bool {
    let (Some(old), Some(new)) = (read_all(before), read_all(after)) else {
        return false;
    };
    // The last value given to each field, and the box it was given in.
    let mut filled = HashMap::new();
    for (id, value) in values {
        let Some(Some(reading)) = new.get(id) else {
            return false;
        };
        filled.insert(reading.field.as_str(), (*id, value));
    }
    let holds_its_value = |(id, value): &(BoxId, &Value)| {
        let kind = widget(after, *id).and_then(|widget| guarded(|| box_kind(&widget))?);
        kind.is_some_and(|kind| value.is_in(&kind))
    };
    if old.len() != new.len() || !filled.values().all(holds_its_value) {
        return false;
    }
    new.iter().all(|(id, reading)| {
        let field = reading.as_ref().map(|reading| reading.field.as_str());
        let filled = field.and_then(|field| filled.get(field));
        let (Some(reading), Some((filled_id, value))) = (reading, filled) else {
            return old.get(id) == Some(reading);
        };
        let Some(Some(clicked)) = new.get(filled_id) else {
            return false;
        };
        match value {
            Value::Text(_) | Value::Choice(_) => reading.text == clicked.text,
            Value::Tick(on) => {
                let follows = reading.goes_with_others && reading.on_name == clicked.on_name;
                !reading.is_on || (*on && (id == filled_id || follows))
            }
        }
    })
}

impl Value {
    pub(super) fn is_in(&self, kind: &BoxKind) -> bool {
        match (self, kind) {
            (Value::Text(text), BoxKind::Text { value, .. }) => text == value,
            (Value::Tick(want), BoxKind::Tick { on, .. }) => want == on,
            // By their words, as a list may have the same ones twice.
            (Value::Choice(want), BoxKind::Choice { options, chosen }) => {
                chosen.is_some_and(|chosen| options.get(*want) == options.get(chosen))
            }
            _ => false,
        }
    }
}

fn widget(file: &PreviewFile, id: BoxId) -> Option<Retained<PDFAnnotation>> {
    let page = pdf_page(file.pdf()?, id.page)?;
    widgets(notes(&page)).into_iter().nth(id.index)
}

/// A page's form boxes of any kind, in the order they have in the file.
fn widgets(notes: Option<Retained<NSArray<PDFAnnotation>>>) -> Vec<Retained<PDFAnnotation>> {
    let notes = notes.iter().flat_map(|notes| notes.iter());
    let is_widget = |note: &Retained<PDFAnnotation>| {
        guarded(|| kind_of(note)).flatten().as_deref() == Some("/Widget")
    };
    notes.filter(is_widget).collect()
}

/// True if a tick box on these pages, which are all of `pdf`, looks ticked in other apps and not
/// in PDFKit, or the other way round. `None` if the PDF can't be read well enough to tell.
pub(crate) fn has_unclear_tick(pages: &[&PDFPage], pdf: &[u8]) -> Option<bool> {
    let ticks = pages.iter().map(|page| {
        let boxes = widgets(notes(page));
        boxes.iter().filter_map(|widget| tick(widget)).collect()
    });
    let ticks: Vec<Vec<([f64; 4], bool)>> = ticks.collect();
    if ticks.iter().all(Vec::is_empty) {
        return Some(false);
    }
    let looks = tick::looks(pdf)?;
    let mut pages = ticks.iter().zip(&looks);
    Some(pages.any(|(ticks, looks)| {
        ticks.iter().any(|(sides, on)| {
            let mut here = looks.iter().filter(|look| look.is_at(*sides));
            here.any(|look| look.on != *on)
        })
    }))
}

/// The place of a tick box and if it is ticked. `None` for a hidden or damaged one, and for any
/// other box.
fn tick(widget: &PDFAnnotation) -> Option<([f64; 4], bool)> {
    // SAFETY: as in `box_kind`.
    guarded(|| unsafe {
        let field: Option<Retained<NSString>> = objc2::msg_send![widget, widgetFieldType];
        let can_be_ticked = to_text(&*field?) == "/Btn"
            && widget.widgetControlType() != PDFWidgetControlType::PushButtonControl;
        if !can_be_ticked || !widget.shouldDisplay() || is_hidden(widget) {
            return None;
        }
        let place = widget.bounds();
        let (left, bottom) = (place.origin.x, place.origin.y);
        let sides = [
            left,
            bottom,
            left + place.size.width,
            bottom + place.size.height,
        ];
        Some((
            sides,
            widget.buttonWidgetState() == PDFWidgetCellState::OnState,
        ))
    })
    .flatten()
}

/// True for a list to choose from. False for any other note.
pub(crate) fn is_choice(note: &PDFAnnotation) -> bool {
    // SAFETY: as in `box_kind`.
    let field: Option<Retained<NSString>> = unsafe { objc2::msg_send![note, widgetFieldType] };
    field.is_some_and(|field| to_text(&field) == "/Ch")
}

/// Raises for a damaged box, so only called in [`guarded`].
fn string_value(widget: &PDFAnnotation) -> String {
    // SAFETY: a plain read on the thread that owns the document.
    let value = unsafe { widget.widgetStringValue() };
    value.map(|value| to_text(&value)).unwrap_or_default()
}

/// As [`string_value`], raises for a damaged box.
fn field_name(widget: &PDFAnnotation, id: BoxId) -> String {
    // SAFETY: as above.
    let name = unsafe { widget.fieldName() };
    let own_place = || format!("\0{}/{}", id.page, id.index);
    name.map_or_else(own_place, |name| to_text(&name))
}

/// `None` for a box the user can't fill in here.
fn box_kind(widget: &PDFAnnotation) -> Option<BoxKind> {
    // SAFETY: plain reads on the thread that owns the document. The kind of field is asked with
    // `msg_send`, as a damaged box has none and the crate's own method panics on that.
    unsafe {
        let field: Option<Retained<NSString>> = objc2::msg_send![widget, widgetFieldType];
        if is_hidden(widget) || widget.isReadOnly() {
            return None;
        }
        let font: Option<Retained<AnyObject>> = objc2::msg_send![widget, font];
        let letters: f64 = font.map_or(0.0, |font| objc2::msg_send![&*font, pointSize]);
        if letters > MAX_LETTERS {
            return None;
        }
        match to_text(&*field?).as_str() {
            "/Tx" if !widget.isPasswordField() => Some(BoxKind::Text {
                value: string_value(widget),
                many_lines: widget.isMultiline(),
                max_length: usize::try_from(widget.maximumLength())
                    .ok()
                    .filter(|length| *length > 0),
            }),
            "/Btn" if widget.widgetControlType() != PDFWidgetControlType::PushButtonControl => {
                let is_radio =
                    widget.widgetControlType() == PDFWidgetControlType::RadioButtonControl;
                Some(BoxKind::Tick {
                    on: widget.buttonWidgetState() == PDFWidgetCellState::OnState,
                    can_untick: !is_radio || widget.allowsToggleToOff(),
                })
            }
            "/Ch" => {
                let options = widget.choices()?;
                let options: Vec<String> = options.iter().map(|option| to_text(&option)).collect();
                let value = string_value(widget);
                let chosen = options.iter().position(|option| *option == value);
                (!options.is_empty()).then_some(BoxKind::Choice { options, chosen })
            }
            _ => None,
        }
    }
}

/// PDFKit's own `shouldDisplay` says yes for a box that the PDF hides.
pub(crate) fn is_hidden(widget: &PDFAnnotation) -> bool {
    const HIDDEN: isize = 1 << 1;
    const NOT_ON_SCREEN: isize = 1 << 5;
    // SAFETY: a plain read.
    let flags = unsafe { widget.valueForAnnotationKey(PDFAnnotationKeyFlags) };
    let flags = flags
        .as_ref()
        .and_then(|flags| flags.downcast_ref::<NSNumber>());
    flags.is_some_and(|flags| flags.as_isize() & (HIDDEN | NOT_ON_SCREEN) != 0)
}
