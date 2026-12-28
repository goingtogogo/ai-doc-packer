//! Small PDFs for the tests that need several pages, or text at a known place; the fixtures
//! have one or two pages.

use std::path::{Path, PathBuf};

pub const A4: (u32, u32) = (595, 842);

/// A file in the repo's `fixtures` folder.
pub fn fixture(name: &str) -> PathBuf {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    fixtures.join(name)
}

/// A PDF of empty pages, all of one size in points.
pub fn blank_pdf(pages: usize, (width, height): (u32, u32)) -> String {
    let page = format!("/MediaBox [0 0 {width} {height}]");
    pdf(&vec![page; pages], "")
}

/// Four pages with a black bar near one corner: A4, A3 on its side, A4 turned, A4 cropped.
pub fn mixed_pdf() -> String {
    let pages = [
        "/MediaBox [0 0 595 842]",
        "/MediaBox [0 0 1191 842]",
        "/MediaBox [0 0 595 842] /Rotate 90",
        "/MediaBox [0 0 595 842] /CropBox [100 100 400 500]",
    ];
    pdf(&pages.map(String::from), "0 g 120 120 250 150 re f")
}

/// Two pages; macOS raises an exception when it draws the note on the second one.
pub fn damaged_note_pdf() -> String {
    let note = "/Annots [<< /Type /Annot /Subtype /Ink /Rect [0 0 50 50] /InkList 7 >>]";
    let page = "/MediaBox [0 0 595 842]";
    pdf(&[page.to_string(), format!("{page} {note}")], "")
}

/// `pages` holds each page's own entries; `drawing` is on all of them.
fn pdf(pages: &[String], drawing: &str) -> String {
    let kids: String = (0..pages.len())
        .map(|page| format!("{} 0 R ", page + 4))
        .collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!("<< /Type /Pages /Count {} /Kids [{kids}] >>", pages.len()),
        format!(
            "<< /Length {} >>\nstream\n{drawing}\nendstream",
            drawing.len()
        ),
    ];
    let page = |entries| format!("<< /Type /Page /Parent 2 0 R /Contents 3 0 R {entries} >>");
    objects.extend(pages.iter().map(page));
    write_pdf(&objects)
}

/// An A4 PDF with one line of large text on each page, its letters all equally wide. On the
/// first page there are three links under the text: a web and an email address, and page 3.
pub fn text_pdf(lines: &[&str]) -> String {
    let count = lines.len();
    let first_page = 7;
    let kids: String = (0..count)
        .map(|page| format!("{} 0 R ", first_page + 2 * page))
        .collect();
    let link = |left: u32, action: &str| {
        let (right, start) = (left + 100, "<< /Type /Annot /Subtype /Link");
        format!("{start} /Rect [{left} 500 {right} 550] {action} >>")
    };
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!("<< /Type /Pages /Count {count} /Kids [{kids}] >>"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>".to_string(),
        link(50, "/A << /S /URI /URI (https://example.com/a?b=1) >>"),
        link(200, "/A << /S /URI /URI (mailto:someone@example.com) >>"),
        link(350, &format!("/Dest [{} 0 R /Fit]", first_page + 4)),
    ];
    for (page, line) in lines.iter().enumerate() {
        let links = if page == 0 { "4 0 R 5 0 R 6 0 R" } else { "" };
        let contents = first_page + 2 * page + 1;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Annots [{links}] \
             /Resources << /Font << /F1 3 0 R >> >> /Contents {contents} 0 R >>"
        ));
        let text = format!("BT /F1 40 Tf 50 700 Td ({line}) Tj ET");
        objects.push(format!(
            "<< /Length {} >>\nstream\n{text}\nendstream",
            text.len()
        ));
    }
    write_pdf(&objects)
}

/// Two A4 pages. The first has, from the top: a text box, a tick box, a choice, a text box for
/// at most 3 letters, one for many lines and a tick box that is the only answer of its question.
/// The second has one text box. Each is 200 by 20 points, 50 from the left, 100 apart.
pub fn form_pdf() -> String {
    long_form_pdf(0)
}

/// The same with this many empty pages after it.
pub fn long_form_pdf(empty_pages: usize) -> String {
    let tick = |field: &str, on: &str| {
        format!("{field} /V /Off /AS /Off /AP << /N << /{on} 6 0 R /Off 7 0 R >> >>")
    };
    let boxes = [
        "/FT /Tx /T (name)".to_string(),
        tick("/FT /Btn /T (tick)", "Yes"),
        "/FT /Ch /Ff 131072 /T (choice) /Opt [(red) (green) (blue)]".to_string(),
        "/FT /Tx /T (short) /MaxLen 3".to_string(),
        "/FT /Tx /T (long) /Ff 4096".to_string(),
        tick("/FT /Btn /Ff 49152 /T (answer)", "Yes"),
        "/FT /Tx /T (second)".to_string(),
    ];
    let drawing = |content: &str| {
        format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 20 20] /Resources << >> /Length {} >>\n\
             stream\n{content}\nendstream",
            content.len()
        )
    };
    let page = |boxes: &str| {
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Annots [{boxes}] >>")
    };
    let (first, second) = ("8 0 R 9 0 R 10 0 R 11 0 R 12 0 R 13 0 R", "14 0 R");
    let empty: String = (15..15 + empty_pages)
        .map(|object| format!("{object} 0 R "))
        .collect();
    let mut objects = vec![
        format!(
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{first} {second}] \
             /DA (/Helv 12 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>"
        ),
        format!(
            "<< /Type /Pages /Count {} /Kids [3 0 R 4 0 R {empty}] >>",
            2 + empty_pages
        ),
        page(first),
        page(second),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        drawing("0 g 4 4 12 12 re f"),
        drawing("q Q"),
    ];
    for (ix, entries) in boxes.iter().enumerate() {
        let top = 842 - 100 * (ix % 6 + 1);
        objects.push(format!(
            "<< /Type /Annot /Subtype /Widget /F 4 /Rect [50 {} 250 {top}] {entries} >>",
            top - 20
        ));
    }
    objects.extend((0..empty_pages).map(|_| page("")));
    write_pdf(&objects)
}

/// One page with a signature at `place`, drawn as a black bar.
pub fn signed_pdf(page: &str, place: &str, flags: u32) -> String {
    let look = "/V << /Type /Sig >> /AP << /N 5 0 R >>";
    signature_box(page, place, &format!("/F {flags} {look}"))
}

/// The same with a signature box that nobody has signed.
pub fn unsigned_pdf(page: &str, place: &str) -> String {
    signature_box(page, place, "/F 4")
}

fn signature_box(page: &str, place: &str, entries: &str) -> String {
    let bar = "0 g 0 0 200 20 re f";
    write_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>".to_string(),
        "<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_string(),
        format!("<< /Type /Page /Parent 2 0 R {page} /Annots [4 0 R] >>"),
        format!("<< /Type /Annot /Subtype /Widget /Rect [{place}] /FT /Sig /T (s) {entries} >>"),
        format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 200 20] /Length {} >>\nstream\n{bar}\nendstream",
            bar.len()
        ),
    ])
}

fn write_pdf(objects: &[String]) -> String {
    let mut pdf = "%PDF-1.4\n".to_string();
    let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for (ix, object) in objects.iter().enumerate() {
        table += &format!("{:010} 00000 n \n", pdf.len());
        pdf += &format!("{} 0 obj\n{object}\nendobj\n", ix + 1);
    }
    let (start, size) = (pdf.len(), objects.len() + 1);
    pdf + &table + &format!("trailer << /Size {size} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n")
}
