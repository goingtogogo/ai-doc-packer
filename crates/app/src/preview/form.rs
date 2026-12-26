//! What the user filled in, in memory only: their values, the filled PDF made from them and
//! the boxes on the pages. Needs no window.

use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use doc_packer_core::preview::{
    BoxId, BoxKind, CantFill, FormBox, PreviewFile, Value, fill, read_pdf,
};

use super::cache::FileVersion;
use super::drawer::Job;
use crate::user_actions::PdfBytes;

/// Everything the user filled in, the newest last.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Values(Vec<(BoxId, Value)>);

impl Values {
    pub fn list(&self) -> &[(BoxId, Value)] {
        &self.0
    }

    fn of(&self, id: BoxId) -> Option<&Value> {
        let found = self.0.iter().find(|(have, _)| *have == id);
        found.map(|(_, value)| value)
    }

    fn with(&self, id: BoxId, value: Value) -> Values {
        let mut values = self.clone();
        values.0.retain(|(have, _)| *have != id);
        values.0.push((id, value));
        values
    }
}

/// The PDF with these values in it: what is drawn, printed and saved.
#[derive(Clone)]
pub struct Filled {
    pub values: Arc<Values>,
    pub pdf: PdfBytes,
}

/// The same values in the same file always give the same PDF.
impl PartialEq for Filled {
    fn eq(&self, other: &Filled) -> bool {
        self.values == other.values
    }
}

impl Eq for Filled {}

// What the user typed must never end up in a log.
impl fmt::Debug for Values {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Values")
    }
}

impl fmt::Debug for Filled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Filled")
    }
}

/// All it takes to make the filled PDF, on any thread.
#[derive(Debug, Clone, PartialEq)]
pub struct ToFill {
    pub file: Arc<FileVersion>,
    original: PdfBytes,
    pub values: Arc<Values>,
    /// The last one made, which may have fewer values.
    last: Option<Filled>,
}

/// The filled PDF with every value that can go in.
#[derive(Debug, Clone, PartialEq)]
pub struct Made {
    /// `None` if there is no such value.
    pub filled: Option<Filled>,
    /// The boxes whose new value can't go in.
    pub refused: Vec<BoxId>,
}

impl ToFill {
    /// Slow for a long file, so never on the main thread.
    pub fn make(&self) -> Made {
        if let Some(filled) = self.put_in(self.values.clone()) {
            return Made {
                filled: Some(filled),
                refused: Vec::new(),
            };
        }
        // One of the new values can't go in. One at a time shows which, so the others stay.
        let mut filled = self.last.clone();
        let mut refused = Vec::new();
        for (id, value) in self.values.list() {
            let values = filled.as_ref().map(|filled| &*filled.values);
            if values.and_then(|values| values.of(*id)) == Some(value) {
                continue;
            }
            let values = values.cloned().unwrap_or_default().with(*id, value.clone());
            if let Some(more) = self.put_in(Arc::new(values)) {
                filled = Some(more);
            } else if !self.is_there_already(filled.as_ref(), *id, value) {
                refused.push(*id);
            }
        }
        Made { filled, refused }
    }

    pub fn is_text(&self, id: BoxId) -> bool {
        matches!(self.values.of(id), Some(Value::Text(_)))
    }

    fn put_in(&self, values: Arc<Values>) -> Option<Filled> {
        if let Some(last) = &self.last
            && last.values == values
        {
            return Some(last.clone());
        }
        let pdf = fill(&self.original.0, values.list()).ok()?;
        Some(Filled {
            values,
            pdf: PdfBytes(Arc::new(pdf)),
        })
    }

    /// The user put back the text that was there, in a box macOS can't write to.
    fn is_there_already(&self, filled: Option<&Filled>, id: BoxId, value: &Value) -> bool {
        let pdf = filled.map_or(&self.original, |filled| &filled.pdf);
        let Ok(opened) = PreviewFile::from_pdf(&pdf.0) else {
            return false;
        };
        let boxes = opened.form_boxes(id.page);
        let form_box = boxes.iter().find(|form_box| form_box.id == id);
        matches!(
            (form_box.map(|form_box| &form_box.kind), value),
            (Some(BoxKind::Text { value: there, .. }), Value::Text(text)) if there == text
        )
    }
}

