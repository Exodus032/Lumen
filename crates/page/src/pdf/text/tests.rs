//! Whole files: every cross-reference form, text assembly, links, and
//! malformed input.

use std::io::Write;
use std::sync::Arc;

use super::{Link, OpenError, PageText, Reader, Refusal, SOFT_HYPHEN, Target};

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let head = format!("<< {dict} /Length {} >>\nstream\n", data.len());
    [head.as_bytes(), data, b"\nendstream"].concat()
}

/// Objects 1… of a document whose pages show `contents` in Helvetica (F1).
fn document(contents: &[&str]) -> Vec<Vec<u8>> {
    let kids: Vec<String> = (0..contents.len())
        .map(|i| format!("{} 0 R", 4 + 2 * i))
        .collect();
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} /MediaBox [0 0 200 100]
            /Resources << /Font << /F1 3 0 R >> >> >>",
            kids.join(" "),
            contents.len()
        )
        .into_bytes(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
    ];
    for (i, c) in contents.iter().enumerate() {
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /Contents {} 0 R >>",
                5 + 2 * i
            )
            .into_bytes(),
        );
        objects.push(stream("", c.as_bytes()));
    }
    objects
}

/// Append `objects` numbered from `first`; their offsets.
fn append(out: &mut Vec<u8>, first: usize, objects: &[Vec<u8>]) -> Vec<usize> {
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n", first + i).bytes());
        out.extend(body);
        out.extend(b"\nendobj\n");
    }
    offsets
}

/// A file with a cross-reference table.
fn classic(objects: &[Vec<u8>], trailer: &str) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let offsets = append(&mut out, 1, objects);
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).bytes());
    for o in &offsets {
        out.extend(format!("{o:010} 00000 n \n").bytes());
    }
    out.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R {trailer} >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len() + 1
        )
        .bytes(),
    );
    out
}

/// A file with a cross-reference stream (with an Up predictor) whose
/// non-stream objects are in an object stream.
fn compressed(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.5\n".to_vec();
    let n = objects.len();
    let (packed, table) = (n + 1, n + 2);
    let mut entries = vec![(0u8, 0usize, 255u8)];
    let (mut head, mut body) = (String::new(), Vec::new());
    let mut index = 0;
    for (i, o) in objects.iter().enumerate() {
        if o.ends_with(b"endstream") {
            entries.push((1, append(&mut out, i + 1, std::slice::from_ref(o))[0], 0));
        } else {
            head += &format!("{} {} ", i + 1, body.len());
            body.extend(o);
            body.push(b' ');
            entries.push((2, packed, index));
            index += 1;
        }
    }
    let dict = format!(
        "/Type /ObjStm /N {index} /First {} /Filter /FlateDecode",
        head.len()
    );
    let data = deflate(&[head.as_bytes(), &body].concat());
    entries.push((1, append(&mut out, packed, &[stream(&dict, &data)])[0], 0));
    entries.push((1, out.len(), 0));
    let mut rows = Vec::new();
    let mut last = [0u8; 4];
    for (kind, a, b) in entries {
        let row = [kind, (a >> 8) as u8, a as u8, b];
        rows.push(2);
        rows.extend(row.iter().zip(last).map(|(x, y)| x.wrapping_sub(y)));
        last = row;
    }
    let dict = format!(
        "/Type /XRef /Size {} /W [1 2 1] /Root 1 0 R /Filter /FlateDecode
        /DecodeParms << /Predictor 12 /Columns 4 >>",
        table + 1
    );
    let at = append(&mut out, table, &[stream(&dict, &deflate(&rows))])[0];
    out.extend(format!("startxref\n{at}\n%%EOF").bytes());
    out
}

fn read(bytes: Vec<u8>) -> Vec<PageText> {
    let Ok(mut r) = Reader::open(Arc::new(bytes), "") else {
        return Vec::new();
    };
    (0..r.pages.len()).map(|i| r.page(i)).collect()
}

fn string(page: &PageText) -> String {
    page.chars.iter().map(|c| c.ch).collect()
}

