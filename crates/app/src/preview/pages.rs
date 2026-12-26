//! Where the pages sit in the scrolling area, and the zoom steps. Plain sums on points, so
//! they are tested without a window. An offset is 0 at the top and negative further down.

use std::ops::Range;
use std::rc::Rc;

use doc_packer_core::preview::{Area, PageSize, Spot};
use gpui_kit::{Pixels, Point, Size, point, px, size};

/// The page's thin edge, drawn outside the picture.
pub const EDGE: f32 = 1.0;

const MIN_ZOOM: f32 = 50.0;
const MAX_ZOOM: f32 = 400.0;
const ZOOM_STEP: f32 = 25.0;

/// The page's width at 100%: as wide as the scrolling area allows, up to `widest`.
pub fn page_fit(view_width: f32, padding: f32, widest: Option<f32>) -> f32 {
    let width = (view_width - 2.0 * (padding + EDGE)).max(1.0);
    widest.map_or(width, |widest| width.min(widest))
}

/// The next step up: 110% goes to 125%. Rounded first, as the bar shows 99.7% as 100%.
pub fn zoom_in(percent: f32) -> f32 {
    (((percent.round() / ZOOM_STEP).floor() + 1.0) * ZOOM_STEP).min(MAX_ZOOM)
}

pub fn zoom_out(percent: f32) -> f32 {
    (((percent.round() / ZOOM_STEP).ceil() - 1.0) * ZOOM_STEP).max(MIN_ZOOM)
}

/// A pinch moves freely between the steps.
pub fn pinch(percent: f32, delta: f32) -> f32 {
    (percent * (1.0 + delta)).clamp(MIN_ZOOM, MAX_ZOOM)
}

pub fn can_zoom_in(percent: f32) -> bool {
    percent.round() < MAX_ZOOM
}

pub fn can_zoom_out(percent: f32) -> bool {
    percent.round() > MIN_ZOOM
}

/// What stays in place when the pages change size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// The middle of the view, for zoom.
    Middle,
    /// The top of the view, for a wider or narrower column.
    Top,
    /// This page, shown from its top, for a turn.
    Page(usize),
}

/// The page the last turn kept, and where that left the view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LastTurn {
    pub page: usize,
    pub offset_y: f32,
}

/// The pages under each other, all the same width.
#[derive(Debug, Clone, PartialEq)]
pub struct Pages {
    /// The scrolling area.
    view: Size<f32>,
    /// Around the pages and between them.
    padding: f32,
    /// The picture's width, without the edge.
    pub page_width: f32,
    /// Where each page starts, counted from the first one.
    tops: Vec<f32>,
    /// Each page's height with its edge.
    heights: Vec<f32>,
    /// One row for each page, for the list that draws them. A row is at least as wide as
    /// the view, so a narrow page can sit in its middle.
    pub rows: Rc<Vec<Size<Pixels>>>,
}

impl Pages {
    pub fn new(
        sizes: &[PageSize],
        turns: u8,
        page_width: f32,
        view: Size<f32>,
        padding: f32,
    ) -> Pages {
        // Whole points: the list rounds to pixels, and over many pages the sums would drift.
        let page_width = page_width.round();
        let mut next_top = 0.0;
        let mut tops = Vec::with_capacity(sizes.len());
        let mut heights = Vec::with_capacity(sizes.len());
        for size in sizes {
            let size = size.turned(turns);
            let height = page_width * (size.height / size.width) as f32;
            let height = height.round().max(1.0) + 2.0 * EDGE;
            tops.push(next_top);
            heights.push(height);
            next_top += height + padding;
        }
        let mut pages = Pages {
            view,
            padding,
            page_width,
            tops,
            heights,
            rows: Rc::default(),
        };
        let row_width = px(pages.content_width());
        let row = |&height: &f32| size(row_width, px(height));
        pages.rows = Rc::new(pages.heights.iter().map(row).collect());
        pages
    }

    pub fn count(&self) -> usize {
        self.tops.len()
    }

    fn inner_width(&self) -> f32 {
        (self.view.width - 2.0 * self.padding).max(0.0)
    }

    fn inner_height(&self) -> f32 {
        (self.view.height - 2.0 * self.padding).max(0.0)
    }

    fn content_width(&self) -> f32 {
        (self.page_width + 2.0 * EDGE).max(self.inner_width())
    }

    fn content_height(&self) -> f32 {
        match (self.tops.last(), self.heights.last()) {
            (Some(top), Some(height)) => top + height,
            _ => 0.0,
        }
    }

