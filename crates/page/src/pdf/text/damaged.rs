//! Damaged documents: opening, every page, the overview and what is written
//! back for Windows' renderer end in time and memory bounds.

use std::sync::Arc;

use lumen_damage::{Check, Meter};

use super::Reader;
use super::font::read_cff;
use super::forms::{Edits, Value};
use super::tests::{ENCRYPTED, classic, compressed, deflate, document, stream};

#[global_allocator]
static METER: Meter = Meter;

/// The PDF worker's stack.
const STACK: usize = 1024;

/// A document with fields, links, an outline, a form and embedded fonts.
fn rich() -> Vec<Vec<u8>> {
    let mut objects = document(&[
        "/Fm1 Do BT /F1 10 Tf 20 50 Td [(He) -30 (llo)] TJ /F2 8 Tf <00410042> Tj ET /P /N BDC EMC",
        "q 1 0 0 1 5 5 cm BI /W 1 /H 1 ID x EI Q BT /F3 9 Tf (abc) Tj T* (d) ' ET",
    ]);
    objects[0] = b"<< /Type /Catalog /Pages 2 0 R /Outlines 8 0 R /AcroForm << /Fields [10 0 R 11 0 R 12 0 R] /DA (/Helv 0 Tf 0 g) >>
        /Names << /EmbeddedFiles << /Names [(a.txt) << /F (a.txt) /EF << /F 13 0 R >> >>] >> >> >>".to_vec();
    objects[1] = b"<< /Type /Pages /Kids [4 0 R 6 0 R] /Count 2 /MediaBox [0 0 200 100] /Resources <<
        /Font << /F1 3 0 R /F2 14 0 R /F3 16 0 R >> /XObject << /Fm1 18 0 R >> /Properties << /N << /ActualText (x) >> >> >> >>".to_vec();
    objects[3] = b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Annots [10 0 R 11 0 R 12 0 R
        << /Subtype /Link /Rect [0 0 50 20] /A << /S /URI /URI (https://a.example/) >> >>
        << /Subtype /Link /Rect [0 0 50 20] /Dest [6 0 R /XYZ 0 50 null] >>
        << /Subtype /Text /Rect [0 0 9 9] /Contents (note) >>] >>"
        .to_vec();
    let cmap = "begincmap 1 begincodespacerange <0000> <FFFF> endcodespacerange 1 beginbfrange <0041> <0050> <0061> endbfrange endcmap";
    objects.extend([
        b"<< /First 9 0 R /Last 9 0 R /Count 1 >>".to_vec(),
        b"<< /Title (Part) /Parent 8 0 R /Next 9 0 R /First 9 0 R /Dest [4 0 R /Fit] >>".to_vec(),
        b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /V (old) /MaxLen 9 /Ff 4096 /Rect [10 10 90 40] /DA (/Helv 9 Tf 1 0 0 rg) /MK << /BC [0] /BG [1 1 0] /R 90 >> >>".to_vec(),
        b"<< /Type /Annot /Subtype /Widget /FT /Ch /T (list) /Opt [(one) [(2) (two)]] /V (one) /Ff 131072 /Rect [10 50 90 60] >>".to_vec(),
        b"<< /Type /Annot /Subtype /Widget /FT /Btn /T (box) /AS /Off /AP << /N << /Yes 18 0 R /Off 18 0 R >> >> /Rect [100 10 110 20] >>".to_vec(),
        stream("/Type /EmbeddedFile /Filter /ASCIIHexDecode", b"68 69>"),
        b"<< /Type /Font /Subtype /Type0 /BaseFont /X /Encoding /Identity-H /ToUnicode 15 0 R /DescendantFonts [<< /Subtype /CIDFontType2 /DW 500 /W [1 [600 700] 65 66 250] /CIDSystemInfo << /Registry (Adobe) /Ordering (Japan1) >> >>] >>".to_vec(),
        stream("/Filter /FlateDecode", &deflate(cmap.as_bytes())),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /ABCDEF+Y /FirstChar 97 /Widths [500 600] /Encoding << /Differences [97 /f_i /uni20AC] >> /FontDescriptor 17 0 R >>".to_vec(),
        b"<< /Type /FontDescriptor /Flags 4 /Ascent 700 /Descent -200 /FontBBox [0 -950 1000 800] /FontFile3 19 0 R >>".to_vec(),
        stream("/Type /XObject /Subtype /Form /Matrix [2 0 0 2 0 0] /BBox [0 0 50 50] /Filter [/ASCII85Decode /LZWDecode]", b"J..)6T`?p&<!J9%_[umg\"B7/Z7KNXbN'S+,*Q/&\"OLT'F~>"),
        stream("/Subtype /Type1C", &cff()),
    ]);
    objects
}

/// A bare CFF font program with an encoding and a charset of its own.
fn cff() -> Vec<u8> {
    let mut out = vec![1, 0, 4, 1, 0, 1, 1, 1, 2, b'F', 0, 1, 1, 1, 13];
    for (value, op) in [(37u8, 15), (42, 16), (46, 17)] {
        out.extend([28, 0, value, op]);
    }
    out.extend([0, 1, 1, 1, 4]);
    out.extend(b"ffi");
    out.extend([0, 0, 0, 1, 0x87, 0, 34, 0, 2, 14, 65, 0, 3, 1, 1, 1, 1, 1]);
    out
}

fn read(data: &[u8], password: &str) {
    let Ok(mut reader) = Reader::open(Arc::new(data.to_vec()), password) else {
        return;
    };
    let mut edits = Edits::new();
    for index in 0..reader.pages.len().min(4) {
        for field in reader.page(index).fields {
            edits.insert(field.field, Value::Text("new text".to_owned()));
        }
    }
    reader.overview();
    reader.attachment(0);
    reader.set_edits(edits);
    reader.updates(false, true);
}

#[test]
fn the_samples_are_good() {
    for file in [classic(&rich(), ""), compressed(&rich())] {
        let mut reader = Reader::open(Arc::new(file), "").expect("a document");
        let pages = [reader.page(0), reader.page(1)];
        let text = pages
            .each_ref()
            .map(|p| p.chars.iter().map(|c| c.ch).collect::<String>());
        assert!(
            text[0].contains("Hello") && text[0].contains("ab"),
            "{text:?}"
        );
        assert!(text[1].contains("fi\u{20AC}"), "{text:?}");
        assert_eq!((pages[0].fields.len(), pages[0].links.len()), (3, 2));
        assert_eq!(reader.overview().outline.len(), 1);
        assert_eq!(reader.attachment(0).as_deref(), Some(&b"hi"[..]));
    }
}

const WORDS: [&str; 24] = [
    " 0 R",
    " 0 obj",
    "endobj",
    "stream\n",
    "endstream",
    "<<",
    ">>",
    "[",
    "]",
    "/Length ",
    "/Kids ",
    "/Prev ",
    "/W ",
    "/Index ",
    "/Filter ",
    "/FlateDecode ",
    "/Predictor 15",
    "trailer",
    "startxref\n",
    "/Parent ",
    "/Widths ",
    "BT ",
    "Tj ",
    "99999999999",
];

lumen_damage::checks! {
    pdf => Check::new([classic(&rich(), ""), compressed(&rich())])
        .words(&WORDS)
        .memory(256)
        .time(2000)
        .stack(STACK)
        .quick(150)
        .run(|data| read(data, ""));
    pdf_encrypted => Check::new(ENCRYPTED.map(<[u8]>::to_vec))
        .words(&WORDS)
        .memory(256)
        .time(2000)
        .stack(STACK)
        .quick(60)
        .run(|data| read(data, "user"));
    pdf_metrics => Check::new([cff()])
        .memory(32)
        .quick(2000)
        .run(read_cff);
}