fn strings(bytes: Vec<u8>) -> Vec<String> {
    read(bytes).iter().map(string).collect()
}

const TWO: [&str; 2] = [
    "BT /F1 10 Tf 20 50 Td (Hello) Tj ET",
    "BT /F1 10 Tf 20 50 Td (World) Tj ET",
];

#[test]
fn every_cross_reference_form_is_read() {
    let expected = ["Hello", "World"];
    let objects = document(&TWO);
    assert_eq!(strings(classic(&objects, "")), expected);
    assert_eq!(strings(compressed(&objects)), expected);

    // Junk before the header moves every offset.
    let shifted = [b"junk\n", classic(&objects, "").as_slice()].concat();
    assert_eq!(strings(shifted), expected);

    // An incremental update replaces the second page's content.
    let mut updated = classic(&objects, "");
    let previous = updated.windows(5).position(|w| w == b"xref\n").unwrap();
    let new = stream("", b"BT /F1 10 Tf 20 50 Td (Update) Tj ET");
    let at = append(&mut updated, 7, &[new])[0];
    let xref = updated.len();
    updated.extend(
        format!(
            "xref\n7 1\n{at:010} 00000 n \ntrailer\n<< /Size 8 /Root 1 0 R /Prev {previous} >>
            startxref\n{xref}\n%%EOF"
        )
        .bytes(),
    );
    assert_eq!(strings(updated), ["Hello", "Update"]);

    // A hybrid file: the font is only in the cross-reference stream.
    let mut hybrid = b"%PDF-1.5\n".to_vec();
    let mut offsets = append(&mut hybrid, 1, &objects);
    let rows = [1, (offsets[2] >> 8) as u8, offsets[2] as u8, 0];
    let table = stream("/Type /XRef /Size 9 /W [1 2 1] /Index [3 1]", &rows);
    let stream_at = append(&mut hybrid, 8, &[table])[0];
    offsets[2] = 0;
    let xref = hybrid.len();
    hybrid.extend(b"xref\n0 3\n0000000000 65535 f \n");
    for o in &offsets[..2] {
        hybrid.extend(format!("{o:010} 00000 n \n").bytes());
    }
    hybrid.extend(b"4 4\n");
    for o in &offsets[3..] {
        hybrid.extend(format!("{o:010} 00000 n \n").bytes());
    }
    hybrid.extend(
        format!("trailer << /Size 9 /Root 1 0 R /XRefStm {stream_at} >>\nstartxref\n{xref}\n%%EOF")
            .bytes(),
    );
    assert_eq!(strings(hybrid), expected);
}

#[test]
fn damaged_cross_references_are_rebuilt() {
    let objects = document(&TWO);
    for file in [classic(&objects, ""), compressed(&objects)] {
        // No `startxref`.
        let end = file.windows(9).rposition(|w| w == b"startxref").unwrap();
        assert_eq!(strings(file[..end].to_vec()), ["Hello", "World"]);
        // It points nowhere.
        let mut wrong = file[..end].to_vec();
        wrong.extend(b"startxref\n7\n%%EOF");
        assert_eq!(strings(wrong), ["Hello", "World"]);
    }
    // Wrong offsets and a wrong /Length.
    let mut file = classic(&objects, "");
    let table = file.windows(5).position(|w| w == b"xref\n").unwrap();
    for b in &mut file[table + 30..table + 150] {
        if *b == b'1' {
            *b = b'2';
        }
    }
    let text = String::from_utf8(file).unwrap();
    let text = text.replace("/Length 35", "/Length 99");
    assert_eq!(strings(text.into_bytes()), ["Hello", "World"]);
}

#[test]
fn foreign_files_have_no_text() {
    let objects = document(&TWO);
    let locked = classic(&objects, "/Encrypt << /Filter /Standard /V 1 >>");
    assert_eq!(
        Reader::open(Arc::new(locked), "").err(),
        Some(OpenError::Encrypted(Refusal::Unsupported))
    );
    for junk in [&b""[..], b"%PDF-1.4 /Page /Page", b"not a pdf"] {
        assert_eq!(
            Reader::open(Arc::new(junk.to_vec()), "").err(),
            Some(OpenError::NoPdf)
        );
    }
    // A page of pictures only.
    let image = document(&["q 200 0 0 100 0 0 cm /Im1 Do Q BI /W 1 /H 1 ID x EI"]);
    assert_eq!(strings(classic(&image, "")), [""]);
}