    /// The nearest offset (x, y) that doesn't scroll past the ends.
    pub fn clamp(&self, (x, y): (f32, f32)) -> (f32, f32) {
        let furthest_x = (self.inner_width() - self.content_width()).min(0.0);
        let furthest_y = (self.inner_height() - self.content_height()).min(0.0);
        (x.clamp(furthest_x, 0.0), y.clamp(furthest_y, 0.0))
    }

    /// The offset with `page` at the top of the view.
    pub fn offset_of(&self, page: usize) -> f32 {
        self.tops.get(page).map_or(0.0, |top| -top)
    }

    /// One key press of Page Down.
    pub fn screenful(&self) -> f32 {
        self.view.height * 0.9
    }

    /// The left end of a page's picture, counted from the left end of its row.
    fn picture_left(&self) -> f32 {
        (self.content_width() - self.page_width) / 2.0
    }

    fn picture_height(&self, page: usize) -> f32 {
        self.heights
            .get(page)
            .map_or(1.0, |height| height - 2.0 * EDGE)
    }

    /// The place on `page` under a point of the view, as turned now. A point beside the page
    /// gives the nearest place on it.
    pub fn spot_at(&self, page: usize, (x, y): (f32, f32), offset: (f32, f32)) -> Spot {
        let (offset_x, offset_y) = self.clamp(offset);
        let left = self.padding + offset_x + self.picture_left();
        let top = self.padding + offset_y - self.offset_of(page) + EDGE;
        let share = |length: f32, whole: f32| f64::from((length / whole).clamp(0.0, 1.0));
        Spot {
            x: share(x - left, self.page_width),
            y: share(y - top, self.picture_height(page)),
        }
    }

    /// The offset that shows this part of `page`. It stays as it is if all of it is in the
    /// view already; otherwise the part comes to the middle.
    pub fn reveal(&self, page: usize, area: Area, offset: (f32, f32)) -> (f32, f32) {
        let (x, y) = self.clamp(offset);
        let (left, width) = (area.left as f32, area.width as f32);
        let (top, height) = (area.top as f32, area.height as f32);
        let left = self.picture_left() + left * self.page_width;
        let top = -self.offset_of(page) + EDGE + top * self.picture_height(page);
        let x = shown(x, left, width * self.page_width, self.inner_width());
        let y = shown(
            y,
            top,
            height * self.picture_height(page),
            self.inner_height(),
        );
        self.clamp((x, y))
    }

    /// A page's picture in the view: its left top corner, then its size.
    pub fn picture_place(&self, page: usize, offset: (f32, f32)) -> (Point<Pixels>, Size<Pixels>) {
        let (x, y) = self.clamp(offset);
        let left = self.padding + x + self.picture_left();
        let top = self.padding + y - self.offset_of(page) + EDGE;
        let picture = size(px(self.page_width), px(self.picture_height(page)));
        (point(px(left), px(top)), picture)
    }

    pub fn on_screen(&self, offset_y: f32) -> Range<usize> {
        let (_, offset_y) = self.clamp((0.0, offset_y));
        let top = -offset_y - self.padding;
        let bottom = top + self.view.height;
        let first = (0..self.count()).find(|&ix| self.tops[ix] + self.heights[ix] > top);
        let first = first.unwrap_or(0);
        let end = self.tops.partition_point(|&start| start < bottom);
        // At least one, also before the view's height is known.
        first..end.max(first + 1).min(self.count())
    }

    /// The "3" of "3 / 12": the first page that is at least half in view. Zoomed in there may be
    /// none, and then it is the one in the middle. At the very bottom it is the last page.
    pub fn current(&self, offset_y: f32) -> usize {
        let (_, offset_y) = self.clamp((0.0, offset_y));
        let furthest = self.inner_height() - self.content_height();
        if furthest < 0.0 && offset_y < furthest + 0.5 {
            return self.count() - 1;
        }
        let top = -offset_y - self.padding;
        let bottom = top + self.view.height;
        let is_half_in_view = |&page: &usize| {
            let (start, height) = (self.tops[page], self.heights[page]);
            (start + height).min(bottom) - start.max(top) >= height / 2.0
        };
        let first = self.on_screen(offset_y).find(is_half_in_view);
        first.unwrap_or_else(|| self.page_at(self.middle(offset_y)))
    }

    /// The page a turn keeps: the one the count names. Turned pages can be shorter and change
    /// that, so while the view stays put it is the page of the last turn.
    pub fn page_to_turn(&self, offset_y: f32, last: Option<LastTurn>) -> usize {
        match last {
            Some(last) if (last.offset_y - offset_y).abs() < 1.0 => last.page,
            _ => self.current(offset_y),
        }
    }

