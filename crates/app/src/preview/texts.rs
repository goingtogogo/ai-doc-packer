//! The text side of the shown file: what is selected, what a search found, and the links on
//! the pages seen so far. All of it belongs to one version of one file.

use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use doc_packer_core::preview::{Area, Link, MAX_MATCHES, PageText, Spot};
use gpui_kit::SharedString;

use super::cache::FileVersion;
use super::drawer::{Job, Reach};

/// A page's matches: one list of areas for each, one area per line.
type Matches = Rc<[Vec<Area>]>;

#[derive(Default)]
pub struct Texts {
    /// The page and the spot where the user pressed the mouse last.
    start: Option<(usize, Spot)>,
    /// That press was a double-click, so the word stays selected if the hand moves a little.
    whole_word: bool,
    /// The selection still to be read.
    asked: Option<(usize, Reach)>,
    selected: Option<(usize, PageText)>,
    links: BTreeMap<usize, Rc<[Link]>>,
    /// `Some` while the search box is open.
    search: Option<Search>,
}

#[derive(Default)]
struct Search {
    words: SharedString,
    /// Looked at first; then the pages after it, then the ones before.
    first_page: usize,
    /// The pages looked at so far.
    found: BTreeMap<usize, Matches>,
    /// The match `Enter` is on: its page and its number there.
    current: Option<(usize, usize)>,
    /// The current match is new, so the view should go there.
    go_there: bool,
}

impl Search {
    fn all_matches(&self) -> usize {
        self.found.values().map(|matches| matches.len()).sum()
    }
}

/// What the search box says about its words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Count {
    NothingTyped,
    Searching,
    NoMatches,
    /// Which match `Enter` is on, from 1, and how many there are so far.
    Matches(usize, usize),
    /// The same, for a search that stopped at [`MAX_MATCHES`].
    FirstMatches(usize),
}

/// What is marked on one page.
#[derive(Default)]
pub struct Marks {
    pub selected: Vec<Area>,
    pub matches: Matches,
    /// The number of the match `Enter` is on, if it is on this page.
    pub current: Option<usize>,
}

impl Texts {
    /// The file was edited: only the typed search words are still right.
    pub fn file_changed(&mut self) {
        let search = self.search.take().map(|search| Search {
            words: search.words,
            first_page: search.current.map_or(search.first_page, |(page, _)| page),
            ..Search::default()
        });
        *self = Texts {
            search,
            ..Texts::default()
        };
    }

    /// The mouse went down on `page`. Nothing is selected until it moves.
    pub fn press(&mut self, page: usize, spot: Spot) {
        self.start = Some((page, spot));
        self.whole_word = false;
        self.asked = None;
        self.selected = None;
    }

    /// The page the current drag started on.
    pub fn start_page(&self) -> Option<usize> {
        self.start.map(|(page, _)| page)
    }

    /// The mouse was dragged to this spot of the page it started on.
    pub fn drag_to(&mut self, to: Spot) {
        if let Some((page, from)) = self.start.filter(|_| !self.whole_word) {
            self.asked = Some((page, Reach::Between(from, to)));
        }
    }

    pub fn select_word(&mut self) {
        if let Some((page, spot)) = self.start {
            self.whole_word = true;
            self.asked = Some((page, Reach::Word(spot)));
        }
    }

    pub fn selected_text(&self) -> Option<&str> {
        let (_, selected) = self.selected.as_ref()?;
        Some(&selected.text)
    }

    /// A selection was read; true if it is the one being made. While the mouse moves fast it
    /// is a step behind, which still follows the mouse better than waiting for the last one.
    pub fn take_selection(
        &mut self,
        page: usize,
        reach: Reach,
        selected: Option<PageText>,
    ) -> bool {
        if self.start != Some((page, reach.start())) {
            return false;
        }
        if self.asked == Some((page, reach)) {
            self.asked = None;
        }
        self.selected = selected.map(|text| (page, text));
        true
    }

