//! What the user filled in, in memory only: their values, the filled PDF made from them and
//! the boxes on the pages. Needs no window.

use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use doc_packer_core::preview::{BoxId, CantFill, FormBox, Value, fill, read_pdf};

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
    /// `None` if it was not read yet.
    original: Option<PdfBytes>,
    pub values: Arc<Values>,
    /// Set if it was made already.
    filled: Option<Filled>,
}

impl ToFill {
    /// Slow for a long file, so never on the main thread.
    pub fn make(&self) -> Result<Filled, CantFill> {
        if let Some(filled) = &self.filled {
            return Ok(filled.clone());
        }
        let read = || read_original(&self.file).ok_or(CantFill);
        let original = self.original.clone().map_or_else(read, Ok)?;
        Ok(Filled {
            values: self.values.clone(),
            pdf: PdfBytes(Arc::new(fill(&original.0, self.values.list())?)),
        })
    }
}

/// The bytes of this version of the file; `None` if it was edited or can't be read.
pub fn read_original(file: &FileVersion) -> Option<PdfBytes> {
    let pdf = read_pdf(&file.path).ok()?;
    // Looked up last, so an edit while it was being read is noticed.
    let same = FileVersion::look_up(&file.path).as_deref() == Some(file);
    same.then(|| PdfBytes(Arc::new(pdf)))
}

#[derive(Default)]
pub struct Form {
    /// The file as it was when the user started, so an edit on disk can't take their values.
    original: Option<PdfBytes>,
    /// The text box the user is in. Its text goes into the PDF when they leave it.
    typing_in: Option<BoxId>,
    /// `None` until the user fills in something.
    values: Option<Arc<Values>>,
    /// The last values that went into the PDF; the newest ones may still be on their way.
    filled: Option<Filled>,
    /// The ones the pages on screen are drawn with. They stay until the new pages are ready.
    on_screen: Option<Filled>,
    /// The ones in the copy the user saved last, and the number of that action.
    saved: Option<(Arc<Values>, i64)>,
    /// `None` until a page with boxes was read.
    can_fill: Option<bool>,
    /// Each page's boxes, and the values they were read with.
    boxes: HashMap<usize, (Option<Filled>, Vec<FormBox>)>,
}

impl Form {
    pub fn type_in(&mut self, id: Option<BoxId>) {
        self.typing_in = id;
    }

    pub fn typing_in(&self) -> Option<BoxId> {
        self.typing_in
    }

    pub fn fill_in(&mut self, id: BoxId, value: Value) {
        let values = self.values.as_deref().cloned().unwrap_or_default();
        self.values = Some(Arc::new(values.with(id, value)));
    }

    pub fn is_unsaved(&self) -> bool {
        let saved = self.saved.as_ref().map(|(values, _)| values);
        self.values.is_some() && self.values.as_ref() != saved
    }

    /// The unsaved values belong to the version of the file in memory, so the column stays on
    /// that one whatever happens to the file.
    pub fn keeps_version(&self) -> bool {
        self.original.is_some() && self.is_unsaved()
    }

    pub fn saved(&mut self, values: Arc<Values>, operation: i64) {
        self.saved = Some((values, operation));
    }