    fn middle(&self, offset_y: f32) -> f32 {
        let (_, offset_y) = self.clamp((0.0, offset_y));
        // Pages that all fit leave empty space below them, which is not the middle of anything.
        -offset_y + self.inner_height().min(self.content_height()) / 2.0
    }

    /// The page at a height counted from the first page's top; the space under a page is its.
    fn page_at(&self, y: f32) -> usize {
        self.tops.partition_point(|&top| top <= y).saturating_sub(1)
    }

    /// The offset that keeps `hold` in place, coming from `before` scrolled to `offset`.
    pub fn follow(&self, before: &Pages, offset: (f32, f32), hold: Hold) -> (f32, f32) {
        let (x, y) = before.clamp(offset);
        let from = match hold {
            Hold::Middle => before.middle(y),
            Hold::Top => -y,
            Hold::Page(page) => -before.offset_of(page),
        };
        let page = before.page_at(from);
        let (Some(&old_top), Some(&old_height)) = (before.tops.get(page), before.heights.get(page))
        else {
            return (0.0, 0.0);
        };
        // The file may have been edited and have fewer pages now.
        let (Some(&top), Some(&height)) = (self.tops.get(page), self.heights.get(page)) else {
            return (0.0, 0.0);
        };
        let same_place = top + (from - old_top) / old_height * height;
        let y = match hold {
            Hold::Middle => self.inner_height() / 2.0 - same_place,
            Hold::Top => -same_place,
            Hold::Page(_) => -top,
        };
        let share = (before.inner_width() / 2.0 - x) / before.content_width();
        let x = self.inner_width() / 2.0 - share * self.content_width();
        self.clamp((x, y))
    }
}

