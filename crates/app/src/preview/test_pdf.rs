//! Small PDFs for the tests that need several pages, or text at a known place; the fixtures
//! have one or two pages.

pub const A4: (u32, u32) = (595, 842);

/// A PDF of empty pages, all of one size in points.
pub fn blank_pdf(pages: usize, (width, height): (u32, u32)) -> String {
    let kids: String = (0..pages)
        .map(|page| format!("{} 0 R ", page + 3))
        .collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!("<< /Type /Pages /Count {pages} /Kids [{kids}] >>"),
    ];
    let page = format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] >>");
    objects.extend(vec![page; pages]);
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
