//! Small PDFs for the tests that need several pages; most fixtures have one or two.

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
    // Long enough that PDFKit wouldn't load all of it from the disk at once.
    let blanks = " ".repeat(4_000_000);
    pdf(
        &pages.map(String::from),
        &format!("{blanks}0 g 120 120 250 150 re f"),
    )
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

    let mut pdf = "%PDF-1.4\n".to_string();
    let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for (ix, object) in objects.iter().enumerate() {
        table += &format!("{:010} 00000 n \n", pdf.len());
        pdf += &format!("{} 0 obj\n{object}\nendobj\n", ix + 1);
    }
    let (start, size) = (pdf.len(), objects.len() + 1);
    pdf + &table + &format!("trailer << /Size {size} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n")
}