    pub fn links(&self, page: usize) -> Rc<[Link]> {
        self.links.get(&page).cloned().unwrap_or_default()
    }

    pub fn take_links(&mut self, page: usize, links: Vec<Link>) -> bool {
        let any = !links.is_empty();
        self.links.insert(page, links.into());
        any
    }

    pub fn is_searching(&self) -> bool {
        self.search.is_some()
    }

    pub fn open_search(&mut self) {
        self.search.get_or_insert_default();
    }

    /// True if the search box was open.
    pub fn close_search(&mut self) -> bool {
        self.search.take().is_some()
    }

    /// Looks for other words, from `first_page` on; true if they are not the same as before.
    pub fn search_for(&mut self, words: &str, first_page: usize) -> bool {
        let words = words.trim();
        match &mut self.search {
            Some(search) if search.words != words => {
                *search = Search {
                    words: words.to_string().into(),
                    first_page,
                    go_there: true,
                    ..Search::default()
                };
                true
            }
            _ => false,
        }
    }

    /// The matches on one page were found; true if these words are still being looked for.
    pub fn take_matches(&mut self, page: usize, words: &str, mut matches: Vec<Vec<Area>>) -> bool {
        let Some(search) = self.search.as_mut().filter(|search| search.words == words) else {
            return false;
        };
        // The page may have been searched before.
        search.found.remove(&page);
        matches.truncate(MAX_MATCHES.saturating_sub(search.all_matches()));
        if search.current.is_none() && !matches.is_empty() {
            search.current = Some((page, 0));
        }
        search.found.insert(page, matches.into());
        true
    }

    /// The search found as many matches as it keeps, so it looks no further.
    pub fn search_is_full(&self) -> bool {
        let search = self.search.as_ref();
        search.is_some_and(|search| search.all_matches() >= MAX_MATCHES)
    }

    /// Goes to the next match or the one before, around the ends of the file.
    pub fn step(&mut self, forward: bool) {
        let Some(search) = &mut self.search else {
            return;
        };
        let Some(current) = search.current else {
            return;
        };
        let all = || {
            let pages = search.found.iter();
            pages.flat_map(|(&page, matches)| (0..matches.len()).map(move |ix| (page, ix)))
        };
        search.current = if forward {
            all().find(|&at| at > current).or_else(|| all().next())
        } else {
            all().take_while(|&at| at < current).last().or(all().last())
        };
        search.go_there = true;
    }

    /// Where the view should go: once for each new current match.
    pub fn go_to(&mut self) -> Option<(usize, Area)> {
        let search = self.search.as_mut().filter(|search| search.go_there)?;
        let (page, ix) = search.current?;
        search.go_there = false;
        let area = search.found.get(&page)?.get(ix)?.first()?;
        Some((page, *area))
    }

    /// `pages`: how many the file has, once known.
    pub fn count(&self, pages: Option<usize>) -> Option<Count> {
        let search = self.search.as_ref()?;
        if search.words.is_empty() {
            return Some(Count::NothingTyped);
        }
        let Some((page, ix)) = search.current else {
            let done = Some(search.found.len()) == pages;
            return Some(if done {
                Count::NoMatches
            } else {
                Count::Searching
            });
        };
        let before = search.found.range(..page);
        let before: usize = before.map(|(_, matches)| matches.len()).sum();
        let number = before + ix + 1;
        Some(if self.search_is_full() {
            Count::FirstMatches(number)
        } else {
            Count::Matches(number, search.all_matches())
        })
    }

    pub fn marks(&self, page: usize) -> Marks {
        let selected = self.selected.as_ref().filter(|(on, _)| *on == page);
        let search = self.search.as_ref();
        let matches = search.and_then(|search| search.found.get(&page).cloned());
        let current = search.and_then(|search| search.current);
        Marks {
            selected: selected.map_or_else(Vec::new, |(_, text)| text.areas.clone()),
            matches: matches.unwrap_or_default(),
            current: current.filter(|(on, _)| *on == page).map(|(_, ix)| ix),
        }
    }

