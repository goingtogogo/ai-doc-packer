//! The parts of a filled PDF that PDFKit does not write as other apps expect: ticks and the
//! codes of choices. Works on the PDF that PDFKit has just written, so it is always a sound one.

use pdf_extract::{Dictionary, Document, Object, ObjectId, Stream};

use super::{BoxId, Value};

const OFF: &[u8] = b"Off";
/// Fields are rarely nested more than twice; a damaged file could go round in a circle.
const MAX_DEPTH: usize = 10;

/// `None` if a box isn't where it should be or has no such state.
pub(super) fn finish(pdf: &[u8], values: &[(BoxId, Value)]) -> Option<Vec<u8>> {
    let mut doc = Document::load_mem(pdf).ok()?;
    let protection = doc.encryption_state.clone();
    for (id, value) in values {
        match value {
            Value::Text(_) => {}
            Value::Tick(on) => set_tick(&mut doc, *id, *on)?,
            Value::Choice(chosen) => set_choice(&mut doc, *id, *chosen)?,
        }
    }
    forget_old_data(&mut doc)?;
    if let Some(protection) = protection {
        doc.encrypt(&protection).ok()?;
    }
    let mut filled = Vec::new();
    doc.save_to(&mut filled).ok()?;
    Some(filled)
}

/// A second copy of the form (XFA) still holds the old values, and some apps show that one.
/// Permissions given to the original file by a signature don't hold for a changed copy.
fn forget_old_data(doc: &mut Document) -> Option<()> {
    let form = doc.catalog().ok()?.get(b"AcroForm").ok().cloned();
    if let Some(Object::Reference(form)) = form {
        doc.get_dictionary_mut(form).ok()?.remove(b"XFA");
    }
    let catalog = doc.catalog_mut().ok()?;
    if let Ok(form) = catalog.get_mut(b"AcroForm").and_then(Object::as_dict_mut) {
        form.remove(b"XFA");
    }
    catalog.remove(b"Perms");
    Some(())
}

fn set_tick(doc: &mut Document, id: BoxId, on: bool) -> Option<()> {
    let widget = widget(doc, id)?;
    let field = field_of(doc, widget)?;
    let name = match on_state(doc, widget) {
        Some(name) => name,
        None => add_tick_drawing(doc, widget)?,
    };
    let value = if on { name } else { OFF.to_vec() };
    // The other boxes of the same question: those with the same name follow, the rest go off.
    for widget in boxes_of(doc, field) {
        let state = match on_state(doc, widget) {
            Some(name) if name == value => name,
            _ => OFF.to_vec(),
        };
        let widget = doc.get_dictionary_mut(widget).ok()?;
        widget.set("AS", Object::Name(state));
        widget.remove(b"V");
    }
    let field = doc.get_dictionary_mut(field).ok()?;
    field.set("V", Object::Name(value));
    Some(())
}

/// A choice can have a code (`uk`) besides the words the user sees (`United Kingdom`). The code
/// is what belongs in the file.
fn set_choice(doc: &mut Document, id: BoxId, chosen: usize) -> Option<()> {
    let widget = widget(doc, id)?;
    let field = field_of(doc, widget)?;
    let options = [widget, field].into_iter().find_map(|id| {
        let options = doc.get_dictionary(id).ok()?.get(b"Opt").ok()?;
        doc.dereference(options).ok()?.1.as_array().ok()
    });
    let (_, option) = doc.dereference(options?.get(chosen)?).ok()?;
    let code = match option {
        Object::Array(code_and_words) => doc.dereference(code_and_words.first()?).ok()?.1,
        code => code,
    };
    let code = code.clone();
    for id in [widget, field] {
        let dictionary = doc.get_dictionary_mut(id).ok()?;
        dictionary.remove(b"V");
        dictionary.remove(b"I"); // the number of the old choice
    }
    let field = doc.get_dictionary_mut(field).ok()?;
    field.set("V", code);
    Some(())
}