/// The same document by other programs, with revisions 2 (RC4, 40 bits), 3
/// (RC4, 128 bits), 4 (AES-128, in object streams), 5 and 6 (AES-256).
const ENCRYPTED: [&[u8]; 5] = [
    include_bytes!("fixtures/r2.pdf"),
    include_bytes!("fixtures/r3.pdf"),
    include_bytes!("fixtures/r4.pdf"),
    include_bytes!("fixtures/r5.pdf"),
    include_bytes!("fixtures/r6.pdf"),
];

#[test]
fn encrypted_files_open_with_either_password() {
    for bytes in ENCRYPTED {
        let bytes = Arc::new(bytes.to_vec());
        for password in ["user", "owner"] {
            let mut r = Reader::open(bytes.clone(), password).unwrap();
            let page = r.page(0);
            assert_eq!(string(&page), "Secret");
            // Strings are encrypted too.
            assert_eq!(
                page.links[0].target,
                Target::Url("https://example.com/a".into())
            );
        }
        for wrong in ["", "User", "a much longer password than any algorithm pads"] {
            assert_eq!(
                Reader::open(bytes.clone(), wrong).err(),
                Some(OpenError::Encrypted(Refusal::Password))
            );
        }
        // Damaged anywhere: no panic, and never without the password.
        for i in (0..bytes.len()).step_by(7) {
            let mut changed = bytes.to_vec();
            changed[i] ^= 0x15;
            if let Ok(mut r) = Reader::open(Arc::new(changed), "user") {
                r.page(0);
            }
        }
    }
}

/// `bytes` with what the reader wants appended for Windows' renderer, and
/// whether it needs the password.
fn repaired(bytes: &[u8], password: &str) -> (Vec<u8>, bool) {
    let r = Reader::open(Arc::new(bytes.to_vec()), password).unwrap();
    let (_, update, needs_password) = r.updates(false, false);
    ([bytes, &update].concat(), needs_password)
}

#[test]
fn repairs_make_files_other_readers_open() {
    // Revision 6 becomes 5 with an empty password; the others stay.
    let (file, needs_password) = repaired(ENCRYPTED[4], "owner");
    assert!(!needs_password);
    let mut r = Reader::open(Arc::new(file), "").unwrap();
    assert_eq!(r.file.security().unwrap().revision, 5);
    assert_eq!(string(&r.page(0)), "Secret");
    assert_eq!(repaired(ENCRYPTED[3], "user"), (ENCRYPTED[3].to_vec(), true));

    // Lost cross-reference data is written again, for either form.
    let objects = document(&TWO);
    let sound = classic(&objects, "");
    assert_eq!(repaired(&sound, "").0, sound);
    for file in [sound, compressed(&objects)] {
        let end = file.windows(9).rposition(|w| w == b"startxref").unwrap();
        let (fixed, _) = repaired(&file[..end], "");
        let r = Reader::open(Arc::new(fixed.clone()), "").unwrap();
        assert!(r.file.sound());
        assert_eq!(strings(fixed), ["Hello", "World"]);
    }
}

/// The text of a page showing `codes` (hexadecimal) in a composite font.
fn composite(encoding: &str, ordering: &str, codes: &str) -> PageText {
    let mut objects = document(&[&format!("BT /F1 10 Tf 10 50 Td <{codes}> Tj ET")]);
    objects[2] = format!(
        "<< /Type /Font /Subtype /Type0 /BaseFont /X /Encoding /{encoding}
        /DescendantFonts [<< /Type /Font /Subtype /CIDFontType0 /DW 1000 /W [34 [600] 264 [500]]
        /CIDSystemInfo << /Registry (Adobe) /Ordering ({ordering}) /Supplement 2 >> >>] >>"
    )
    .into_bytes();
    read(classic(&objects, "")).remove(0)
}

