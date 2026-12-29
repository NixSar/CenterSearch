use std::io::Write;

use super::*;

fn asks() -> Asks<'static> {
    Asks {
        stop: &|| false,
        step: &|| {},
    }
}

fn text_of(bytes: &[u8], ending: &str) -> Result<(String, bool), String> {
    read(bytes, ending, 10_000, &mut None, &asks()).map(Text::done)
}

fn found(bytes: &[u8], ending: &str) -> String {
    let (text, cut) = text_of(bytes, ending).unwrap();
    assert!(!cut);
    text
}

/// A zip file without compression.
fn zip(files: &[(&str, &str)]) -> Vec<u8> {
    let (mut out, mut list) = (Vec::new(), Vec::new());
    for (name, contents) in files {
        let at = out.len() as u32;
        let mut about = Vec::new();
        about.extend(20u16.to_le_bytes());
        about.extend([0; 8]);
        about.extend(crc(contents.as_bytes()).to_le_bytes());
        about.extend((contents.len() as u32).to_le_bytes());
        about.extend((contents.len() as u32).to_le_bytes());
        about.extend((name.len() as u16).to_le_bytes());
        about.extend([0; 2]);
        out.extend(b"PK\x03\x04");
        out.extend(&about);
        out.extend(name.as_bytes());
        out.extend(contents.as_bytes());
        list.extend(b"PK\x01\x02\x14\x00");
        list.extend(&about);
        list.extend([0; 10]);
        list.extend(at.to_le_bytes());
        list.extend(name.as_bytes());
    }
    let (at, count) = (out.len() as u32, files.len() as u16);
    out.extend(&list);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(count.to_le_bytes());
    out.extend(count.to_le_bytes());
    out.extend((list.len() as u32).to_le_bytes());
    out.extend(at.to_le_bytes());
    out.extend([0; 2]);
    out
}

fn crc(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |sum, b| {
        (0..8).fold(sum ^ u32::from(*b), |sum, _| {
            (sum >> 1) ^ (0xEDB8_8320 & (sum & 1).wrapping_neg())
        })
    })
}

fn docx(body: &str) -> Vec<u8> {
    zip(&[
        (
            "[Content_Types].xml",
            r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
        ),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
        ),
        (
            "word/document.xml",
            &format!(
                r#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}</w:body></w:document>"#
            ),
        ),
    ])
}

fn paragraph(text: &str) -> String {
    format!(r#"<w:p><w:r><w:t xml:space="preserve">{text}</w:t></w:r></w:p>"#)
}

#[test]
fn a_word_document_gives_its_paragraphs_and_the_rows_of_its_tables() {
    let cell = |text| format!("<w:tc>{}</w:tc>", paragraph(text));
    let body = format!(
        "{}{}<w:tbl><w:tr>{}{}</w:tr><w:tr>{}{}</w:tr></w:tbl>",
        paragraph("Annual *report* &amp; more"),
        // A word whose looks change in the middle stays one word.
        "<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>In</w:t></w:r><w:r><w:t>voice</w:t></w:r></w:p>",
        cell("Paper"),
        cell("12"),
        cell("Ink"),
        cell("7"),
    );
    assert_eq!(
        found(&docx(&body), "docx"),
        "Annual *report* & more\nInvoice\nPaper\t12\nInk\t7"
    );
    // The contents count, not the name.
    assert_eq!(found(&docx(&paragraph("Bill")), "doc"), "Bill");
}

#[test]
fn a_spreadsheet_gives_its_rows() {
    let sheet = zip(&[
        (
            "[Content_Types].xml",
            r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#,
        ),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Costs" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Paper</t></is></c><c r="B1"><v>12</v></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>Ink</t></is></c><c r="B2"><v>7</v></c></row></sheetData></worksheet>"#,
        ),
    ]);
    let text = found(&sheet, "xlsx");
    assert!(text.contains("Paper\t12\nInk\t7"), "{text:?}");
}

#[test]
fn an_open_document_and_rtf_give_their_text() {
    let odt = zip(&[
        ("mimetype", "application/vnd.oasis.opendocument.text"),
        (
            "META-INF/manifest.xml",
            r#"<?xml version="1.0"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.text"/><manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/></manifest:manifest>"#,
        ),
        (
            "content.xml",
            r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:p>Señor Müller</text:p><text:p>second</text:p></office:text></office:body></office:document-content>"#,
        ),
    ]);
    assert_eq!(found(&odt, "odt"), "Señor Müller\nsecond");
    let rtf = br"{\rtf1\ansi\ansicpg1250 Annual \b report\b0\par Second line\par}";
    assert_eq!(found(rtf, "rtf"), "Annual report\nSecond line");
    assert_eq!(found(rtf, "doc"), "Annual report\nSecond line");
}