/// The version of a form that the user's unsaved values belong to. Nothing about it is read
/// from the disk, where the file may have changed.
#[derive(Clone)]
pub struct InMemory {
    pub file: Arc<FileVersion>,
    pub pdf: PdfBytes,
}

/// The bytes of this version of the file; `None` if it was edited or can't be read.
pub fn read_original(file: &FileVersion) -> Option<PdfBytes> {
    let pdf = read_pdf(&file.path).ok()?;
    // Looked up last, so an edit while it was being read is noticed.
    let same = FileVersion::look_up(&file.path).as_deref() == Some(file);
    same.then(|| PdfBytes(Arc::new(pdf)))
}

/// A box and what the user put in it since the page was read or drawn.
pub struct BoxNow<'a> {
    pub form_box: &'a FormBox,
    pub newer: Option<Value>,
    /// The picture of the page still has an older value.
    pub covers_page: bool,
    /// Its text can't go into the PDF.
    pub refused: bool,
}

#[derive(Default)]
pub struct Form {
    /// The file as it was when its boxes were read, so an edit on disk can't take what the user
    /// fills in. They can start once it is there.
    original: Option<PdfBytes>,
    /// The text box the user is in. Its text goes into the PDF when they leave it.
    typing_in: Option<BoxId>,
    /// `None` until the user fills in something.
    values: Option<Arc<Values>>,
    /// Texts that can't go into the PDF. They stay in their boxes until the user changes them.
    refused: Values,
    /// The last values that went into the PDF; the newest ones may still be on their way.
    filled: Option<Filled>,
    /// The ones the pages on screen are drawn with. They stay until the new pages are ready.
    on_screen: Option<Filled>,
    /// The ones in the copy the user saved last.
    saved: Option<Arc<Values>>,
    /// `None` until a page with boxes was read.
    can_fill: Option<bool>,
    /// Each page's boxes, and the values they were read with.
    boxes: HashMap<usize, (Option<Filled>, Vec<FormBox>)>,
    /// The field of each box in `boxes`.
    fields: HashMap<BoxId, String>,
}

impl Form {
    pub fn type_in(&mut self, id: Option<BoxId>) {
        self.typing_in = id;
    }

    pub fn typing_in(&self) -> Option<BoxId> {
        self.typing_in
    }

    pub fn fill_in(&mut self, id: BoxId, value: Value) {
        let field = self.fields.get(&id);
        let fields = &self.fields;
        // Another box of the same field shows this value now.
        self.refused
            .0
            .retain(|(other, _)| *other != id && fields.get(other) != field);
        let values = self.values.as_deref().cloned().unwrap_or_default();
        self.values = Some(Arc::new(values.with(id, value)));
    }

    pub fn is_unsaved(&self) -> bool {
        self.has_refused_text() || (self.values.is_some() && self.values != self.saved)
    }

    /// A text on screen is not in the PDF, so a saved copy would lack it.
    pub fn has_refused_text(&self) -> bool {
        !self.refused.0.is_empty()
    }

    pub fn saved(&mut self, values: Arc<Values>) {
        self.saved = Some(values);
    }

    /// What to draw: the original, or the last filled PDF.
    pub fn filled(&self) -> Option<&Filled> {
        self.filled.as_ref()
    }

    pub fn on_screen(&self) -> Option<&Filled> {
        self.on_screen.as_ref()
    }

    /// Every page on screen is drawn with the last filled PDF; true if that is news.
    pub fn put_on_screen(&mut self) -> bool {
        let is_news = self.on_screen != self.filled;
        self.on_screen = self.filled.clone();
        is_news
    }

    /// The last filled PDF holds everything the user filled in.
    fn is_ready(&self) -> bool {
        self.values.as_ref() == self.filled.as_ref().map(|filled| &filled.values)
    }

    /// `Err` if the PDF is signed.
    pub fn take_original(&mut self, original: Result<PdfBytes, CantFill>) {
        match original {
            Ok(original) => drop(self.original.get_or_insert(original)),
            Err(CantFill) => self.can_fill = Some(false),
        }
    }