#[test]
fn predefined_cmaps_and_collections_have_text() {
    let text = |encoding, ordering, codes| string(&composite(encoding, ordering, codes));
    assert_eq!(text("Identity-H", "Japan1", "0022034B04B0"), "Aあ一");
    assert_eq!(text("Identity-H", "GB1", "002211CF"), "A中");
    assert_eq!(text("Identity-H", "Korea1", "0022043E"), "A가");
    assert_eq!(text("90ms-RKSJ-H", "Japan1", "93FA967B41"), "日本A");
    assert_eq!(text("H", "Japan1", "467C4B5C"), "日本");
    assert_eq!(text("GBK-EUC-H", "GB1", "D6D061"), "中a");
    assert_eq!(text("UniCNS-UTF16-H", "CNS1", "4E2D0041"), "中A");
    // Widths go by CID: `A` is proportional in one, half-width in the other.
    let width = |encoding, codes| {
        let c = composite(encoding, "Japan1", codes).chars[0];
        (f64::from(c.x1 - c.x0) / 65_535.0 * 200.0 * 100.0).round() as i32
    };
    assert_eq!(width("UniJIS-UTF16-H", "0041"), 600);
    assert_eq!(width("90ms-RKSJ-H", "41"), 500);
    assert_eq!(width("90msp-RKSJ-H", "41"), 600);
}

/// The text of one page showing `content`.
fn shown(content: &str) -> String {
    strings(classic(&document(&[content]), "")).remove(0)
}

#[test]
fn gaps_become_spaces_lines_and_joined_words() {
    // Adjustments: small ones kern, wide ones separate words.
    assert_eq!(
        shown("BT /F1 10 Tf 9 50 Td [(W) 80 (ord) -300 (gap)] TJ ET"),
        "Word gap"
    );
    // Runs of a line drawn in another order; next lines by T* and '.
    assert_eq!(
        shown(
            "BT /F1 10 Tf 12 TL 60 80 Td (second) Tj -40 0 Td (first) Tj T* (third) Tj (fourth) ' ET"
        ),
        "first second\nthird\nfourth"
    );
    // A hyphenated word goes on in the next line.
    let text =
        shown("BT /F1 10 Tf 12 TL 20 80 Td (atten-) Tj (tion is) ' (well-) ' (- known) ' ET");
    assert_eq!(text, format!("atten{SOFT_HYPHEN}tion is\nwell-\n- known"));
    // Spaced-out letters are one word; drawn twice (bold) they are one too.
    assert_eq!(
        shown("BT /F1 10 Tf 3 Tc 20 50 Td (wide) Tj 0.2 0 Td (wide) Tj ET"),
        "wide"
    );
    // Replacement text.
    assert_eq!(
        shown(
            "BT /F1 10 Tf 20 50 Td (a) Tj /Span << /ActualText (xyz) >> BDC (b) Tj (c) Tj EMC (d) Tj ET"
        ),
        "axyzd"
    );
}

#[test]
fn boxes_cover_the_glyphs() {
    let page = &read(classic(
        &document(&["BT /F1 10 Tf 20 50 Td (Hi) Tj ET"]),
        "",
    ))[0];
    let share = |v: u16| f64::from(v) / 65_535.0;
    let (h, i) = (page.chars[0], page.chars[1]);
    // Helvetica's H is 0.722 em wide; the page is 200 × 100.
    assert!((share(h.x0) * 200.0 - 20.0).abs() < 0.01);
    assert!((share(h.x1) * 200.0 - 27.22).abs() < 0.01);
    assert_eq!(h.x1, i.x0);
    // From the ascent to the descent, from the top.
    assert!((share(h.y0) * 100.0 - (50.0 - 7.18)).abs() < 0.01);
    assert!((share(h.y1) * 100.0 - (50.0 + 2.07)).abs() < 0.01);

    // Turned pages: positions as shown.
    let mut objects = document(&["BT /F1 10 Tf 20 50 Td (Hi) Tj ET"]);
    objects[3] = b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Rotate 90
        /CropBox [10 20 110 100] >>"
        .to_vec();
    let page = &read(classic(&objects, ""))[0];
    let h = page.chars[0];
    // The crop box's 100 × 80 show as 80 × 100; the text runs down.
    assert!((share(h.y0) * 100.0 - 10.0).abs() < 0.01);
    assert!((share(h.x0) * 80.0 - (30.0 - 2.07)).abs() < 0.01);
}