#[test]
fn a_page_gives_what_a_browser_shows() {
    let page = "<!DOCTYPE html><html><head><title>Bills &amp; more</title>\
        <style>p { color: red }</style><script>if (a < b) { x('</p>') }</script></head>\
        <body><!-- hidden <p>no</p> --><h1>In<b>voice</b>  2048</h1>\n\
        <p title='a > b'>Caf&eacute;, caf&#233;,\n caf&#xE9; &unknown; 3 < 4</p>\
        <table><tr><td>Paper</td><td>12</td></tr><tr><td>Ink<td>7</table>\
        <img src=a.png alt=\"The logo\"><br>one<br/>two<pre>a\n  b</pre>&#150;</body></html>";
    assert_eq!(
        found(page.as_bytes(), "html"),
        "Bills & more\nInvoice 2048\nCafé, café, café &unknown; 3 < 4\n\
         Paper\t12\nInk\t7\nThe logo\none\ntwo\na\n  b\n–"
    );
    // Saved by a program under the name of a spreadsheet.
    assert_eq!(found(b"\r\n<table><tr><td>Ink</table>", "xls"), "Ink");
    for broken in [
        "<",
        "</",
        "<p",
        "<!--",
        "<p title=\"",
        "a<script>b",
        "&",
        "&#;",
    ] {
        text_of(broken.as_bytes(), "html").unwrap();
    }
}

#[test]
fn a_page_is_read_in_the_encoding_it_names() {
    let body = "Žlutá loďka";
    let page = format!("<meta charset=\"windows-1250\"><p>{body}");
    let (old, _, _) = encoding_rs::WINDOWS_1250.encode(&page);
    assert_eq!(found(&old, "htm"), body);
    assert_eq!(found(page.as_bytes(), "htm"), body);
}

#[test]
fn the_names_of_characters_are_in_order() {
    assert_eq!(
        found(b"&AElig;&zwnj;&yuml;&hearts;&Zeta;", "html"),
        "Æ\u{200c}ÿ♥Ζ"
    );
}

#[test]
fn text_files_are_taken_as_they_are() {
    assert_eq!(
        found(b"# Title\r\n\r\n*one*\x0c\x1b\r\n", "md"),
        "# Title\n\n*one*"
    );
    assert_eq!(found(b"Paper;12\r\nInk;7\r\n", "csv"), "Paper;12\nInk;7");
    let (old, _, _) = encoding_rs::WINDOWS_1250.encode("Žlutá loďka pluje po řece.");
    assert_eq!(found(&old, "log"), "Žlutá loďka pluje po řece.");
    assert_eq!(found(b"", "txt"), "");
}

#[test]
fn text_over_the_limit_is_cut_between_two_characters() {
    let (text, cut) = text_of("ž".repeat(20_000).as_bytes(), "txt").unwrap();
    assert!(cut && text == "ž".repeat(5_000));
    let (text, cut) = text_of(&[b'a'; 10_000], "txt").unwrap();
    assert!(!cut && text.len() == 10_000);
    let long = "word ".repeat(3_000);
    let (text, cut) = text_of(&docx(&paragraph(&long)), "docx").unwrap();
    assert!(cut && text.len() <= 10_000 && long.starts_with(&text));
    assert!(text_of(format!("<p>{long}").as_bytes(), "html").unwrap().1);
}

#[test]
fn what_cannot_be_read_says_why() {
    let why = |bytes: &[u8], ending| text_of(bytes, ending).unwrap_err();
    assert_eq!(why(b"MZ\0\0\0", "log"), "The file contains no text.");
    assert_eq!(why(b"MZ\0\0\0", "docx"), DAMAGED);
    let whole = docx(&paragraph("Bill"));
    // However a file is cut or changed, the program goes on.
    let mut changed = whole.clone();
    for at in (0..whole.len()).step_by(7) {
        let _ = text_of(&whole[..at], "docx");
        changed[at] ^= 0x55;
        let _ = text_of(&changed, "docx");
    }
}