    /// Takes the PDF made from these values. A text that can't go in stays in its box; a tick or
    /// a choice goes back, and then this is `Some(true)`. `None` if the user has filled in more
    /// since, as the next PDF has it all.
    pub fn take_made(&mut self, values: &Arc<Values>, made: Made) -> Option<bool> {
        if self.values.as_ref() != Some(values) {
            return None;
        }
        let mut went_back = false;
        for id in made.refused {
            match values.of(id) {
                Some(text @ Value::Text(_)) => {
                    self.refused = self.refused.with(id, text.clone());
                }
                _ => went_back = true,
            }
        }
        self.values = made.filled.as_ref().map(|filled| filled.values.clone());
        self.filled = made.filled;
        Some(went_back)
    }

    pub fn take_boxes(
        &mut self,
        page: usize,
        filled: Option<Filled>,
        boxes: Result<Vec<FormBox>, CantFill>,
    ) {
        match boxes {
            Ok(boxes) => {
                if !boxes.is_empty() {
                    self.can_fill = Some(true);
                }
                let fields = boxes.iter().map(|it| (it.id, it.field.clone()));
                self.fields.extend(fields);
                self.boxes.insert(page, (filled, boxes));
            }
            Err(CantFill) => self.can_fill = Some(false),
        }
    }

    /// What print and "Save a filled copy" need, if the user filled in anything.
    pub fn to_fill(&self, file: &Arc<FileVersion>) -> Option<ToFill> {
        Some(ToFill {
            file: file.clone(),
            original: self.original.clone()?,
            values: self.values.clone()?,
            last: self.filled.clone(),
        })
    }

    pub fn in_memory(&self, file: &Arc<FileVersion>) -> Option<InMemory> {
        let pdf = self.original.clone().filter(|_| self.is_unsaved())?;
        let file = file.clone();
        Some(InMemory { file, pdf })
    }

    /// Reading the original of a form, so the user can start.
    pub fn original_job(&self, file: &Arc<FileVersion>) -> Option<Job> {
        let is_form = self.can_fill == Some(true) && self.original.is_none();
        is_form.then(|| Job::ReadOriginal(file.clone()))
    }

    /// Putting in what the user filled in, once they left the text box.
    pub fn fill_job(&self, file: &Arc<FileVersion>) -> Option<Job> {
        if self.typing_in.is_some() || self.is_ready() {
            return None;
        }
        self.to_fill(file).map(Job::Fill)
    }

    /// The boxes of these pages that are not known yet, or were read with older values.
    pub fn box_jobs(&self, file: &Arc<FileVersion>, pages: Range<usize>) -> Vec<Job> {
        if self.can_fill == Some(false) {
            return Vec::new();
        }
        let is_known = |page: &usize| {
            let known = self.boxes.get(page);
            known.is_some_and(|(filled, _)| *filled == self.filled)
        };
        let job = |page| Job::Boxes {
            file: file.clone(),
            filled: self.filled.clone(),
            page,
            can_fill: self.can_fill,
        };
        pages.filter(|page| !is_known(page)).map(job).collect()
    }

    /// The boxes of the other pages of a form, so Tab knows the next one.
    pub fn other_box_jobs(&self, file: &Arc<FileVersion>, pages: usize) -> Vec<Job> {
        if self.can_fill != Some(true) {
            return Vec::new();
        }
        let is_new = |page: &usize| !self.boxes.contains_key(page);
        let jobs = (0..pages).filter(is_new);
        jobs.flat_map(|page| self.box_jobs(file, page..page + 1))
            .collect()
    }