    /// Undo removed the copy that this action saved. If it was the last one, nothing on disk
    /// holds the values any more.
    pub fn copy_removed(&mut self, operation: i64) {
        self.saved.take_if(|(_, saved_by)| *saved_by == operation);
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

    pub fn take_original(&mut self, original: PdfBytes) {
        self.original.get_or_insert(original);
    }

    /// Takes a filled PDF, or puts the newest change back if it can't be filled in.
    /// `None` if the user has filled in more since.
    pub fn take_filled(
        &mut self,
        values: &Arc<Values>,
        result: Result<Filled, CantFill>,
    ) -> Option<Result<(), CantFill>> {
        if self.values.as_ref() != Some(values) {
            return None;
        }
        match result {
            Ok(filled) => {
                self.filled = Some(filled);
                Some(Ok(()))
            }
            Err(err) => {
                self.values = self.without_newest_change();
                Some(Err(err))
            }
        }
    }

    /// The user may have filled in more than one box since the last filled PDF, and the others
    /// must not go with the newest.
    fn without_newest_change(&self) -> Option<Arc<Values>> {
        let before = self.filled.as_ref().map(|filled| &filled.values);
        let is_changed =
            |(id, value): &&(BoxId, Value)| before.and_then(|before| before.of(*id)) != Some(value);
        let mut changed: Vec<_> = self.values.as_ref()?.list().iter().collect();
        changed.retain(is_changed);
        changed.pop();
        if changed.is_empty() {
            return before.cloned();
        }
        let mut values = before.map(|before| (**before).clone()).unwrap_or_default();
        for (id, value) in changed {
            values = values.with(*id, value.clone());
        }
        Some(Arc::new(values))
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
                self.boxes.insert(page, (filled, boxes));
            }
            Err(CantFill) => self.can_fill = Some(false),
        }
    }

    /// What print and "Save a filled copy" need, if the user filled in anything.
    pub fn to_fill(&self, file: &Arc<FileVersion>) -> Option<ToFill> {
        Some(ToFill {
            file: file.clone(),
            original: self.original.clone(),
            values: self.values.clone()?,
            filled: self.filled.clone().filter(|_| self.is_ready()),
        })
    }

    /// Reading the original once the user starts, then putting in what they filled in.
    pub fn fill_job(&self, file: &Arc<FileVersion>) -> Option<Job> {
        if self.original.is_none() {
            let started = self.typing_in.is_some() || self.values.is_some();
            return started.then(|| Job::ReadOriginal(file.clone()));
        }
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

    /// The boxes of a page, each with what the user put in it since it was read.
    pub fn boxes(&self, page: usize) -> impl Iterator<Item = (&FormBox, Option<&Value>)> {
        let (read_with, boxes) = match self.boxes.get(&page) {
            Some((filled, boxes)) => (filled.as_ref(), boxes.as_slice()),
            None => (None, [].as_slice()),
        };
        let values = self.values.as_ref();
        let values = values.filter(|now| read_with.is_none_or(|read| read.values != **now));
        boxes.iter().map(move |form_box| {
            let newer = values.and_then(|values| values.of(form_box.id));
            (form_box, newer)
        })
    }

    /// The pages on screen have everything the user filled in.
    #[cfg(test)]
    pub fn is_shown(&self) -> bool {
        self.is_ready() && self.on_screen == self.filled
    }

    pub fn find(&self, id: BoxId) -> Option<(&FormBox, Option<&Value>)> {
        self.boxes(id.page).find(|(form_box, _)| form_box.id == id)
    }

    /// The user filled in this box since the pages on screen were drawn.
    pub fn is_newer_than_page(&self, id: BoxId) -> bool {
        let on_page = self.on_screen.as_ref().and_then(|on| on.values.of(id));
        let now = self.values.as_ref().and_then(|values| values.of(id));
        now.is_some() && now != on_page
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
        }
    }

    fn form() -> Form {
        let mut form = Form::default();
        form.take_boxes(0, None, Ok(vec![tick_box(0), tick_box(1)]));
        form.take_original(PdfBytes(Arc::default()));
        form
    }

    fn newer(form: &Form, index: usize) -> Option<bool> {
        match form.find(id(index)).unwrap().1? {
            Value::Tick(on) => Some(*on),
            _ => None,
        }
    }

    fn put_in(form: &mut Form) {
        let values = form.values.clone().unwrap();
        let filled = Filled {
            values: values.clone(),
            pdf: PdfBytes(Arc::default()),
        };
        assert_eq!(form.take_filled(&values, Ok(filled)), Some(Ok(())));
    }

    #[test]
    fn a_value_shows_at_once_and_is_unsaved_until_a_copy_holds_it() {
        let mut form = form();
        assert!(!form.is_unsaved());
        form.fill_in(id(1), Value::Tick(true));
        assert_eq!((newer(&form, 0), newer(&form, 1)), (None, Some(true)));
        assert!(form.is_unsaved() && form.keeps_version());
        assert!(form.is_newer_than_page(id(1)) && !form.is_newer_than_page(id(0)));

        put_in(&mut form);
        assert!(form.is_newer_than_page(id(1)));
        assert!(form.put_on_screen() && !form.put_on_screen());
        assert!(!form.is_newer_than_page(id(1)));

        form.saved(form.values.clone().unwrap(), 7);
        assert!(!form.is_unsaved());
        form.copy_removed(6);
        assert!(!form.is_unsaved());
        form.copy_removed(7);
        assert!(form.is_unsaved());
        form.saved(form.values.clone().unwrap(), 8);
        form.fill_in(id(0), Value::Tick(true));
        assert!(form.is_unsaved());
    }

    #[test]
    fn a_box_that_cannot_be_filled_goes_back_and_the_others_stay() {
        let mut form = form();
        form.fill_in(id(0), Value::Tick(true));
        put_in(&mut form);
        form.fill_in(id(1), Value::Tick(true));
        let values = form.values.clone().unwrap();
        assert_eq!(
            form.take_filled(&values, Err(CantFill)),
            Some(Err(CantFill))
        );
        assert_eq!((newer(&form, 0), newer(&form, 1)), (Some(true), None));
        assert!(form.is_ready());
    }

    #[test]
    fn only_the_newest_of_two_changes_goes_back() {
        let mut form = form();
        let fail = |form: &mut Form| {
            let values = form.values.clone().unwrap();
            assert!(matches!(
                form.take_filled(&values, Err(CantFill)),
                Some(Err(_))
            ));
        };
        form.fill_in(id(0), Value::Tick(true));
        form.fill_in(id(1), Value::Tick(true));
        fail(&mut form);
        assert_eq!((newer(&form, 0), newer(&form, 1)), (Some(true), None));
        assert!(form.is_unsaved() && !form.is_ready());

        // The other one can't be filled in either.
        form.fill_in(id(0), Value::Tick(false));
        fail(&mut form);
        assert!(!form.is_unsaved() && form.is_ready());
    }

    #[test]
    fn a_filled_pdf_with_older_values_is_not_taken() {
        let mut form = form();
        form.fill_in(id(0), Value::Tick(true));
        let older = form.values.clone().unwrap();
        form.fill_in(id(0), Value::Tick(false));
        assert_eq!(form.take_filled(&older, Err(CantFill)), None);
        assert_eq!(newer(&form, 0), Some(false));
    }

    #[test]
    fn the_original_is_read_at_once_and_typing_goes_in_after_the_box() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, "x").unwrap();
        let file = FileVersion::look_up(&path).unwrap();
        let mut form = Form::default();
        assert_eq!(form.fill_job(&file), None);
        form.type_in(Some(id(0)));
        assert_eq!(form.fill_job(&file), Some(Job::ReadOriginal(file.clone())));
        form.take_original(read_original(&file).unwrap());
        form.fill_in(id(0), Value::Text("a".into()));
        assert_eq!(form.fill_job(&file), None);
        form.type_in(None);
        assert!(matches!(form.fill_job(&file), Some(Job::Fill(_))));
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
}
