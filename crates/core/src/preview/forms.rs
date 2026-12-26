//! Filling in a PDF's form boxes, in memory only. The file itself is only read. The bytes that
//! come out are what the preview shows, what is printed and what "Save a filled copy" writes.
//!
//! PDFKit draws a changed box again a moment later on a thread of its own, where an exception
//! would close the app. So a changed document never leaves `fill`: it is turned into bytes at
//! once, which does that drawing here, and those bytes are opened as a new document.

use std::collections::HashSet;

use objc2::rc::Retained;
use objc2_foundation::{NSArray, NSNumber, NSString};
use objc2_pdf_kit::{
    PDFAnnotation, PDFAnnotationKeyFlags, PDFDocument, PDFWidgetCellState, PDFWidgetControlType,
};

use super::macos::{PreviewFile, guarded, notes, pdf_page};
use super::text::{kind_of, to_text};
use super::{BoxId, BoxKind, CantFill, FormBox, Value, tick};

/// More boxes on one page would make every frame slow.
const MAX_BOXES: usize = 1_000;

impl PreviewFile {
    /// The boxes on `page` the user may fill in. Password boxes, signatures, buttons and
    /// read-only boxes are left out, and so is everything in a file that can't be filled in.
    pub fn form_boxes(&self, page: usize) -> Vec<FormBox> {
        let boxes = self.on_page(page, |pdf_page, frame| {
            let boxes = widgets(notes(pdf_page)).into_iter().enumerate();
            let boxes = boxes.filter_map(|(index, widget)| {
                // One by one, so a damaged box doesn't take the others with it.
                let kind = guarded(|| box_kind(&widget))??;
                // SAFETY: a plain read on the thread that owns the document.
                let area = frame.to_area(guarded(|| unsafe { widget.bounds() })?);
                let id = BoxId { page, index };
                area.is_usable().then_some(FormBox { id, area, kind })
            });
            boxes.take(MAX_BOXES).collect::<Vec<_>>()
        });
        let boxes = boxes.unwrap_or_default();
        // Asked last, as it draws every page that has notes.
        if boxes.is_empty() || !self.can_fill() {
            return Vec::new();
        }
        boxes
    }

    /// False if the PDF's own rules forbid it, or if macOS can't draw one of its notes.
    fn can_fill(&self) -> bool {
        // SAFETY: a plain read.
        let allowed = |doc| guarded(|| unsafe { PDFDocument::allowsFormFieldEntry(doc) });
        self.pdf().and_then(allowed) == Some(true) && self.can_draw_notes()
    }
}

/// The PDF `original` with these values in its boxes. A later value wins over an earlier one of
/// the same field, as with the ticks of one question. Nothing comes out unless every value can
/// be read back from the new PDF.
pub fn fill(original: &[u8], values: &[(BoxId, Value)]) -> Result<Vec<u8>, CantFill> {
    let before = PreviewFile::from_pdf(original).map_err(|_| CantFill)?;
    if !before.can_fill() {
        return Err(CantFill);
    }
    let typed = guarded(|| type_in(&before, values)).flatten();
    let filled = tick::finish(&typed.ok_or(CantFill)?, values).ok_or(CantFill)?;
    let after = PreviewFile::from_pdf(&filled).map_err(|_| CantFill)?;
    if same_document(&before, &after) && all_there(&after, values) {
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

fn all_there(file: &PreviewFile, values: &[(BoxId, Value)]) -> bool {
    let mut seen = HashSet::new();
    values.iter().rev().all(|(id, value)| {
        let read = guarded(|| {
            let widget = widget(file, *id)?;
            // SAFETY: a plain read.
            let name = unsafe { widget.fieldName() }.map(|name| to_text(&name));
            Some((name, box_kind(&widget)?))
        });
        let Some((name, kind)) = read.flatten() else {
            return false;
        };
        // An earlier value of the same field was replaced by the later one.
        let is_last = name.is_none_or(|name| seen.insert(name));
        !is_last || value.is_in(&kind)
    })
}

impl Value {
    pub(super) fn is_in(&self, kind: &BoxKind) -> bool {
        match (self, kind) {
            (Value::Text(text), BoxKind::Text { value, .. }) => text == value,
            (Value::Tick(want), BoxKind::Tick { on, .. }) => want == on,
            (Value::Choice(want), BoxKind::Choice { chosen, .. }) => Some(*want) == *chosen,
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

/// `None` for a box the user can't fill in here.
fn box_kind(widget: &PDFAnnotation) -> Option<BoxKind> {
    // SAFETY: plain reads on the thread that owns the document. The kind of field is asked with
    // `msg_send`, as a damaged box has none and the crate's own method panics on that.
    unsafe {
        let field: Option<Retained<NSString>> = objc2::msg_send![widget, widgetFieldType];
        if is_hidden(widget) || widget.isReadOnly() {
            return None;
        }
        let value = || {
            let value = widget.widgetStringValue();
            value.map(|value| to_text(&value)).unwrap_or_default()
        };
        match to_text(&*field?).as_str() {
            "/Tx" if !widget.isPasswordField() => Some(BoxKind::Text {
                value: value(),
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
                let value = value();
                let chosen = options.iter().position(|option| *option == value);
                (!options.is_empty()).then_some(BoxKind::Choice { options, chosen })
            }
            _ => None,
        }
    }
}

/// PDFKit's own `shouldDisplay` says yes for a box that the PDF hides.
fn is_hidden(widget: &PDFAnnotation) -> bool {
    const HIDDEN: isize = 1 << 1;
    const NOT_ON_SCREEN: isize = 1 << 5;
    // SAFETY: a plain read.
    let flags = unsafe { widget.valueForAnnotationKey(PDFAnnotationKeyFlags) };
    let flags = flags
        .as_ref()
        .and_then(|flags| flags.downcast_ref::<NSNumber>());
    flags.is_some_and(|flags| flags.as_isize() & (HIDDEN | NOT_ON_SCREEN) != 0)
}