#[test]
fn composite_fonts_and_forms_are_read() {
    let mut objects = document(&["/Fm1 Do"]);
    objects[3] = b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R
        /Resources << /XObject << /Fm1 6 0 R >> >> >>"
        .to_vec();
    objects.push(stream(
        "/Type /XObject /Subtype /Form /Matrix [2 0 0 2 0 0]
        /Resources << /Font << /F2 7 0 R >> /XObject << /Fm1 6 0 R /Fm2 6 0 R >> >>",
        // It also draws itself.
        b"BT /F2 5 Tf 10 20 Td <000100020001> Tj ET /Fm1 Do /Fm2 Do",
    ));
    objects.push(
        b"<< /Type /Font /Subtype /Type0 /BaseFont /X /Encoding /Identity-H
        /DescendantFonts [8 0 R] /ToUnicode 9 0 R >>"
            .to_vec(),
    );
    objects.push(
        b"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /X /DW 500 /W [1 [600] 2 2 700] >>"
            .to_vec(),
    );
    objects.push(stream(
        "/Filter /ASCIIHexDecode",
        b"626567696e6266636861723c303030313e3c304631303e3c303030323e3c303036363030363930303636333e656e646266636861723e",
    ));
    let page = &read(classic(&objects, ""))[0];
    assert_eq!(string(page), "\u{F10}\u{66}\u{69}\u{66}\u{F10}");
    // Three letters share the 0.7 em glyph; the form doubles its size.
    let x = |i: usize| f64::from(page.chars[i].x0) / 65_535.0 * 200.0;
    assert!((x(0) - 20.0).abs() < 0.01 && (x(1) - 26.0).abs() < 0.01);
    assert!((x(2) - x(1) - 7.0 / 3.0).abs() < 0.01 && (x(4) - 33.0).abs() < 0.01);
}

#[test]
fn links_have_their_targets() {
    let mut objects = document(&["", ""]);
    objects[0] = b"<< /Type /Catalog /Pages 2 0 R /Names << /Dests 8 0 R >> >>".to_vec();
    objects[3] = b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Annots [
        << /Subtype /Link /Rect [0 0 100 50] /A << /S /URI /URI (https://example.com/a) >> >>
        << /Subtype /Link /Rect [100 100 0 50] /Dest [6 0 R /XYZ null 75 null] >>
        << /Subtype /Link /Rect [0 0 1 1] /A << /S /GoTo /D (chapter) >> >>
        << /Subtype /Link /Rect [0 0 1 1] /A << /S /GoTo /D (missing) >> >>
        << /Subtype /Link /Rect [0 0 1 1] /A << /S /Launch /F (calc.exe) >> >>
        << /Subtype /Text /Rect [0 0 1 1] >> ] >>"
        .to_vec();
    objects.push(
        b"<< /Kids [ << /Limits [(a) (b)] /Names [(a) [4 0 R]] >>
        << /Limits [(c) (d)] /Names [(chapter) << /D [6 0 R /FitH 25] >>] >> ] >>"
            .to_vec(),
    );
    let page = &read(classic(&objects, ""))[0];
    let half = 32_768;
    assert_eq!(
        page.links[0],
        Link {
            x0: 0,
            x1: half,
            y0: half,
            y1: 65_535,
            target: Target::Url("https://example.com/a".into())
        }
    );
    let targets: Vec<&Target> = page.links[1..].iter().map(|l| &l.target).collect();
    assert_eq!(
        targets,
        [
            &Target::Page {
                index: 1,
                top: 16_384
            },
            &Target::Page {
                index: 1,
                top: 49_151
            }
        ]
    );
}

