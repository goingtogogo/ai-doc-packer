//! Text and links with the real PDFKit, so macOS only.

use pdf_extract::{Dictionary, Document, Object, ObjectId, Stream};
use tempfile::TempDir;

use super::tests::{fixture, page_dict, rect, write};
use super::*;
use crate::extract::pdf::tests::{build_pdf, save};

/// Two lines near the top of an A4 page, in 24 point letters.
fn two_lines() -> (Document, ObjectId) {
    let mut doc = build_pdf(&[Some("")]);
    let page = doc.get_pages()[&1];
    let text = b"BT /F1 24 Tf 150 700 Td (Hello brave) Tj 0 -40 Td (new World) Tj ET".to_vec();
    let text = doc.add_object(Stream::new(Dictionary::new(), text));
    page_dict(&mut doc, page).set("Contents", Object::Reference(text));
    (doc, page)
}

fn open(dir: &TempDir, doc: &mut Document) -> PreviewFile {
    PreviewFile::open(&write(dir, "a.pdf", &save(doc))).unwrap()
}

const TOP_LEFT: Spot = Spot { x: 0.0, y: 0.0 };
const BOTTOM_RIGHT: Spot = Spot { x: 1.0, y: 1.0 };

fn middle(area: Area) -> Spot {
    Spot {
        x: area.left + area.width / 2.0,
        y: area.top + area.height / 2.0,
    }
}

/// Every dark pixel is inside one of the areas, and each area has some.
fn areas_cover_the_ink(file: &PreviewFile, areas: &[Area], turns: u8) -> bool {
    let pixels = file.draw(0, 600, turns).unwrap();
    let mut has_ink = vec![false; areas.len()];
    for (ix, pixel) in pixels.bgra.as_chunks::<4>().0.iter().enumerate() {
        if pixel[1] >= 128 {
            continue;
        }
        let x = (ix as u32 % pixels.width) as f64 / f64::from(pixels.width);
        let y = (ix as u32 / pixels.width) as f64 / f64::from(pixels.height);
        let slack = 0.005;
        let around = areas.iter().position(|area| {
            let area = area.turned(turns);
            (area.left - slack..area.left + area.width + slack).contains(&x)
                && (area.top - slack..area.top + area.height + slack).contains(&y)
        });
        match around {
            Some(area) => has_ink[area] = true,
            None => return false,
        }
    }
    has_ink.iter().all(|ink| *ink)
}

#[test]
fn a_selection_has_its_text_and_covers_the_ink_line_by_line() {
    let dir = TempDir::new().unwrap();
    let crop = [100, 600, 500, 800];
    for (rotate, crop) in [(0, None), (0, Some(crop)), (90, Some(crop)), (270, None)] {
        let (mut doc, page) = two_lines();
        page_dict(&mut doc, page).set("Rotate", Object::Integer(rotate));
        if let Some(crop) = crop {
            page_dict(&mut doc, page).set("CropBox", rect(crop));
        }
        let file = open(&dir, &mut doc);
        // Where the reader sees the start and the end of the page's text.
        let turns = (rotate / 90) as u8;
        let (from, to) = (TOP_LEFT.turned(turns), BOTTOM_RIGHT.turned(turns));
        let all = file.text_between(0, from, to).unwrap();
        assert_eq!(all.text.trim(), "Hello brave\nnew World", "{rotate}");
        assert_eq!(all.areas.len(), 2, "{rotate}");
        // The user's own turns come on top.
        for turns in 0..4 {
            assert!(
                areas_cover_the_ink(&file, &all.areas, turns),
                "{rotate} {crop:?} {turns}"
            );
        }

        let line = file.find(0, "brave").remove(0);
        let word = file.word_at(0, middle(line[0])).unwrap();
        assert_eq!(word.text.trim(), "brave", "{rotate}");
    }
}

