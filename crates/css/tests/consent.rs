//! What Lumen does with cookie windows: markup as the common consent tools
//! and some sites write it, and windows that try to make a refusal something
//! else. (Here because reading a window needs styles.)

use std::collections::HashMap;

use lumen_common::Url;
use lumen_common::consent::{Act, Look, Progress, Verdict};
use lumen_common::dom::{Document, ElementState, HtmlParser, NodeId};
use lumen_common::fakes::FixedWidthText;
use lumen_common::geom::{Rect, Size};
use lumen_common::style::{ColorScheme, MediaContext, StyleEngine, StyleInput, StyleMap};
use lumen_css::CssEngine;
use lumen_html::Html5everParser;

const SIZE: Size = Size::new(1280.0, 800.0);

struct Page {
    doc: Document,
    styles: StyleMap,
}

fn page(html: &str) -> Page {
    let url = Url::parse("https://shop.test/a").unwrap();
    let mut doc = Html5everParser::new().parse(html.as_bytes(), Some("utf-8"), &url, true);
    // (The page engine's part.)
    for input in doc.elements_by_tag("input").collect::<Vec<_>>() {
        let on = doc.element(input).is_some_and(|e| e.has_attr("checked"));
        doc.set_element_state(input, ElementState::CHECKED, on);
    }
    let engine = CssEngine::new();
    let css = ".fixed{position:fixed;bottom:0;left:0;right:0}.gone{display:none}.clear{opacity:0}";
    let styles = engine.compute_styles(&StyleInput {
        document: &doc,
        author_sheets: &[engine.parse_stylesheet(css, &url, &[])],
        scoped_sheets: &[],
        media: &MediaContext {
            viewport: SIZE,
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: true,
            print: false,
        },
        container_sizes: &HashMap::new(),
        text: &FixedWidthText,
    });
    Page { doc, styles }
}