/// The offset at which a stretch of the content shows in a view this long.
fn shown(offset: f32, start: f32, length: f32, view: f32) -> f32 {
    let from = start + offset;
    if from >= 0.0 && from + length <= view {
        return offset;
    }
    view / 2.0 - (start + length / 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PADDING: f32 = 10.0;

    /// Pages of 200 x 300 at 100%, 302 high with their edge and 312 apart. The view shows
    /// 400 points of them.
    fn portrait(count: usize, percent: f32) -> Pages {
        in_view(count, percent, 222.0)
    }

    fn in_view(count: usize, percent: f32, view_width: f32) -> Pages {
        let page = PageSize {
            width: 100.0,
            height: 150.0,
        };
        let width = page_fit(view_width, PADDING, None) * percent / 100.0;
        let view = size(view_width, 420.0);
        Pages::new(&vec![page; count], 0, width, view, PADDING)
    }

    #[test]
    fn at_100_percent_the_page_fills_the_width() {
        let pages = portrait(3, 100.0);
        assert_eq!(pages.page_width, 200.0);
        assert_eq!(pages.rows[0], size(px(202.0), px(302.0)));
        assert_eq!(pages.clamp((-50.0, 50.0)), (0.0, 0.0));
    }

    #[test]
    fn a_step_starts_from_the_percent_the_bar_shows() {
        assert_eq!(zoom_in(99.7), 125.0);
        assert_eq!(zoom_out(100.3), 75.0);
        assert!(!can_zoom_in(399.7) && !can_zoom_out(50.3));
    }

    #[test]
    fn an_expanded_page_stops_growing() {
        assert_eq!(page_fit(1172.0 + 26.0, 12.0, None), 1172.0);
        assert_eq!(page_fit(1172.0 + 26.0, 12.0, Some(900.0)), 900.0);
        assert_eq!(page_fit(672.0 + 26.0, 12.0, Some(900.0)), 672.0);
    }

    #[test]
    fn pages_of_other_shapes_and_turned_pages_keep_their_shape() {
        let sizes = [(100.0, 150.0), (200.0, 100.0)];
        let sizes = sizes.map(|(width, height)| PageSize { width, height });
        let rows = |turns| Pages::new(&sizes, turns, 200.0, size(222.0, 420.0), PADDING).rows;
        assert_eq!(
            [rows(0)[0].height, rows(0)[1].height],
            [px(302.0), px(102.0)]
        );
        assert_eq!(
            [rows(1)[0].height, rows(1)[1].height],
            [px(135.0), px(402.0)]
        );
        assert_eq!(rows(2), rows(0));
    }

    #[test]
    fn only_pages_in_the_view_count_as_on_screen() {
        let pages = portrait(300, 100.0);
        assert_eq!(pages.on_screen(0.0), 0..2);
        assert_eq!(pages.on_screen(-311.0), 0..3); // the first one still shows in the padding
        assert_eq!(pages.on_screen(-330.0), 1..3);
        assert_eq!(pages.on_screen(-1e9), 298..300);
        assert_eq!(portrait(1, 100.0).on_screen(0.0), 0..1);
        // Before the window has laid the column out.
        let unknown = Pages::new(
            &[PageSize {
                width: 1.0,
                height: 1.0,
            }; 3],
            0,
            200.0,
            size(222.0, 0.0),
            PADDING,
        );
        assert_eq!(unknown.on_screen(0.0), 0..1);
    }

    #[test]
    fn the_count_names_the_first_page_that_is_half_in_view() {
        let pages = portrait(12, 100.0);
        assert_eq!(pages.current(0.0), 0);
        // 10 points of padding, then half of the page's 302.
        assert_eq!(pages.current(-161.0), 0);
        assert_eq!(pages.current(-162.0), 1);
        assert_eq!(pages.current(-1e9), 11);
        // Small pages: several fit, and a click on a thumbnail names the page clicked.
        let small = portrait(12, 50.0);
        assert_eq!(small.current(0.0), 0);
        assert_eq!(small.current(small.offset_of(3)), 3);
        assert_eq!(small.current(-1e9), 11);
        // Zoomed in no page is ever half in view, so it is the one in the middle.
        let large = portrait(12, 400.0);
        assert_eq!(large.current(0.0), 0);
        assert_eq!(large.current(-(large.tops[1] - 201.0)), 0);
        assert_eq!(large.current(-(large.tops[1] - 199.0)), 1);
        assert_eq!(large.current(-1e9), 11);
        // A turn keeps the page the count names, not the one in the middle.
        assert_eq!(small.page_to_turn(0.0, None), 0);
        // All pages fit, so the top is also the bottom.
        assert_eq!(portrait(2, 50.0).current(0.0), 0);
    }

    #[test]
    fn a_click_on_a_small_page_puts_that_page_at_the_top() {
        let pages = portrait(12, 100.0);
        assert_eq!(pages.offset_of(4), -4.0 * 312.0);
        assert_eq!(pages.offset_of(99), 0.0);
    }

    #[test]
    fn zooming_keeps_the_middle_in_place_and_comes_back() {
        let before = portrait(12, 100.0);
        // The middle of page 6 is in the middle of the view.
        let start = -(5.0 * 312.0 + 151.0 - 200.0);
        for percent in [50.0, 200.0, 400.0] {
            let after = portrait(12, percent);
            let (x, y) = after.follow(&before, (0.0, start), Hold::Middle);
            assert_eq!(after.page_at(after.middle(y)), 5, "{percent}%");
            let middle = after.tops[5] + after.heights[5] / 2.0;
            assert!((after.middle(y) - middle).abs() < 0.5, "{percent}%");
            let (x, y) = before.follow(&after, (x, y), Hold::Middle);
            assert_eq!(x, 0.0);
            assert!((y - start).abs() < 1.0, "{percent}%: {y} is not {start}");
        }
    }

    #[test]
    fn a_page_wider_than_the_view_is_scrolled_sideways_to_its_middle() {
        let (before, after) = (portrait(1, 100.0), portrait(1, 200.0));
        let (x, _) = after.follow(&before, (0.0, 0.0), Hold::Middle);
        assert_eq!(x, -(402.0 - 202.0) / 2.0);
        assert_eq!(after.clamp((-1e9, 0.0)).0, -200.0);
    }

    #[test]
    fn changing_the_width_keeps_the_top_in_place() {
        let (narrow, wide) = (in_view(12, 100.0, 222.0), in_view(12, 100.0, 422.0));
        assert_eq!(wide.follow(&narrow, (0.0, 0.0), Hold::Top), (0.0, 0.0));
        let there = wide.follow(&narrow, (0.0, -1700.0), Hold::Top);
        let (_, back) = narrow.follow(&wide, there, Hold::Top);
        assert!((back + 1700.0).abs() < 1.0, "{back}");
    }

    #[test]
    fn a_turn_shows_the_same_page_from_its_top() {
        let before = portrait(12, 100.0);
        let page = PageSize {
            width: 100.0,
            height: 150.0,
        };
        let turned = Pages::new(&[page; 12], 1, 200.0, size(222.0, 420.0), PADDING);
        let start = before.offset_of(5) - 20.0;
        let page_five = Hold::Page(before.page_to_turn(start, None));
        let (_, y) = turned.follow(&before, (0.0, start), page_five);
        assert_eq!(y, turned.offset_of(5));
    }

    #[test]
    fn turning_again_and_again_stays_on_the_page() {
        let page = PageSize {
            width: 100.0,
            height: 150.0,
        };
        let turned = |turns| Pages::new(&[page; 12], turns, 200.0, size(222.0, 420.0), PADDING);
        for start in [0, 5, 11] {
            let mut pages = turned(0);
            let mut y = pages.clamp((0.0, pages.offset_of(start))).1;
            let mut last = None;
            for turns in [1, 2, 3, 0, 1, 0] {
                let page = pages.page_to_turn(y, last);
                assert_eq!(page, start, "{turns} turns");
                let next = turned(turns);
                y = next.follow(&pages, (0.0, y), Hold::Page(page)).1;
                last = Some(LastTurn { page, offset_y: y });
                pages = next;
            }
            // After scrolling on, a turn takes the page that is in the middle then.
            let elsewhere = pages.offset_of(3);
            assert_eq!(pages.page_to_turn(elsewhere, last), 3);
        }
    }

    #[test]
    fn a_file_with_fewer_pages_than_before_starts_at_the_top() {
        let (before, after) = (portrait(12, 100.0), portrait(2, 100.0));
        let offset = (0.0, before.offset_of(9));
        assert_eq!(after.follow(&before, offset, Hold::Top), (0.0, 0.0));
    }

    #[test]
    fn a_point_of_the_view_is_a_place_on_the_page() {
        let pages = portrait(12, 100.0);
        let spot = |page, point, offset| {
            let Spot { x, y } = pages.spot_at(page, point, offset);
            (x as f32, y as f32)
        };
        // The picture starts after the padding and the page's edge.
        assert_eq!(spot(0, (11.0, 11.0), (0.0, 0.0)), (0.0, 0.0));
        assert_eq!(spot(0, (111.0, 161.0), (0.0, 0.0)), (0.5, 0.5));
        assert_eq!(spot(2, (111.0, 161.0), (0.0, -624.0)), (0.5, 0.5));
        // Outside the page: its nearest place.
        assert_eq!(spot(1, (-50.0, 20.0), (0.0, 0.0)), (0.0, 0.0));
        assert_eq!(spot(0, (900.0, 900.0), (0.0, 0.0)), (1.0, 1.0));

        let wide = portrait(1, 200.0);
        let Spot { x, .. } = wide.spot_at(0, (111.0, 11.0), (-100.0, 0.0));
        assert_eq!(x as f32, 0.5);
    }

    #[test]
    fn a_match_comes_into_view_and_one_in_view_moves_nothing() {
        let area = |left, top| Area {
            left,
            top,
            width: 0.1,
            height: 0.1,
        };
        let pages = portrait(12, 100.0);
        assert_eq!(pages.reveal(0, area(0.5, 0.5), (0.0, -20.0)), (0.0, -20.0));
        let (_, y) = pages.reveal(5, area(0.5, 0.5), (0.0, 0.0));
        // The middle of the match is in the middle of the view.
        assert_eq!(y, 200.0 - (5.0 * 312.0 + 1.0 + 0.55 * 300.0));
        // Also sideways, when the page is wider than the view.
        let wide = portrait(1, 400.0);
        let (x, _) = wide.reveal(0, area(0.9, 0.0), (0.0, 0.0));
        assert_eq!(wide.reveal(0, area(0.9, 0.0), (x, 0.0)), (x, 0.0));
        assert!(x < -500.0, "{x}");
    }

    #[test]
    fn zoom_goes_in_steps_of_25_between_50_and_400() {
        assert_eq!(zoom_in(100.0), 125.0);
        assert_eq!(zoom_in(110.0), 125.0);
        assert_eq!(zoom_in(400.0), 400.0);
        assert_eq!(zoom_out(100.0), 75.0);
        assert_eq!(zoom_out(110.0), 100.0);
        assert_eq!(zoom_out(50.0), 50.0);
        assert_eq!(pinch(100.0, 0.1).round(), 110.0);
        assert_eq!(pinch(390.0, 0.5), 400.0);
        assert_eq!(pinch(60.0, -0.9), 50.0);
        assert!(can_zoom_in(399.0) && !can_zoom_in(400.0));
        assert!(can_zoom_out(51.0) && !can_zoom_out(50.0));
    }
}
