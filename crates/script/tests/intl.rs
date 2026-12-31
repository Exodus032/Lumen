//! ECMA-402 `Intl` against the Windows system ICU: exact strings also
//! produced by Chromium (see the `krillion` priority-site report).

mod support;

use support::*;

fn logs(f: &Fixture) -> Vec<String> {
    f.host.borrow().logs()
}

#[test]
fn intl_icu_exact_outputs() {
    let mut f = fixture();
    f.run(
        r#"
        const log = m => console.log(m);
        void document.body.style; // the `dom` chunk installs the locale built-ins
        const d = new Date(Date.UTC(2026, 11, 11, 17, 0, 0));
        log(new Intl.DateTimeFormat('en-CA', { timeZone: 'America/New_York', year: 'numeric', month: '2-digit', day: '2-digit' }).format(d));
        log(new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', hour: '2-digit', hourCycle: 'h23' }).format(new Date(Date.UTC(2026, 11, 12, 5, 0, 0))));
        log(new Intl.DateTimeFormat('en-GB', { timeZone: 'UTC', year: 'numeric', month: '2-digit', day: '2-digit' }).format(d));
        log(new Intl.DateTimeFormat('de-DE', { timeZone: 'UTC', year: 'numeric', month: '2-digit', day: '2-digit' }).format(d));
        log(new Intl.DateTimeFormat('ja-JP', { timeZone: 'UTC', year: 'numeric', month: '2-digit', day: '2-digit' }).format(d));
        log(new Intl.DateTimeFormat('fr-FR', { timeZone: 'UTC', year: 'numeric', month: '2-digit', day: '2-digit' }).format(d));
        log(new Intl.DateTimeFormat('en-US', { timeZone: 'UTC' }).format(new Date(Date.UTC(2024, 0, 5))));
        log(new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', dateStyle: 'long' }).format(new Date(Date.UTC(2024, 0, 5))));
        log(new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', dateStyle: 'full', timeStyle: 'short' }).format(d));
        log(new Intl.NumberFormat('de-DE', { style: 'currency', currency: 'EUR' }).format(1234.5));
        log(new Intl.NumberFormat('en-US', { notation: 'compact' }).format(12345));
        log(new Intl.NumberFormat('en-US', { notation: 'compact', compactDisplay: 'long' }).format(12345));
        log([2e8, 11000, 1.8e12].map(n => new Intl.NumberFormat('en-GB', { notation: 'compact' }).format(n)).join(' '));
        log(new Intl.NumberFormat('en-US', { notation: 'scientific' }).format(12345));
        log(new Intl.NumberFormat('en-US', { notation: 'engineering' }).format(12345));
        log(new Intl.NumberFormat('en-US', { signDisplay: 'always' }).format(5));
        log(new Intl.NumberFormat('en-US', { style: 'unit', unit: 'kilometer-per-hour' }).format(12));
        const ord = new Intl.PluralRules('en', { type: 'ordinal' });
        log([1, 2, 3, 4, 11, 21, 22, 23].map(n => ord.select(n)).join(','));
        log(['10', '2', '1', '20', '3'].sort(new Intl.Collator('en', { numeric: true }).compare).join(','));
        log(JSON.stringify([...new Intl.Segmenter('en', { granularity: 'grapheme' }).segment('👨‍👩‍👧‍👦🇺🇸a')].map(s => s.segment)));
        log(new Intl.RelativeTimeFormat('en', { numeric: 'auto' }).format(-1, 'day'));
        log(new Intl.RelativeTimeFormat('de', { numeric: 'auto' }).format(-1, 'day'));
        log(new Intl.RelativeTimeFormat('en', { numeric: 'always' }).format(3, 'day'));
        log(new Intl.ListFormat('en', { type: 'conjunction', style: 'long' }).format(['A', 'B', 'C']));
        log(new Intl.ListFormat('en', { type: 'disjunction' }).format(['A', 'B']));
        log(JSON.stringify(new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', hour: '2-digit', hourCycle: 'h23' }).formatToParts(new Date(Date.UTC(2026, 11, 12, 5, 0, 0)))));
        log(JSON.stringify(new Intl.NumberFormat('de-DE', { style: 'currency', currency: 'EUR' }).formatToParts(1234.5)));
        log(new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', hour: '2-digit', hourCycle: 'h23' }).resolvedOptions().timeZone);
        log(new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', month: 'short', day: 'numeric' }).formatRange(new Date(Date.UTC(2020, 0, 1)), new Date(Date.UTC(2020, 0, 3))));
        log(new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', year: 'numeric', month: '2-digit', day: '2-digit' }).formatRange(new Date(Date.UTC(2026, 11, 11)), new Date(Date.UTC(2026, 11, 13))));
        log((1234.5).toLocaleString('de-DE'));
        log(new Date(Date.UTC(2026, 11, 11)).toLocaleDateString('en-GB', { timeZone: 'UTC' }));
        log('straße'.toLocaleUpperCase('de'));
        log(Intl.getCanonicalLocales(['EN-us', 'de-de']).join(','));
        log(new Intl.Locale('en').maximize().toString() + ' ' + new Intl.Locale('en-Latn-US').minimize().toString());
        log(Intl.supportedValuesOf('calendar').includes('gregory'));
        log(navigator.language.length > 1 && navigator.languages[0] === navigator.language);
        "#,
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        logs(&f),
        [
            "2026-12-11",
            "00",
            "11/12/2026",
            "11.12.2026",
            "2026/12/11",
            "11/12/2026",
            "1/5/2024",
            "January 5, 2024",
            "Friday, December 11, 2026 at 5:00 PM",
            "1.234,50\u{a0}€",
            "12K",
            "12 thousand",
            "200m 11k 1.8tn",
            "1.235E4",
            "12.345E3",
            "+5",
            "12 km/h",
            "one,two,few,other,other,one,two,few",
            "1,2,3,10,20",
            "[\"👨‍👩‍👧‍👦\",\"🇺🇸\",\"a\"]",
            "yesterday",
            "gestern",
            "in 3 days",
            "A, B, and C",
            "A or B",
            "[{\"type\":\"hour\",\"value\":\"00\"}]",
            "[{\"type\":\"integer\",\"value\":\"1\"},{\"type\":\"group\",\"value\":\".\"},{\"type\":\"integer\",\"value\":\"234\"},{\"type\":\"decimal\",\"value\":\",\"},{\"type\":\"fraction\",\"value\":\"50\"},{\"type\":\"literal\",\"value\":\"\u{a0}\"},{\"type\":\"currency\",\"value\":\"€\"}]",
            "America/New_York",
            "Jan 1 – 3",
            "12/11/2026 – 12/13/2026",
            "1.234,5",
            "11/12/2026",
            "STRASSE",
            "en-US,de-DE",
            "en-Latn-US en",
            "true",
            "true",
        ]
    );
}

/// `localeCompare` and the default `Intl.Collator` order exactly as
/// Chrome (expected text from headless Chromium): printable-ASCII strings
/// take the C fast path, the rest (accents, tabs) go through ICU, and
/// collators with options keep their own order.
#[test]
fn locale_compare_orders_like_chrome() {
    let mut f = fixture();
    let words = r#"['apple','Apple','APPLE','b-c','b c','bc','2024-01','2024-01-02','é','e','Z','a','ab','aB','Ab','',' ','!','~','10','9','a_b','a.b','co-op','coop','x\ty','résumé','resume']"#;
    let chrome = "| |!|~|10|2024-01|2024-01-02|9|a|a_b|a.b|ab|aB|Ab|apple|Apple|APPLE|b c|b-c|bc|co-op|coop|e|é|resume|résumé|x\ty|Z";
    f.run("void document.body.style;");
    assert_eq!(
        f.eval(&format!(
            "{words}.sort((a, b) => a.localeCompare(b)).join('|')"
        )),
        chrome
    );
    assert_eq!(
        f.eval(&format!(
            "{words}.sort(new Intl.Collator().compare).join('|')"
        )),
        chrome
    );
    assert_eq!(
        f.eval(&format!(
            "{words}.sort(new Intl.Collator('en').compare).join('|')"
        )),
        chrome
    );
    assert_eq!(
        f.eval(
            "['a', 'A', 'b'].sort(new Intl.Collator('en', { caseFirst: 'upper' }).compare).join()"
        ),
        "A,a,b"
    );
    assert_eq!(
        f.eval("[new Intl.Collator('en', { sensitivity: 'base' }).compare('a', 'A'), 'a'.localeCompare('A', 'en', { sensitivity: 'base' }), 'b'.localeCompare(1), 'A'.localeCompare(new String('a'))].join()"),
        "0,0,1,1"
    );
}

/// What Chrome's newer locale data has and that of Windows lacks (expected
/// text from headless Chromium).
#[test]
fn newer_locale_data() {
    let mut f = fixture();
    f.run("void document.body.style; var at = new Date(Date.UTC(2027, 0, 15, 8)); var show = (l, o) => at.toLocaleString(l, { timeZone: 'UTC', ...o }).replace(/\\s/g, ' ');");
    let money = "['es-ES','it-IT','pl-PL','de-DE'].map(l => [1234.5, 12345.5].map(n => n.toLocaleString(l, { style: 'currency', currency: 'EUR' })).join()).join('|').replace(/\\s/g, ' ')";
    assert_eq!(
        f.eval(money),
        "1234,50 €,12.345,50 €|1234,50 €,12.345,50 €|1234,50 €,12 345,50 €|1.234,50 €,12.345,50 €"
    );
    assert_eq!(f.eval("show('zh-CN')"), "2027/1/15 08:00:00");
    assert_eq!(
        f.eval("show('es', { dateStyle: 'long', timeStyle: 'short' })"),
        "15 de enero de 2027 a las 8:00"
    );
    assert_eq!(f.eval("(12).toLocaleString('ar')"), "12");
    // A style keeps to the hour cycle that was asked for.
    assert_eq!(
        f.eval("show('de', { timeStyle: 'short', hour12: true })"),
        "8:00 AM"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn names_of_time_zones_and_locales() {
    let mut f = fixture();
    f.run("void document.body.style; var zone = z => { try { return new Intl.DateTimeFormat('en', { timeZone: z }).resolvedOptions().timeZone; } catch (e) { return e.name; } };");
    assert_eq!(
        f.eval("['Europe/Kyiv','europe/berlin','US/Pacific','utc','Etc/GMT','+0530','Asia/Urumqi','GMT+3','+25:00','no/where'].map(zone).join()"),
        "Europe/Kiev,Europe/Berlin,America/Los_Angeles,UTC,UTC,+05:30,Asia/Urumqi,RangeError,RangeError,RangeError"
    );
    assert_eq!(
        f.eval("new Date(0).toLocaleTimeString('en-GB', { timeZone: '+05:30' })"),
        "05:30:00"
    );
    assert_eq!(f.eval("Intl.getCanonicalLocales('und').join()"), "und");
    assert_eq!(f.eval("(1.5).toLocaleString('und')"), "1.5");
}

/// Hours have the digits asked for, units the locale's names, dates what is
/// newer than Windows' data.
#[test]
fn hours_units_and_dates_of_other_locales() {
    let mut f = fixture();
    f.run(
        "const d = new Date(Date.UTC(2027, 0, 15, 9, 5)), z = { timeZone: 'UTC' };
         const time = (l, hour, minute) => d.toLocaleTimeString(l, { ...z, hour, minute });
         console.log(time('de', 'numeric', '2-digit'), time('de', 'numeric', 'numeric'), time('es', '2-digit', '2-digit'));
         const unit = (l, unit, unitDisplay, n) => n.toLocaleString(l, { style: 'unit', unit, unitDisplay });
         console.log(unit('nl', 'kilometer-per-hour', 'short', 5), unit('de', 'day', 'long', 1), unit('de', 'day', 'long', 1234.5));
         console.log(d.toLocaleDateString('nl', { ...z, day: 'numeric', month: 'short' }), d.toLocaleDateString('en-GB', { ...z, weekday: 'short', day: 'numeric', month: 'short' }));",
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        logs(&f),
        [
            "9:05 09:05 09:05",
            "5 km/u 1 Tag 1.234,5 Tage",
            "15 jan Fri 15 Jan"
        ]
    );
}

/// Names as Chromium has them where Windows has others; a code that nobody
/// knows is itself (ICU's answer to those pointed into freed memory).
#[test]
fn display_names_are_chromes() {
    let mut f = fixture();
    f.run(
        "const name = (l, type, code, more) => { try { return new Intl.DisplayNames(l, { type, ...more }).of(code); } catch (e) { return e.name; } };
         console.log(['TR', 'HK', 'KR', 'US', 'ch'].map(c => name('en-US', 'region', c)).join());
         console.log(name('ko', 'region', 'TR'), name('de-AT', 'region', 'HK'), name('en', 'language', 'sw'), name('en', 'currency', 'PHP'));
         let same = 0; for (let i = 0; i < 676; i++) { const c = 'X' + String.fromCharCode(65 + i % 26, 65 + (i / 26 | 0)); const n = name('en', 'currency', c); if (n === c) same++; else if (!/^[A-Za-z ()0-9–.&’-]+$/.test(n)) console.log(c, n); }
         console.log(same > 600, name('en', 'currency', 'XQZ', { fallback: 'none' }));
         console.log(name('en', 'currency', 'x'), name('en', 'region', 'USA'), name('en', 'script', 'latn'));",
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        logs(&f),
        [
            "Türkiye,Hong Kong,South Korea,United States,Switzerland",
            "튀르키예 Hongkong Swahili Philippine Peso",
            "true undefined",
            "RangeError RangeError Latin"
        ]
    );
}
