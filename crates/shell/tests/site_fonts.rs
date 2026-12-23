//! Web fonts: OpenType features, line metrics, which rule wins, loading
//! through `document.fonts`, and canvases. Expected values are Chrome's.

mod support;

use std::sync::Arc;

use lumen_common::fakes::MapFetcher;

use support::Page;

const FEATURES: &[u8] = include_bytes!("fixtures/features.ttf");
const NO_CAPS: &[u8] = include_bytes!("fixtures/features_no_caps.ttf");
const PETITE: &[u8] = include_bytes!("fixtures/features_petite.ttf");
const METRICS: &[u8] = include_bytes!("fixtures/line_metrics.ttf");

fn page(html: &str) -> Page {
    let web = MapFetcher::new()
        .with("https://a.test/", "text/html", html)
        .with("https://a.test/features.ttf", "font/ttf", FEATURES)
        .with("https://a.test/no_caps.ttf", "font/ttf", NO_CAPS)
        .with("https://a.test/petite.ttf", "font/ttf", PETITE)
        .with("https://a.test/metrics.ttf", "font/ttf", METRICS);
    Page::visit(Arc::new(web), "https://a.test/")
}

/// Each line of `fixtures/font_features.txt`: a family and declarations,
/// then the features whose glyph came out in its alternate form, and widths.
/// In the fonts, the character at each place of `KEYS` has an alternate that
/// the feature at that place turns on.
#[test]
fn features_apply_as_in_chrome() {
    let page = page(
        "<!doctype html><meta charset=utf-8><style>\
         @font-face{font-family:F;src:url(features.ttf)}\
         @font-face{font-family:F0;src:url(no_caps.ttf)}\
         @font-face{font-family:F2;src:url(petite.ttf)}\
         @font-face{font-family:FF;src:url(features.ttf);font-feature-settings:'ss01','cv03' 2}\
         @font-feature-values F, F0{@stylistic{st:1}@styleset{one:1;twelve:12}\
         @character-variant{three:3 2}@swash{fl:1}@ornaments{or:1}@annotation{an:1}}\
         div{font-size:100px;white-space:nowrap;position:absolute}</style>\
         <p style='font-family:F'>a<p style='font-family:F0'>a<p style='font-family:F2'>a<p style='font-family:FF'>a",
    );
    page.eval(
        "const KEYS = '!#$%()*+,-./0123456789:;=?@[]^_{|}', NAMES = ('liga clig dlig hlig calt lnum onum pnum \
         tnum frac afrc ordn zero hist salt ss01 ss12 swsh cswh ornm nalt subs sups jp78 jp83 jp90 jp04 smpl \
         trad fwid pwid ruby titl unic').split(' ');\
         window.shown = key => {\
           const at = key.indexOf(' '), family = at < 0 ? key : key.slice(0, at), css = at < 0 ? '' : key.slice(at + 1);\
           const div = document.createElement('div');\
           div.style.cssText = css === 'langde' ? '' : css.replace('100px F', '100px ' + family);\
           if (css === 'langde') div.lang = 'de';\
           if (!css.startsWith('font:')) div.style.fontFamily = family;\
           const words = css === 'langde' ? [['ab', 'ab']] : [...KEYS].map((c, i) => [NAMES[i], c])\
             .concat([['ab', 'ab']], family === 'FF' ? [] : [['AB', 'AB'], ['ss', '\\u00df'], ['AV', 'AV'], ['mix', 'aB1 a']]);\
           for (const [, text] of words) div.append(Object.assign(document.createElement('span'), { textContent: text }));\
           document.body.append(div);\
           const out = words.map(([name], i) => [name, Math.round(div.children[i].getBoundingClientRect().width * 100) / 100])\
             .filter(([name, w]) => w !== 50 || name.length < 3)\
             .map(([name, w]) => (w === 90 ? name : name + ':' + w));\
           div.remove();\
           return [key, '=>', ...out].join(' ');\
         }; 0",
    );
    let mut wrong = String::new();
    for want in include_str!("fixtures/font_features.txt").lines() {
        let key = want.split(" =>").next().unwrap();
        let got = page.eval(&format!("shown({key:?})"));
        if got != want {
            wrong += &format!("{got}\n  not {want}\n");
        }
    }
    page.close();
    assert!(wrong.is_empty(), "\n{wrong}");
}

