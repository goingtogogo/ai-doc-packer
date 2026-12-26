//! A small PDF for the tests that need several pages; the fixtures have one or two.

use std::path::Path;

use objc2::AnyThread as _;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSData, NSDictionary, NSNumber, NSString};
use objc2_pdf_kit::{
    PDFDocument, PDFDocumentAccessPermissionsOption, PDFDocumentOwnerPasswordOption,
};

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

    let mut pdf = "%PDF-1.4\n".to_string();
    let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for (ix, object) in objects.iter().enumerate() {
        table += &format!("{:010} 00000 n \n", pdf.len());
        pdf += &format!("{} 0 obj\n{object}\nendobj\n", ix + 1);
    }
    let (start, size) = (pdf.len(), objects.len() + 1);
    pdf + &table + &format!("trailer << /Size {size} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n")
}

/// Writes a PDF anyone can open, but whose author turned printing off.
pub fn pdf_that_must_not_be_printed(path: &Path) {
    let pdf = NSData::with_bytes(blank_pdf(2, A4).as_bytes());
    let password = NSString::from_str("owner");
    let nothing_allowed = NSNumber::new_u32(0);
    let values: [&AnyObject; 2] = [&password, &nothing_allowed];
    // SAFETY: reads constants, and each option has the type PDFKit documents for it.
    unsafe {
        let options = [
            PDFDocumentOwnerPasswordOption,
            PDFDocumentAccessPermissionsOption,
        ];
        let options = NSDictionary::from_slices(&options, &values);
        let document = PDFDocument::initWithData(PDFDocument::alloc(), &pdf).unwrap();
        let path = NSString::from_str(path.to_str().unwrap());
        assert!(document.writeToFile_withOptions(&path, Some(&options)));
    }
}