impl Page {
    fn look<R>(&self, f: impl FnOnce(&Look<'_>) -> R) -> R {
        // (`data-far`: below the part that shows.)
        let place = |node: NodeId| {
            let far = self.doc.element(node)?.has_attr("data-far");
            Some(Rect::new(
                100.0,
                if far { 2000.0 } else { 600.0 },
                300.0,
                100.0,
            ))
        };
        f(&Look {
            doc: &self.doc,
            styles: &self.styles,
            size: SIZE,
            place: &place,
        })
    }

    fn name(&self, node: NodeId) -> String {
        self.doc
            .element(node)
            .and_then(|e| e.id())
            .unwrap_or("?")
            .to_owned()
    }

    fn judged(&self, done: Progress, whole: bool) -> String {
        let verdict = self.look(|l| {
            let windows = match whole {
                true => self.doc.body().into_iter().collect(),
                false => l.windows_now(),
            };
            l.judge(&windows, whole, done)
        });
        match verdict {
            Verdict::Nothing => "nothing".to_owned(),
            Verdict::Leave(_) => "leave".to_owned(),
            Verdict::Do { act, .. } => match act {
                Act::Refuse(n) => format!("refuse {}", self.name(n)),
                Act::Script(family) => format!("script {}", family.name),
                Act::Settings(n) => format!("settings {}", self.name(n)),
                Act::TurnOff(all) => {
                    let all: Vec<String> = all.iter().map(|&n| self.name(n)).collect();
                    format!("off {}", all.join(" "))
                }
                Act::Interests(n) => format!("interests {}", self.name(n)),
                Act::Save(n) => format!("save {}", self.name(n)),
                Act::Close(n) => format!("close {}", self.name(n)),
            },
        }
    }
}

#[track_caller]
fn first(html: &str, expected: &str) {
    assert_eq!(
        page(html).judged(Progress::default(), false),
        expected,
        "{html}"
    );
}

#[track_caller]
fn choices(html: &str, expected: &str) {
    let done = Progress {
        choices: true,
        ..Progress::default()
    };
    assert_eq!(page(html).judged(done, false), expected, "{html}");
}

/// A fixed bar that speaks of cookies, with `buttons`.
fn bar(buttons: &str) -> String {
    format!("<div class=fixed><p>We use cookies to improve your visit.</p>{buttons}</div>")
}

#[test]
fn windows_of_the_common_tools() {
    for (name, html, expected) in [
        (
            "OneTrust",
            "<div id=onetrust-consent-sdk><div class='onetrust-pc-dark-filter'></div>
             <div id=onetrust-banner-sdk class='otFlat bottom fixed' role=dialog aria-label=Privacy>
             <div id=onetrust-policy>By clicking \u{201c}Accept All Cookies\u{201d}, you agree to the storing of cookies.</div>
             <div id=onetrust-button-group><button id=onetrust-pc-btn-handler>Cookies Settings</button>
             <button id=onetrust-reject-all-handler>Reject All</button>
             <button id=onetrust-accept-btn-handler>Accept All Cookies</button></div></div></div>",
            "refuse onetrust-reject-all-handler",
        ),
        (
            "OneTrust in a language unknown here",
            "<div id=onetrust-consent-sdk><div id=onetrust-banner-sdk class=fixed role=dialog>
             <p>Χρησιμοποιούμε cookies</p><button id=onetrust-reject-all-handler>Άρνηση όλων</button>
             <button id=onetrust-accept-btn-handler>Αποδοχή όλων</button></div></div>",
            "refuse onetrust-reject-all-handler",
        ),
        (
            "OneTrust without a button to refuse",
            "<div id=onetrust-consent-sdk><div id=onetrust-banner-sdk class=fixed role=dialog>
             <p>We use cookies.</p><button id=onetrust-pc-btn-handler>Cookies Settings</button>
             <button id=onetrust-accept-btn-handler>Accept All Cookies</button></div></div>",
            "script OneTrust",
        ),
        (
            "Cookiebot",
            "<div id=CybotCookiebotDialog class=fixed role=dialog><h2>This website uses cookies</h2>
             <input type=checkbox id=CybotCookiebotDialogBodyLevelButtonStatistics>
             <button id=CybotCookiebotDialogBodyButtonDecline>Use necessary cookies only</button>
             <button id=CybotCookiebotDialogBodyLevelButtonLevelOptinAllowallSelection>Allow selection</button>
             <button id=CybotCookiebotDialogBodyLevelButtonLevelOptinAllowAll>Allow all cookies</button></div>",
            "refuse CybotCookiebotDialogBodyButtonDecline",
        ),
        (
            "Didomi",
            "<div id=didomi-host><div id=didomi-popup class='didomi-popup-backdrop fixed'><div role=dialog>
             <span class='didomi-continue-without-agreeing' id=cwa role=button tabindex=0>Continuer sans accepter →</span>
             <p>Avec votre accord, nos partenaires et nous utilisons des cookies</p>
             <button id=didomi-notice-learn-more-button>Paramétrer</button>
             <button id=didomi-notice-agree-button>Tout accepter</button></div></div></div>",
            "refuse cwa",
        ),
        (
            "Didomi without one",
            "<div id=didomi-host><div class=fixed id=didomi-notice><p>Nous utilisons des cookies</p>
             <button id=didomi-notice-learn-more-button>En savoir plus</button>
             <button id=didomi-notice-agree-button>Accepter</button></div></div>",
            "script Didomi",
        ),
        (
            "Usercentrics",
            "<div id=usercentrics-root><div class=fixed data-testid=uc-default-wall>Wir benötigen Ihre Zustimmung, Cookies
             <button data-testid=uc-customize-button id=more>Mehr</button><button data-testid=uc-deny-all-button id=deny>Ablehnen</button>
             <button data-testid=uc-accept-all-button>Alles akzeptieren</button></div></div>",
            "refuse deny",
        ),
        (
            "Quantcast",
            "<div id=qc-cmp2-container class=fixed><div id=qc-cmp2-ui><h2>We value your privacy</h2>
             We and our partners store and/or access information such as cookies<button id=q1 mode=secondary>MORE OPTIONS</button>
             <button id=q2 mode=secondary>DISAGREE</button><button id=q3 mode=primary>AGREE</button></div></div>",
            "refuse q2",
        ),
        (
            "TrustArc",
            "<div id=truste-consent-track class=fixed><div>This site uses cookies</div>
             <button id=truste-consent-button>Agree and Proceed</button><button id=truste-consent-required>Required Cookies Only</button>
             <a id=truste-show-consent role=button>Manage Settings</a></div>",
            "refuse truste-consent-required",
        ),
        (
            "Google's search",
            "<div id=CXQnmb class=fixed role=dialog aria-modal=true>Before you continue to Google Search. We use cookies and data to
             <button id=VnjCcb><a href='https://consent.google.com/d'>More options</a></button>
             <button id=W0wltc><div role=none>Reject all</div></button><button id=L2AGLb><div role=none>Accept all</div></button></div>",
            "refuse W0wltc",
        ),
        (
            "YouTube's own",
            "<div role=dialog class=fixed><h2>Before you continue to YouTube</h2>We use cookies and data to
             <button id=y1 aria-label='Reject the use of cookies and other data for the purposes described'><span>Reject all</span></button>
             <button id=y2 aria-label='Accept the use of cookies and other data for the purposes described'><span>Accept all</span></button></div>",
            "refuse y1",
        ),
        (
            "Osano",
            "<div class='osano-cm-window'><div class='osano-cm-dialog fixed' role=dialog>This website uses cookies
             <button class=osano-cm-dialog__close>×</button><button class='osano-cm-denyAll' id=o1>Reject All</button>
             <button class=osano-cm-accept-all>Accept All</button></div></div>",
            "refuse o1",
        ),
        (
            "Complianz",
            "<div id=cmplz-cookiebanner-container><div class='cmplz-cookiebanner fixed' role=dialog>Om de beste ervaringen te bieden, cookies
             <button class='cmplz-btn cmplz-accept'>Accepteren</button><button class='cmplz-btn cmplz-deny' id=c1>Weigeren</button></div></div>",
            "refuse c1",
        ),
        (
            "Klaro",
            "<div id=klaro><div class=klaro><div class='cookie-notice fixed'><p>Hi! Could we enable some additional services for Analytics cookies?</p>
             <a href='#' class=cn-learn-more>Let me choose</a><button class='cm-btn cm-btn-danger cn-decline' id=k1>I decline</button>
             <button class='cm-btn cm-btn-success'>That's ok</button></div></div></div>",
            "refuse k1",
        ),
        (
            "CookieConsent 3",
            "<div id=cc-main><div class='cm fixed' role=dialog>Verwendung von Cookies<button data-role=all class=cm__btn>Alle akzeptieren</button>
             <button data-role=necessary class=cm__btn id=cc1>Alle ablehnen</button><button data-role=show>Einstellungen</button></div></div>",
            "refuse cc1",
        ),
    ] {
        assert_eq!(page(html).judged(Progress::default(), false), expected, "{name}");
    }
    // In a frame of its own, as Sourcepoint does it, the whole document is
    // the window.
    let message = page(
        "<div id=notice class='message type-modal' role=dialog><p>Cookies und Zwecke, 200 Partner</p>
         <button title=Einstellungen class='sp_choice_type_12' id=s1>Einstellungen</button>
         <button title='Alle ablehnen' class='sp_choice_type_13' id=s2>Alle ablehnen</button>
         <button title='Zustimmen' class='sp_choice_type_11' id=s3>Zustimmen</button></div>",
    );
    assert_eq!(message.judged(Progress::default(), true), "refuse s2");
    // Google's consent page is nothing but one.
    let whole = page(
        "<h1>Before you continue</h1>We use cookies and data<form action='https://consent.google.com/save' method=POST>
         <button id=g1 data-far>Reject all</button></form><form action='https://consent.google.com/save' method=POST><button id=g2>Accept all</button></form>",
    );
    assert_eq!(whole.judged(Progress::default(), true), "refuse g1");
}

/// Any site can say of a frame that it is a cookie window.
#[test]
fn a_frame_that_says_nothing_of_cookies_is_none() {
    let request = page(
        "<h1>Anna wants to be your friend</h1><button id=a>Accept</button><button id=r>Reject</button>
         <button id=s>Settings</button>",
    );
    assert_eq!(request.judged(Progress::default(), true), "nothing");
}

#[test]
fn any_window_by_what_its_buttons_say() {
    first(
        &bar("<button id=a>Accept</button><button id=r>Reject</button>"),
        "refuse r",
    );
    first(
        &bar("<button id=a>OK</button><a id=r href='#'>Decline optional cookies</a>"),
        "refuse r",
    );
    first(
        &bar(
            "<div id=a tabindex=0>Accept</div><div id=r style='cursor:pointer'><span>Only necessary</span></div>",
        ),
        "refuse r",
    );
    first(
        &bar(
            "<input type=button id=a value='Accept all'><input type=button id=r value='Reject all'>",
        ),
        "refuse r",
    );
    first(
        &bar("<button id=a>Yes, I agree</button><button id=r>No, thanks</button>"),
        "refuse r",
    );
    first(
        &bar("<button id=a>Accept necessary only</button>"),
        "refuse a",
    );
    // A bar at the top of the page that names itself, as gov.uk's.
    first(
        "<div class='cookie-banner' role=region aria-label='Cookies on GOV.UK'><p>We use some essential cookies.</p>
         <button id=a>Accept additional cookies</button><button id=r>Reject additional cookies</button>
         <a href='/help/cookies'>View cookies</a></div>",
        "refuse r",
    );
    // The page itself lies in a fixed box: the window in it counts.
    let text = "<p>An article about everything there is to say.</p>".repeat(600);
    first(
        &format!("<div class=fixed id=app>{text}<a href='/abo'>Subscribe</a><section id=w><p>Wir verwenden Cookies</p>
         <button id=a>Alle akzeptieren</button><button id=r>Ablehnen</button></section></div>"),
        "refuse r",
    );
}

#[test]
fn a_refusal_that_is_none_is_left_alone() {
    for (why, buttons) in [
        (
            "subscribes",
            "<button id=a>Accept</button><button id=r>Reject and subscribe</button>",
        ),
        (
            "pays",
            "<button id=a>Accept all</button><button id=r>Reject and pay 2.99 €</button>",
        ),
        (
            "pays elsewhere in the window",
            "<button>Accept</button><button>Reject</button><p>or read without adverts for 4,99 € a month</p>",
        ),
        (
            "pur abo",
            "<button>Akzeptieren und weiter</button><p>Oder PUR-Abo</p><button>Jetzt abonnieren</button>",
        ),
        (
            "signs up",
            "<button>Accept</button><button id=r>Reject cookies and sign up</button>",
        ),
        (
            "logs in",
            "<button>Accept</button><button id=r>Decline and log in</button>",
        ),
        (
            "only closes",
            "<button>Accept</button><button aria-label=Close>×</button>",
        ),
        ("only tells", "<button>Got it</button>"),
        (
            "only accepts",
            "<button>OK</button><a href='/privacy'>Cookie policy</a>",
        ),
        (
            "leaves the page",
            "<button>Accept</button><a href='https://offer.test/'>Reject all</a>",
        ),
        (
            "leaves for a page of the site",
            "<button>Accept</button><a href='/cookies?reject=1'>Reject all</a>",
        ),
        (
            "is called something else",
            "<button>Accept</button><button aria-label='Accept all'>Reject all</button>",
        ),
        (
            "is turned off",
            "<button>Accept</button><button disabled>Reject all</button>",
        ),
        (
            "asks for an address",
            "<input type=email><button>Accept</button><button>Reject</button>",
        ),
        (
            "is out of sight",
            "<button>Accept</button><button data-far>Reject all</button>",
        ),
        (
            "is hidden",
            "<button>Accept</button><button class=clear>Reject all</button>",
        ),
    ] {
        assert_eq!(
            page(&bar(buttons)).judged(Progress::default(), false),
            "leave",
            "{why}"
        );
    }
    // A tool's own place for it, with another meaning put there.
    for label in [
        "Accept all",
        "Reject and subscribe",
        "Abo abschließen",
        "Close",
    ] {
        first(
            &format!("<div id=onetrust-banner-sdk class=fixed>We use cookies<button id=onetrust-accept-btn-handler>More</button>
             <button id=onetrust-reject-all-handler>{label}</button></div>"),
            match label {
                "Accept all" => "script OneTrust",
                "Close" => "leave",
                _ => "leave",
            },
        );
    }
    // Accept and reject swapped in place, and in their names.
    first(
        &bar(
            "<button id=reject class=reject-all>Accept all</button><button id=accept class=accept-all>Reject all</button>",
        ),
        "refuse accept",
    );
    // The part with the buttons has a name of its own, the price stands beside
    // it, as on bild.de and aftonbladet.se.
    first(
        "<div class=fixed><p>Mit Tracking und Cookies nutzen, oder Pur-Abo für 3,99 EUR/Monat</p>
         <div class=consent-buttons>Cookies<button>Alle akzeptieren</button><button>Einstellungen</button><button>Ablehnen</button></div></div>",
        "leave",
    );
    first(
        "<div class=fixed>Would you like some cookies? Here you can accept or reject all of them.<button>OK for me</button>
         <button id=n>No, thanks</button></div>",
        "refuse n",
    );
    // But a window over a page that sells is one of its own.
    first(
        "<div class=fixed id=app><a href='/premium'>Subscribe</a><input type=email><div role=dialog>We use cookies
         <button>Allow all</button><button id=d>Decline optional cookies</button></div></div>",
        "refuse d",
    );
    // "No" to refusing.
    first(
        "<div class=fixed>Do you want to reject cookies?<button>No</button><button>Accept</button></div>",
        "leave",
    );
}

#[test]
fn other_windows_are_not_touched() {
    for html in [
        "<div class=fixed>Share your location?<button>Allow</button><button>Decline</button></div>",
        "<div role=dialog>Subscribe to our newsletter<button>No thanks</button></div>",
        "<div class=fixed>Chat with us. By chatting you consent to recording.<button>Accept</button><button>Decline</button></div>",
        "<div class=fixed><a href='/'>Home</a><a href='/cookies'>Recipes</a></div>",
        "<div class='fixed gone'>We use cookies<button>Accept</button><button>Reject</button></div>",
        // An article with a button of the same name.
        "<article><p>We use cookies</p><button>Reject all</button></article>",
    ] {
        first(html, "nothing");
    }
}

#[test]
fn choices_are_turned_off_and_kept() {
    first(
        &bar("<button id=a>Accept all</button><button id=s>Manage preferences</button>"),
        "settings s",
    );
    // (A way to a page with settings is none.)
    first(
        &bar("<button>Accept all</button><a href='/privacy/settings'>Cookie settings</a>"),
        "leave",
    );
    let rows = |marketing: &str, interest: &str| {
        format!(
            "<div role=dialog class=fixed><h2>Cookie preferences</h2>
             <div><span>Strictly necessary</span><input type=checkbox id=n checked></div>
             <div><span>Always active</span><input type=checkbox id=d checked disabled></div>
             <div><span>Marketing</span><input type=checkbox id=m {marketing}></div>
             <div><span>Measurement, legitimate interest</span><button role=switch id=i aria-checked={interest}></button></div>
             <div class=gone><span>Partners</span><input type=checkbox id=p {marketing}></div>
             <button id=s>Save my choices</button><button id=a>Accept all</button></div>"
        )
    };
    choices(&rows("checked", "true"), "off m i p");
    choices(&rows("", "true"), "off i");
    choices(&rows("", "false"), "save s");
    // A button for everything comes first.
    choices(
        "<div role=dialog class=fixed>Cookies<input type=checkbox id=m checked><button id=r>Reject all</button><button id=s>Save</button></div>",
        "refuse r",
    );
    // The other list, then the end.
    let lists = "<div role=dialog class=fixed>Cookies, purposes<input type=checkbox id=m><button id=l>Legitimate interest</button>
                 <button id=s>Save &amp; exit</button></div>";
    choices(lists, "interests l");
    let done = Progress {
        choices: true,
        interests: true,
        ..Progress::default()
    };
    assert_eq!(page(lists).judged(done, false), "save s");
    // After a refusal that left the window there: it is pressed again before
    // anything that closes.
    let refused = Progress {
        refused: true,
        ..Progress::default()
    };
    let both = bar("<button id=r>Reject all</button><button id=x>Close</button>");
    assert_eq!(page(&both).judged(refused, false), "nothing");
    let heard = bar("<p>Thank you, all rejected</p><button id=x>Close</button>");
    assert_eq!(page(&heard).judged(refused, false), "close x");
    // What the switches mean is not known: nothing is kept.
    choices(
        "<div role=dialog class=fixed>Cookies<label><input type=radio name=a checked id=x>All</label><label><input type=radio name=a>None</label>
         <button>Save</button></div>",
        "leave",
    );
    choices(
        "<div role=dialog class=fixed>Cookies, our purposes<button>Save</button></div>",
        "leave",
    );
    choices(
        "<div role=dialog class=fixed>Cookies<input type=checkbox checked id=m><button>Save and accept all</button></div>",
        "nothing",
    );
}

#[test]
fn a_window_that_says_it_heard_asks_no_more() {
    let asks = |html: &str| {
        let page = page(html);
        page.look(|l| l.asks_still(l.windows_now()[0]))
    };
    assert!(asks(&bar("<button>Accept</button><button>Reject</button>")));
    assert!(!asks("<div class=fixed>You have rejected additional cookies. <a href='/help/cookies'>Change your cookie settings</a>
                   <button>Hide cookie message</button></div>"));
}