    pub fn selection_job(&self, file: &Arc<FileVersion>) -> Option<Job> {
        self.asked.map(|(page, reach)| Job::Select {
            file: file.clone(),
            page,
            reach,
        })
    }

    /// The links of these pages that are not known yet.
    pub fn link_jobs(&self, file: &Arc<FileVersion>, pages: Range<usize>) -> Vec<Job> {
        let unknown = pages.filter(|page| !self.links.contains_key(page));
        let job = |page| Job::Links {
            file: file.clone(),
            page,
        };
        unknown.map(job).collect()
    }

    /// The pages still to be searched, one job each, so a page to draw never waits long.
    pub fn search_jobs(&self, file: &Arc<FileVersion>, pages: usize) -> Vec<Job> {
        let Some(search) = &self.search else {
            return Vec::new();
        };
        if search.words.is_empty() || self.search_is_full() {
            return Vec::new();
        }
        let first = search.first_page.min(pages);
        let job = |page| Job::Find {
            file: file.clone(),
            page,
            words: search.words.clone(),
        };
        let pages = (first..pages).chain(0..first);
        let left = pages.filter(|page| !search.found.contains_key(page));
        left.map(job).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Area = Area {
        left: 0.0,
        top: 0.0,
        width: 0.1,
        height: 0.1,
    };

    fn matches(count: usize) -> Vec<Vec<Area>> {
        vec![vec![AREA]; count]
    }

    fn at(x: f64) -> Spot {
        Spot { x, y: 0.5 }
    }

    fn text(words: &str) -> Option<PageText> {
        Some(PageText {
            text: words.into(),
            areas: vec![AREA],
        })
    }

    /// "tax" in a file of four pages, from its third page on.
    fn searching() -> Texts {
        let mut texts = Texts::default();
        texts.open_search();
        assert!(texts.search_for(" tax ", 2));
        texts
    }

    #[test]
    fn enter_goes_through_the_matches_and_around_the_ends() {
        let mut texts = searching();
        for (page, count) in [(2, 1), (3, 0), (0, 2), (1, 0)] {
            assert!(texts.take_matches(page, "tax", matches(count)));
        }
        // It starts at the page the user was on, but is counted from the first page.
        let mut seen = vec![texts.count(Some(4)).unwrap()];
        for forward in [true, true, true, false, false] {
            texts.step(forward);
            seen.push(texts.count(Some(4)).unwrap());
        }
        let numbers = [3, 1, 2, 3, 2, 1].map(|number| Count::Matches(number, 3));
        assert_eq!(seen, numbers);
    }

    #[test]
    fn a_search_stops_at_the_limit_and_says_so() {
        let file = Arc::new(FileVersion::look_up(std::path::Path::new("/")).unwrap());
        let mut texts = searching();
        texts.take_matches(2, "tax", matches(MAX_MATCHES - 1));
        assert_eq!(texts.search_jobs(&file, 4).len(), 3);
        texts.take_matches(3, "tax", matches(5));
        assert_eq!(texts.count(Some(4)), Some(Count::FirstMatches(1)));
        assert_eq!(texts.marks(3).matches.len(), 1);
        assert!(texts.search_jobs(&file, 4).is_empty());
        // A page that was already being searched comes too late.
        texts.take_matches(0, "tax", matches(5));
        assert!(texts.marks(0).matches.is_empty());
    }

    #[test]
    fn a_word_stays_selected_when_the_hand_moves() {
        let mut texts = Texts::default();
        texts.press(0, at(0.5));
        texts.select_word();
        texts.drag_to(at(0.6));
        assert!(texts.take_selection(0, Reach::Word(at(0.5)), text("tax")));
        texts.drag_to(at(0.7));
        assert!(texts.asked.is_none());
        // The next press can drag again.
        texts.press(0, at(0.5));
        texts.drag_to(at(0.6));
        assert!(texts.asked.is_some());
    }

    #[test]
    fn the_view_goes_to_each_current_match_once() {
        let mut texts = searching();
        assert!(texts.go_to().is_none());
        texts.take_matches(3, "tax", matches(1));
        assert_eq!(texts.go_to(), Some((3, AREA)));
        // More matches come in while the user scrolls away.
        texts.take_matches(0, "tax", matches(1));
        assert_eq!(texts.go_to(), None);
        texts.step(true);
        assert_eq!(texts.go_to(), Some((0, AREA)));
    }

    #[test]
    fn no_matches_is_only_said_once_every_page_was_looked_at() {
        let mut texts = Texts::default();
        assert_eq!(texts.count(Some(2)), None);
        texts.open_search();
        assert_eq!(texts.count(Some(2)), Some(Count::NothingTyped));
        texts.search_for("tax", 0);
        texts.take_matches(0, "tax", Vec::new());
        assert_eq!(texts.count(Some(2)), Some(Count::Searching));
        texts.take_matches(1, "tax", Vec::new());
        assert_eq!(texts.count(Some(2)), Some(Count::NoMatches));
        assert_eq!(texts.count(None), Some(Count::Searching));
    }

    #[test]
    fn matches_for_the_words_before_are_dropped() {
        let mut texts = searching();
        assert!(!texts.search_for("tax", 0)); // only a space was typed
        texts.search_for("taxi", 0);
        assert!(!texts.take_matches(0, "tax", matches(1)));
        texts.close_search();
        assert!(!texts.take_matches(0, "taxi", matches(1)));
        assert!(texts.marks(0).matches.is_empty());
    }

    #[test]
    fn a_page_searched_twice_counts_once() {
        let mut texts = searching();
        for _ in 0..2 {
            texts.take_matches(2, "tax", matches(3));
        }
        assert_eq!(texts.count(Some(4)), Some(Count::Matches(1, 3)));
    }

    #[test]
    fn a_selection_follows_the_drag_and_a_new_press_clears_it() {
        let mut texts = Texts::default();
        texts.press(1, at(0.1));
        texts.drag_to(at(0.2));
        texts.drag_to(at(0.3));
        // A step behind the mouse, but of this drag.
        let step = |to| Reach::Between(at(0.1), at(to));
        assert!(texts.take_selection(1, step(0.2), text("a")));
        assert_eq!(texts.selected_text(), Some("a"));
        assert_eq!(texts.asked, Some((1, step(0.3))));
        assert!(texts.take_selection(1, step(0.3), text("ab")));
        assert_eq!(texts.asked, None);
        assert_eq!(texts.marks(1).selected, [AREA]);
        assert!(texts.marks(0).selected.is_empty());

        texts.press(1, at(0.8));
        assert_eq!(texts.selected_text(), None);
        assert!(!texts.take_selection(1, step(0.3), text("ab")));
        assert_eq!(texts.selected_text(), None);
    }

    #[test]
    fn an_edited_file_keeps_only_the_words_looked_for() {
        let mut texts = searching();
        texts.take_matches(3, "tax", matches(1));
        texts.go_to();
        texts.press(0, at(0.1));
        texts.drag_to(at(0.2));
        texts.take_selection(0, Reach::Between(at(0.1), at(0.2)), text("a"));
        texts.file_changed();

        assert_eq!(texts.selected_text(), None);
        assert_eq!(texts.count(Some(4)), Some(Count::Searching));
        // The view stays where the user is.
        texts.take_matches(3, "tax", matches(1));
        assert_eq!(texts.count(Some(4)), Some(Count::Matches(1, 1)));
        assert_eq!(texts.go_to(), None);
    }
}