/// The same box PDFKit calls `id`: the page's form boxes, in the order they have in the file.
fn widget(doc: &Document, id: BoxId) -> Option<ObjectId> {
    let page = *doc.get_pages().values().nth(id.page)?;
    let notes = doc.get_dictionary(page).ok()?.get(b"Annots").ok()?;
    let notes = doc.dereference(notes).ok()?.1.as_array().ok()?;
    let ids = notes.iter().filter_map(|note| note.as_reference().ok());
    let is_widget = |id: &ObjectId| {
        let kind = doc
            .get_dictionary(*id)
            .and_then(|note| note.get(b"Subtype"));
        kind.and_then(Object::as_name)
            .is_ok_and(|kind| kind == b"Widget")
    };
    ids.filter(is_widget).nth(id.index)
}

/// Where the value is kept: the box itself, or its parent if several boxes share one value.
fn field_of(doc: &Document, widget: ObjectId) -> Option<ObjectId> {
    let mut id = widget;
    for _ in 0..MAX_DEPTH {
        let dictionary = doc.get_dictionary(id).ok()?;
        match dictionary.get(b"Parent").and_then(Object::as_reference) {
            Ok(parent) if !dictionary.has(b"T") => id = parent,
            _ => return Some(id),
        }
    }
    None
}

fn boxes_of(doc: &Document, field: ObjectId) -> Vec<ObjectId> {
    let kids = doc
        .get_dictionary(field)
        .and_then(|field| field.get(b"Kids"));
    let kids = kids.and_then(|kids| doc.dereference(kids));
    match kids.and_then(|(_, kids)| kids.as_array()) {
        Ok(kids) => kids
            .iter()
            .filter_map(|kid| kid.as_reference().ok())
            .collect(),
        Err(_) => vec![field],
    }
}

/// The name a box uses for "ticked". Each form picks its own, such as `Yes` or `Ja`.
fn on_state(doc: &Document, widget: ObjectId) -> Option<Vec<u8>> {
    let drawings = doc.get_dictionary(widget).ok()?.get(b"AP").ok()?;
    let drawings = doc.dereference(drawings).ok()?.1.as_dict().ok()?;
    let normal = doc.dereference(drawings.get(b"N").ok()?).ok()?.1;
    let Object::Dictionary(states) = normal else {
        return None;
    };
    let mut names = states.iter().map(|(name, _)| name);
    names.find(|name| *name != OFF).cloned()
}

/// Some boxes come without a drawing for "ticked", and other apps would then show nothing.
fn add_tick_drawing(doc: &mut Document, widget: ObjectId) -> Option<Vec<u8>> {
    let sides = doc.get_dictionary(widget).ok()?.get(b"Rect").ok()?;
    let sides = doc.dereference(sides).ok()?.1.as_array().ok()?;
    let sides: Vec<f32> = sides
        .iter()
        .filter_map(|side| side.as_float().ok())
        .collect();
    let [left, bottom, right, top] = sides[..] else {
        return None;
    };
    let (width, height) = ((right - left).abs(), (top - bottom).abs());
    let mark = [(0.2, 0.5), (0.4, 0.25), (0.8, 0.8)].map(|(x, y)| (x * width, y * height));
    let [(ax, ay), (bx, by), (cx, cy)] = mark;
    let tick = format!("q 1.5 w {ax} {ay} m {bx} {by} l {cx} {cy} l S Q");
    let mut drawing = |content: String| {
        let mut entries = Dictionary::new();
        entries.set("Type", "XObject");
        entries.set("Subtype", "Form");
        entries.set(
            "BBox",
            vec![0.into(), 0.into(), width.into(), height.into()],
        );
        entries.set("Resources", Dictionary::new());
        doc.add_object(Stream::new(entries, content.into_bytes()))
    };
    let (on, off) = (drawing(tick), drawing("q Q".to_string()));
    let mut states = Dictionary::new();
    states.set("Yes", on);
    states.set(OFF, off);
    let mut drawings = Dictionary::new();
    drawings.set("N", states);
    doc.get_dictionary_mut(widget).ok()?.set("AP", drawings);
    Some(b"Yes".to_vec())
}