#[test]
fn where_there_is_no_text_nothing_is_selected() {
    let dir = TempDir::new().unwrap();
    let file = open(&dir, &mut two_lines().0);
    assert!(file.word_at(0, BOTTOM_RIGHT).is_none());
    assert!(file.text_between(0, TOP_LEFT, TOP_LEFT).is_none());
    // A page past the end, a scan and a photo.
    assert!(file.text_between(7, TOP_LEFT, BOTTOM_RIGHT).is_none());
    for name in [
        "scanned-pdf/sample-scanned.pdf",
        "corpus/v1/jordan/passport-photo.jpg",
    ] {
        let file = PreviewFile::open(&fixture(name)).unwrap();
        assert!(file.text_between(0, TOP_LEFT, BOTTOM_RIGHT).is_none());
        assert!(file.find(0, "a").is_empty() && file.links(0).is_empty());
    }
}

#[test]
fn search_ignores_capitals_and_line_breaks() {
    let dir = TempDir::new().unwrap();
    let file = open(&dir, &mut two_lines().0);
    let lines = |words| -> Vec<usize> { file.find(0, words).iter().map(Vec::len).collect() };
    assert_eq!(lines("hello"), [1]);
    assert_eq!(lines("  WORLD "), [1]);
    assert_eq!(lines("brave new"), [2]); // one match over two lines
    assert_eq!(lines("l"), [1, 1, 1]);
    // Typed as it is, not as a pattern.
    for nothing in ["", "  ", "h.llo", "(", "goodbye"] {
        assert!(lines(nothing).is_empty(), "{nothing:?}");
    }
}

/// PDFKit counts letters in UTF-16 units, so a match after "é", "£" or "ﬁ" must not shift.
#[test]
fn every_match_in_the_corpus_is_the_word_asked_for() {
    let mut found = 0;
    for entry in std::fs::read_dir(fixture("corpus/v1/jordan")).unwrap() {
        let file = PreviewFile::open(&entry.unwrap().path()).unwrap();
        for area in file.find(0, "exampleford").into_iter().flatten() {
            let word = file.word_at(0, middle(area)).unwrap();
            assert!(word.text.to_lowercase().contains("exampleford"));
            found += 1;
        }
    }
    assert!(found > 20, "{found}");
}

#[test]
fn matches_are_counted_in_utf16_units() {
    let pattern = text::pattern("b").unwrap();
    let ranges = text::utf16_ranges("é😀b £b", &pattern);
    let places: Vec<_> = ranges
        .iter()
        .map(|range| (range.location, range.length))
        .collect();
    assert_eq!(places, [(3, 1), (6, 1)]);
}

fn link(doc: &mut Document, key: &str, value: Object) -> Object {
    let mut link = Dictionary::new();
    link.set("Type", Object::Name(b"Annot".to_vec()));
    link.set("Subtype", Object::Name(b"Link".to_vec()));
    link.set("Rect", rect([150, 690, 300, 730]));
    link.set(key, value);
    Object::Reference(doc.add_object(link))
}

fn action(kind: &str, key: &str, value: Object) -> Object {
    let mut action = Dictionary::new();
    action.set("S", Object::Name(kind.as_bytes().to_vec()));
    action.set(key, value);
    Object::Dictionary(action)
}

/// The targets of these links, put on the first of three pages.
fn targets(links: impl Fn(&mut Document, ObjectId) -> Vec<Object>) -> Vec<String> {
    let dir = TempDir::new().unwrap();
    let mut doc = build_pdf(&[None, None, None]);
    let (first, third) = (doc.get_pages()[&1], doc.get_pages()[&3]);
    let links = links(&mut doc, third);
    page_dict(&mut doc, first).set("Annots", Object::Array(links));
    let file = open(&dir, &mut doc);
    assert!(file.links(1).is_empty());
    let shown = |link: Link| match link.target {
        LinkTarget::Page(page) => format!("page {page}"),
        LinkTarget::Address(address) => address,
    };
    file.links(0).into_iter().map(shown).collect()
}