    /// The boxes of a page, each with what the user put in it since it was read. None before the
    /// original is there.
    pub fn boxes(&self, page: usize) -> Vec<BoxNow<'_>> {
        let ready = self.original.is_some() && self.can_fill == Some(true);
        let Some((read_with, boxes)) = self.boxes.get(&page).filter(|_| ready) else {
            return Vec::new();
        };
        let newest = self.newest(self.values.as_deref());
        let read = self.newest(read_with.as_ref().map(|filled| &*filled.values));
        let drawn = self.newest(self.on_screen.as_ref().map(|filled| &*filled.values));
        let now = |form_box: &'_ FormBox| {
            let field = form_box.field.as_str();
            let refused = self.refused.of(form_box.id);
            let newest = newest.get(field);
            let newer = newest.filter(|newest| read.get(field) != Some(newest));
            let newer = newer.map(|(id, value)| match value {
                // The user picked or cleared another answer of the question.
                Value::Tick(_) if *id != form_box.id => Value::Tick(false),
                value => value.clone(),
            });
            let changed = newest.is_some() && drawn.get(field) != newest;
            (refused.cloned().or(newer), changed || refused.is_some())
        };
        let boxes = boxes.iter().map(|form_box| {
            let (newer, covers_page) = now(form_box);
            BoxNow {
                form_box,
                newer,
                covers_page,
                refused: self.refused.of(form_box.id).is_some(),
            }
        });
        boxes.collect()
    }

    /// The newest value of each field and the box it was put in. It decides what all boxes of
    /// the field hold.
    fn newest<'a>(&'a self, values: Option<&'a Values>) -> HashMap<&'a str, &'a (BoxId, Value)> {
        let entries = values.into_iter().flat_map(Values::list);
        let with_field = |entry: &'a (BoxId, Value)| Some((self.fields.get(&entry.0)?, entry));
        let entries = entries.filter_map(with_field);
        entries
            .map(|(field, entry)| (field.as_str(), entry))
            .collect()
    }

    /// The pages on screen have everything the user filled in.
    #[cfg(test)]
    pub fn is_shown(&self) -> bool {
        self.is_ready() && self.on_screen == self.filled
    }

    pub fn find(&self, id: BoxId) -> Option<BoxNow<'_>> {
        let boxes = self.boxes(id.page).into_iter();
        boxes.into_iter().find(|now| now.form_box.id == id)
    }

    /// The next text box after this one, or the one before.
    pub fn text_box_beside(&self, id: BoxId, next: bool) -> Option<BoxId> {
        let mut texts: Vec<BoxId> = self
            .boxes
            .values()
            .flat_map(|(_, boxes)| boxes)
            .filter(|form_box| matches!(form_box.kind, BoxKind::Text { .. }))
            .map(|form_box| form_box.id)
            .collect();
        texts.sort_by_key(|id| (id.page, id.index));
        let at = texts.iter().position(|text| *text == id)?;
        let beside = if next { at + 1 } else { at.checked_sub(1)? };
        texts.get(beside).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use doc_packer_core::preview::{Area, BoxKind};

    fn id(index: usize) -> BoxId {
        BoxId { page: 0, index }
    }

    fn tick_box(index: usize) -> FormBox {
        FormBox {
            id: id(index),
            area: Area {
                left: 0.0,
                top: 0.0,
                width: 0.1,
                height: 0.1,
            },
            kind: BoxKind::Tick {
                on: false,
                can_untick: true,
            },
            field: index.to_string(),
        }
    }

    fn form() -> Form {
        let mut form = Form::default();
        form.take_boxes(0, None, Ok(vec![tick_box(0), tick_box(1)]));
        assert!(form.boxes(0).is_empty(), "the original is not there yet");
        form.take_original(Ok(PdfBytes(Arc::default())));
        form
    }

    /// A value can't be printed, so that it is never in a log.
    fn in_words(value: &Value) -> String {
        match value {
            Value::Tick(on) => if *on { TICKED } else { CLEARED }.to_string(),
            Value::Text(text) => text.clone(),
            Value::Choice(_) => panic!("no choices here"),
        }
    }

    fn newer(form: &Form, index: usize) -> String {
        let newer = form.find(id(index)).unwrap().newer;
        newer.as_ref().map_or(String::new(), in_words)
    }

    const TICKED: &str = "ticked";
    const CLEARED: &str = "cleared";

    fn text(text: &str) -> Value {
        Value::Text(text.into())
    }

    fn filled(values: &Arc<Values>) -> Option<Filled> {
        Some(Filled {
            values: values.clone(),
            pdf: PdfBytes(Arc::default()),
        })
    }

    fn put_in(form: &mut Form) {
        let values = form.values.clone().unwrap();
        let made = Made {
            filled: filled(&values),
            refused: Vec::new(),
        };
        assert_eq!(form.take_made(&values, made), Some(false));
    }

    #[test]
    fn a_value_shows_at_once_and_is_unsaved_until_a_copy_holds_it() {
        let mut form = form();
        let covers = |form: &Form, index| form.find(id(index)).unwrap().covers_page;
        assert!(!form.is_unsaved());
        form.fill_in(id(1), Value::Tick(true));
        assert_eq!([newer(&form, 0), newer(&form, 1)], ["", TICKED]);
        assert!(form.is_unsaved());
        assert!(covers(&form, 1) && !covers(&form, 0));

        put_in(&mut form);
        assert!(covers(&form, 1));
        assert!(form.put_on_screen() && !form.put_on_screen());
        assert!(!covers(&form, 1));

        form.saved(form.values.clone().unwrap());
        assert!(!form.is_unsaved());
        form.fill_in(id(0), Value::Tick(true));
        assert!(form.is_unsaved());
    }

    /// Boxes with one name share a text, and the answers of a question a tick. Whatever is read
    /// back and drawn meanwhile, the newest value counts.
    #[test]
    fn an_older_value_of_a_field_never_comes_back() {
        let mut form = Form::default();
        let two = || {
            let boxes = [0, 1].map(|index| FormBox {
                field: "same".into(),
                ..tick_box(index)
            });
            boxes.to_vec()
        };
        form.take_original(Ok(PdfBytes(Arc::default())));
        form.take_boxes(0, None, Ok(two()));
        form.fill_in(id(0), Value::Tick(true));
        assert_eq!([newer(&form, 0), newer(&form, 1)], [TICKED, CLEARED]);
        put_in(&mut form);
        form.fill_in(id(1), Value::Tick(true));
        assert_eq!([newer(&form, 0), newer(&form, 1)], [CLEARED, TICKED]);
        put_in(&mut form);
        // The PDF's own values count now, and the page is not drawn with them yet.
        form.take_boxes(0, form.filled.clone(), Ok(two()));
        assert_eq!([newer(&form, 0), newer(&form, 1)], ["", ""]);
        assert!(form.boxes(0).iter().all(|now| now.covers_page));

        // The first answer again, after both were read back.
        form.fill_in(id(0), Value::Tick(true));
        assert_eq!([newer(&form, 0), newer(&form, 1)], [TICKED, CLEARED]);

        form.fill_in(id(0), text("x"));
        form.fill_in(id(1), text("y"));
        assert_eq!([newer(&form, 0), newer(&form, 1)], ["y", "y"]);
    }

    #[test]
    fn a_tick_that_cannot_go_in_goes_back_and_a_text_stays_in_its_box() {
        let mut form = form();
        form.fill_in(id(0), Value::Tick(true));
        put_in(&mut form);
        let first = form.filled.clone();
        let refuse = |form: &mut Form, index| {
            let made = Made {
                filled: first.clone(),
                refused: vec![id(index)],
            };
            form.take_made(&form.values.clone().unwrap(), made)
        };
        form.fill_in(id(1), Value::Tick(true));
        assert_eq!(refuse(&mut form, 1), Some(true));
        assert_eq!([newer(&form, 0), newer(&form, 1)], [TICKED, ""]);
        assert!(form.is_ready());

        form.saved(form.values.clone().unwrap());
        form.fill_in(id(1), text("no"));
        assert_eq!(refuse(&mut form, 1), Some(false));
        assert_eq!(newer(&form, 1), "no");
        assert!(form.is_ready() && form.is_unsaved() && form.has_refused_text());
        assert!(form.find(id(1)).unwrap().refused);
        form.fill_in(id(1), text("yes"));
        assert!(!form.has_refused_text());
    }

    #[test]
    fn a_filled_pdf_with_older_values_is_not_taken() {
        let mut form = form();
        form.fill_in(id(0), Value::Tick(true));
        let older = form.values.clone().unwrap();
        form.fill_in(id(0), Value::Tick(false));
        let made = Made {
            filled: filled(&older),
            refused: Vec::new(),
        };
        assert_eq!(form.take_made(&older, made), None);
        assert_eq!(newer(&form, 0), CLEARED);
    }

    #[test]
    fn a_box_that_cannot_be_filled_in_takes_no_other_with_it() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, super::super::test_pdf::form_pdf()).unwrap();
        let file = FileVersion::look_up(&path).unwrap();
        let mut to_fill = ToFill {
            original: read_original(&file).unwrap(),
            file,
            values: Arc::default(),
            last: None,
        };
        let mut make = |changes: &[(usize, Value)]| {
            let mut values = (*to_fill.values).clone();
            for (index, value) in changes {
                values = values.with(id(*index), value.clone());
            }
            to_fill.values = Arc::new(values);
            let made = to_fill.make();
            to_fill.last = made.filled.clone();
            let values = made.filled.unwrap().values;
            let values = values.list().iter();
            let values = values.map(|(id, value)| (id.index, in_words(value)));
            (values.collect::<Vec<_>>(), made.refused)
        };
        let good = (0, "Jordan".to_string());
        let tick = (1, TICKED.to_string());
        let made = make(&[(0, text("Jordan")), (99, text("x")), (1, Value::Tick(true))]);
        assert_eq!(made, (vec![good.clone(), tick.clone()], vec![id(99)]));
        // The last good text stays if the new one can't go in.
        let (values, refused) = make(&[(0, text("a\u{1}b"))]);
        assert_eq!(refused, [id(99), id(0)]);
        assert!(values.contains(&good) && values.contains(&tick));
    }

    #[test]
    fn the_original_is_read_once_there_is_a_form_and_typing_goes_in_after_the_box() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, "x").unwrap();
        let file = FileVersion::look_up(&path).unwrap();
        let mut form = Form::default();
        assert_eq!(form.original_job(&file), None);
        form.take_boxes(0, None, Ok(vec![tick_box(0)]));
        let job = Job::ReadOriginal(file.clone());
        assert_eq!(form.original_job(&file), Some(job));
        form.take_original(Ok(read_original(&file).unwrap()));
        assert_eq!(form.original_job(&file), None);
        form.type_in(Some(id(0)));
        form.fill_in(id(0), text("a"));
        assert_eq!(form.fill_job(&file), None);
        form.type_in(None);
        assert!(matches!(form.fill_job(&file), Some(Job::Fill(_))));
    }

    #[test]
    fn a_signed_form_has_no_boxes_to_fill_in() {
        let mut form = Form::default();
        form.take_boxes(0, None, Ok(vec![tick_box(0)]));
        form.take_original(Err(CantFill));
        assert!(form.boxes(0).is_empty());
    }

    #[test]
    fn tab_goes_from_text_box_to_text_box() {
        let mut form = Form::default();
        let text_box = |page, index| FormBox {
            id: BoxId { page, index },
            kind: BoxKind::Text {
                value: String::new(),
                many_lines: false,
                max_length: None,
            },
            ..tick_box(0)
        };
        form.take_boxes(1, None, Ok(vec![text_box(1, 0)]));
        form.take_boxes(
            0,
            None,
            Ok(vec![text_box(0, 0), tick_box(1), text_box(0, 2)]),
        );
        let beside = |page, index, next| {
            let id = form.text_box_beside(BoxId { page, index }, next)?;
            Some((id.page, id.index))
        };
        assert_eq!(beside(0, 0, true), Some((0, 2)));
        assert_eq!(beside(0, 2, true), Some((1, 0)));
        assert_eq!(beside(1, 0, true), None);
        assert_eq!(beside(1, 0, false), Some((0, 2)));
        assert_eq!(beside(0, 0, false), None);
    }

    #[test]
    fn what_the_user_typed_is_never_in_a_log() {
        let values = Values::default().with(id(0), Value::Text("secret".into()));
        let filled = Filled {
            values: Arc::new(values),
            pdf: PdfBytes(Arc::new(b"secret".to_vec())),
        };
        let logged = format!("{filled:?} {:?} {:?}", filled.values, filled.pdf);
        assert_eq!(logged, "Filled Values PdfBytes");
    }

    #[test]
    fn only_an_unsaved_form_is_kept_from_the_disk() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, "x").unwrap();
        let file = FileVersion::look_up(&path).unwrap();
        let mut form = form();
        assert!(form.in_memory(&file).is_none());
        form.fill_in(id(0), Value::Tick(true));
        assert!(form.in_memory(&file).is_some());
        form.saved(form.values.clone().unwrap());
        assert!(form.in_memory(&file).is_none());
    }
}