#[test]
fn malformed_files_terminate() {
    let objects = document(&TWO);
    let mut files = vec![classic(&objects, ""), compressed(&objects)];
    // Cycles: a page tree that contains itself, a font that is itself, a
    // stream whose length is itself, sections that follow themselves.
    let mut cyclic = objects.clone();
    cyclic[1] = b"<< /Type /Pages /Kids [2 0 R 4 0 R 4 0 R 2 0 R] /Parent 2 0 R >>".to_vec();
    cyclic[2] = b"3 0 R".to_vec();
    cyclic[4] = b"<< /Length 5 0 R /Filter 5 0 R >> stream\nBT (x) Tj ET\nendstream".to_vec();
    files.push(classic(&cyclic, "/Prev 9 /XRefStm 9"));
    // Huge counts.
    let mut huge = objects.clone();
    huge[2] = b"<< /Type /Font /Subtype /Type0 /DescendantFonts [<< /W [0 4294967295 1
        5 [1 2] 99999999999 1 1] >>] /Encoding /Identity-V >>"
        .to_vec();
    huge.push(stream("/Type /ObjStm /N 99999999 /First 99999999", b"1 0"));
    let file = classic(&huge, "");
    files.push(file.clone());
    let text = String::from_utf8(file).unwrap();
    files.push(text.replace("0 9\n", "0 999999999\n").into_bytes());
    files.push(
        text.replace("0 0 200 100", "0 0 1e99 1e-99")
            .replace("20 50 Td", "1e300 1e300 Td 1e300 0 0 1e300 0 0 cm")
            .into_bytes(),
    );
    for file in files {
        read(file.clone());
        // Cut anywhere, and with any byte overwritten.
        for i in (0..file.len()).step_by(3) {
            read(file[..i].to_vec());
            let mut changed = file.clone();
            changed[i] = b'9';
            read(changed);
        }
    }
}

#[test]
fn small_files_cannot_ask_for_much() {
    let page = |content: &[u8]| {
        let mut objects = document(&[""]);
        objects[3] = b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Resources <<
            /Font << /F1 3 0 R /F2 6 0 R >> /Properties << /P 7 0 R >> >> >>"
            .to_vec();
        objects[4] = stream("/Filter /FlateDecode", &deflate(content));
        objects.push(
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 8 0 R >>".to_vec(),
        );
        objects.push(format!("<< /ActualText ({}) >>", "x".repeat(100_000)).into_bytes());
        let many = "0061".repeat(64);
        objects.push(stream(
            "",
            format!("1 beginbfchar <61> <{many}> endbfchar").as_bytes(),
        ));
        read(classic(&objects, "")).remove(0)
    };
    let most = 1 << 20;
    // One replacement text used over and over.
    let text = page(&b"/F1 1 Tf /Span /P BDC 0 -9 Td (a) Tj EMC ".repeat(20_000));
    assert!((4096..=most).contains(&text.chars.len()));
    // One long string, and one whose codes stand for 64 letters each.
    let long = |font: &str| {
        let head = format!("BT /{font} 1 Tf (");
        [head.as_bytes(), &[b'a'; 700_000], b") Tj ET"].concat()
    };
    assert_eq!(page(&long("F1")).chars.len(), (1 << 19) + 1);
    assert!((1 << 19..most + 64).contains(&page(&long("F2")).chars.len()));
    // A line drawn from its end, letter by letter.
    let mut back = String::from("BT /F1 1 Tf ");
    for i in (0..60_000).rev() {
        back += &format!("1 0 0 1 {i} 50 Tm (a) Tj ");
    }
    assert!(page(back.as_bytes()).chars.len() >= 60_000);
}

#[test]
fn a_page_without_work_left_spoils_no_other() {
    let file = classic(&document(&TWO), "");
    let mut r = Reader::open(Arc::new(file), "").unwrap();
    r.file.begin();
    assert!(!r.file.charge(usize::MAX));
    let content = super::object::Obj::Ref(7);
    assert!(r.file.resolve(&content).stream().is_none());
    assert_eq!(string(&r.page(1)), "World");
}