/// A PDF of one-line pages.
fn pdf_file(pages: &[&str]) -> Vec<u8> {
    let mut parts = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        String::new(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    let mut kids = String::new();
    for text in pages {
        let page = parts.len() + 1;
        kids += &format!("{page} 0 R ");
        parts.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 200] /Contents {} 0 R /Resources << /Font << /F1 3 0 R >> >> >>",
            page + 1
        ));
        let draw = format!("BT /F1 18 Tf 20 100 Td ({text}) Tj ET");
        let length = draw.len();
        parts.push(format!("<< /Length {length} >>\nstream\n{draw}\nendstream"));
    }
    let count = pages.len();
    parts[1] = format!("<< /Type /Pages /Kids [{kids}] /Count {count} >>");
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut places = Vec::new();
    for (n, part) in parts.iter().enumerate() {
        places.push(out.len());
        write!(out, "{} 0 obj\n{part}\nendobj\n", n + 1).unwrap();
    }
    let table = out.len();
    let size = parts.len() + 1;
    write!(out, "xref\n0 {size}\n0000000000 65535 f \n").unwrap();
    for place in places {
        writeln!(out, "{place:010} 00000 n ").unwrap();
    }
    write!(
        out,
        "trailer << /Size {size} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n"
    )
    .unwrap();
    out
}

#[test]
fn a_pdf_gives_the_text_of_its_pages() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../../third_party/pdfium/bin");
    let folder = std::path::Path::new(folder);
    let folder = if folder.exists() {
        folder.to_owned()
    } else {
        folder.with_file_name("lib")
    };
    let mut library = Some(pdf::Library::at(&folder).unwrap());
    let file = pdf_file(&["Annual report", "", "Page three"]);
    let mut pages = |limit, asks: &Asks| read(&file, "pdf", limit, &mut library, asks);
    let whole = pages(1000, &asks()).unwrap().done();
    assert_eq!(whole, ("Annual report\nPage three".into(), false));
    assert_eq!(pages(6, &asks()).unwrap().done(), ("Annual".into(), true));
    let steps = std::cell::Cell::new(0);
    let counted = Asks {
        stop: &|| false,
        step: &|| steps.set(steps.get() + 1),
    };
    pages(1000, &counted).unwrap();
    assert_eq!(steps.get(), 3, "one for each page");
    let stopped = Asks {
        stop: &|| true,
        step: &|| {},
    };
    assert!(pages(1000, &stopped).is_err());
    assert!(read(&file[..300], "pdf", 100, &mut library, &asks()).is_err());
    // 2,000 pages are read of one document.
    for (count, more) in [(2000, false), (2001, true)] {
        let long = pdf_file(&vec!["x"; count]);
        let (text, cut) = read(&long, "pdf", 100_000, &mut library, &asks())
            .unwrap()
            .done();
        assert_eq!((text.lines().count(), cut), (2000, more));
    }
}

#[test]
fn deeply_nested_documents_do_not_end_the_program() {
    for deep in [300, 3_000, 100_000] {
        read_nested(deep);
    }
}

fn read_nested(deep: usize) {
    let nested = |open: &str, inside: &str, close: &str| {
        format!("{}{inside}{}", open.repeat(deep), close.repeat(deep))
    };
    let table = nested(
        "<w:tbl><w:tr><w:tc>",
        &paragraph("deep"),
        "</w:tc></w:tr></w:tbl>",
    );
    let link = nested(
        "<w:hyperlink>",
        "<w:r><w:t>deep</w:t></w:r>",
        "</w:hyperlink>",
    );
    let open = |body: String| {
        let content = format!(
            r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text>{body}</office:text></office:body></office:document-content>"#
        );
        zip(&[
            ("mimetype", "application/vnd.oasis.opendocument.text"),
            ("content.xml", &content),
        ])
    };
    let list = nested(
        "<text:list><text:list-item>",
        "<text:p>deep</text:p>",
        "</text:list-item></text:list>",
    );
    let span = nested("<text:span>", "deep", "</text:span>");
    let rtf = format!("{{\\rtf1 {}}}", nested("{", "deep", "}"));
    let page = nested("<div><blockquote>", "deep", "</blockquote></div>");
    for (bytes, ending) in [
        (docx(&table), "docx"),
        (docx(&format!("<w:p>{link}</w:p>")), "docx"),
        (open(list), "odt"),
        (open(format!("<text:p>{span}</text:p>")), "odt"),
        (rtf.into_bytes(), "rtf"),
        (page.into_bytes(), "html"),
    ] {
        let _ = text_of(&bytes, ending);
    }
}