fn addresses(addresses: &[&str]) -> Vec<String> {
    targets(|doc, _| {
        let action = |address: &&str| action("URI", "URI", Object::string_literal(*address));
        let actions: Vec<Object> = addresses.iter().map(action).collect();
        actions.into_iter().map(|a| link(doc, "A", a)).collect()
    })
}

#[test]
fn web_and_email_links_have_their_full_address() {
    let links = [
        "https://example.com/a?b=1#c",
        "HTTP://example.com/",
        "mailto:someone@example.com?subject=Hi",
    ];
    assert_eq!(addresses(&links), links);
}

#[test]
fn links_of_any_other_kind_do_nothing() {
    let others = ["file:///etc/hosts", "tel:123", "javascript:alert(1)", "x"];
    assert!(addresses(&others).is_empty());
    let other_actions = targets(|doc, _| {
        let app = action("Launch", "F", Object::string_literal("/bin/ls"));
        let script = action("JavaScript", "JS", Object::string_literal("app.alert(1)"));
        vec![link(doc, "A", app), link(doc, "A", script)]
    });
    assert!(other_actions.is_empty(), "{other_actions:?}");
}

#[test]
fn links_inside_the_file_know_their_page() {
    let place = |page: Object| Object::Array(vec![page, Object::Name(b"Fit".to_vec())]);
    let found = targets(|doc, third| {
        let go_to = action("GoTo", "D", place(Object::Reference(third)));
        vec![
            link(doc, "A", go_to),
            link(doc, "Dest", place(Object::Reference(third))),
        ]
    });
    assert_eq!(found, ["page 2", "page 2"]);
    // Damaged ones: no such page, and no place at all.
    let damaged = targets(|doc, _| {
        let nowhere = Object::Reference((9999, 0));
        vec![
            link(doc, "A", action("GoTo", "D", place(nowhere))),
            link(doc, "A", action("GoTo", "D", Object::Null)),
        ]
    });
    assert!(damaged.is_empty(), "{damaged:?}");
}

/// LaTeX and browsers name the place instead of giving the page. The names are in a tree, or
/// in older files in a plain table.
#[test]
fn links_to_a_named_place_know_their_page() {
    for in_a_tree in [true, false] {
        let found = targets(|doc, third| {
            let fit = Object::Name(b"Fit".to_vec());
            let place = Object::Array(vec![Object::Reference(third), fit]);
            let mut table = Dictionary::new();
            if in_a_tree {
                let names = vec![Object::string_literal("here"), place];
                let mut tree = Dictionary::new();
                tree.set("Names", Object::Array(names));
                table.set("Dests", Object::Dictionary(tree));
            } else {
                table.set("here", place);
            }
            let key = if in_a_tree { "Names" } else { "Dests" };
            let catalog = doc.catalog_mut().unwrap();
            catalog.set(key, Object::Dictionary(table));
            let name = if in_a_tree {
                Object::string_literal("here")
            } else {
                Object::Name(b"here".to_vec())
            };
            let go_to = action("GoTo", "D", name.clone());
            vec![link(doc, "Dest", name), link(doc, "A", go_to)]
        });
        assert_eq!(found, ["page 2", "page 2"], "{in_a_tree}");
    }
}

#[test]
fn a_link_is_where_the_reader_sees_it() {
    let dir = TempDir::new().unwrap();
    let (mut doc, page) = two_lines();
    let web = action("URI", "URI", Object::string_literal("https://example.com"));
    let web = link(&mut doc, "A", web);
    page_dict(&mut doc, page).set("Annots", Object::Array(vec![web]));
    page_dict(&mut doc, page).set("Rotate", Object::Integer(90));
    let file = open(&dir, &mut doc);

    let hello = middle(file.find(0, "hello")[0][0]);
    let Area {
        left,
        top,
        width,
        height,
    } = file.links(0)[0].area;
    assert!((left..left + width).contains(&hello.x));
    assert!((top..top + height).contains(&hello.y));
    assert!(height > width); // on its side, as the page is
}