/// Lines are as high as the font's Windows metrics say, for web fonts too
/// (the font has 0.8 / 0.2 em in `hhea`, 0.95 / 0.3 in `OS/2`).
#[test]
fn web_fonts_have_the_line_height_of_their_windows_metrics() {
    let page = page(
        "<style>@font-face{font-family:M;src:url(metrics.ttf)}div{font:100px M}</style><div id=d>x</div>",
    );
    assert_eq!(
        page.eval("document.getElementById('d').offsetHeight"),
        "125"
    );
    page.close();
}

/// Of two equal rules the later one draws, whichever font is in first.
#[test]
fn the_last_of_equal_font_face_rules_wins() {
    let page = page(
        "<style>@font-face{font-family:F;src:url(gone1.ttf),url(gone2.ttf),url(gone3.ttf),url(no_caps.ttf)}\
         @font-face{font-family:F;src:url(features.ttf)}\
         span{font:100px F;font-feature-settings:'smcp'}</style><span id=s>ab</span>",
    );
    page.run("await document.fonts.ready; await document.fonts.load('100px F'); return 1");
    // (100 without small capitals of its own.)
    assert_eq!(page.eval("document.getElementById('s').offsetWidth"), "84");
    page.close();
}

#[test]
fn document_fonts_follow_the_loads() {
    let page = page(
        "<style>@font-face{font-family:F;src:url(features.ttf)}\
         @font-face{font-family:Bad;src:url(gone.ttf)}\
         @font-face{font-family:U;src:url(features.ttf);unicode-range:U+41-5A}\
         @font-face{font-family:U;src:url(no_caps.ttf);unicode-range:U+61-7A}</style>x",
    );
    let cases = [
        (
            "return [document.fonts.check('20px F'), document.fonts.check('20px Arial'), document.fonts.size]",
            "false,true,4",
        ),
        // Resolved once the font is there.
        (
            "const f = await document.fonts.load('20px F'); \
             return [f.length, f[0].status, f[0].family, document.fonts.check('20px F')]",
            "1,loaded,F,true",
        ),
        (
            "return document.fonts.load('20px Bad').catch(e => e.name + [...document.fonts][1].status)",
            "NetworkErrorerror",
        ),
        (
            "const f = await document.fonts.load('20px U', 'B'); \
             return [f.length, f[0].unicodeRange, [...document.fonts].map(f => f.status)]",
            "1,U+41-5A,loaded,error,loaded,unloaded",
        ),
        (
            "return (await document.fonts.load('20px Arial')).length",
            "0",
        ),
        (
            "return document.fonts.load('Arial').catch(e => e.name)",
            "SyntaxError",
        ),
        ("return (await document.fonts.ready).status", "loaded"),
    ];
    for (body, want) in cases {
        assert_eq!(page.run(body), want, "{body}");
    }
    page.close();
}

/// Canvas text is drawn in the document's web fonts, and setting one loads
/// it.
#[test]
fn canvases_use_web_fonts() {
    let page = page("<style>@font-face{font-family:F;src:url(features.ttf)}</style>x");
    let width = page.run(
        "const c = document.createElement('canvas').getContext('2d'); c.font = '100px F'; \
         const before = c.measureText('aB').width; \
         await document.fonts.ready; await document.fonts.load('100px F'); \
         return [before !== 110, c.measureText('aB').width]",
    );
    assert_eq!(width, "true,110");
    page.close();
}
