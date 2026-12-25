//! The new-tab page (`about:newtab`) in the current theme (phase 4,
//! PLAN.md §10.3), served by `internal::Pages` instead of `lumen-net`'s
//! built-in page. Generated per request (≈ 1.5–2 KB, nothing kept); tabs
//! showing it are reloaded when the theme changes.
//!
//! The page is a centered search form that submits straight to the
//! configured search engine (a plain GET form: no script, no images); the
//! theme's colors are inlined. Below it are the sites used most, with their
//! icons (not in incognito windows).
//!
//! Owner: P4-Themes.

use std::fmt::Write as _;

use lumen_common::style::{Color, ColorScheme};

use crate::icons::IconSheet;
use crate::theme::Theme;

/// Used when the configured template cannot be expressed as a GET form.
const FALLBACK_TEMPLATE: &str = "https://html.duckduckgo.com/html/?q=%s";
/// Display name of [`FALLBACK_TEMPLATE`].
const FALLBACK_NAME: &str = "DuckDuckGo";

/// Upper bound of the generated page (tests; the page is ≈ 1.6 KB plus the
/// escaped search URL).
#[cfg(test)]
const MAX_BYTES: usize = 2560;

/// The page's HTML for `theme`. `search_template` is the search engine's
/// URL with `%s` for the query (`Settings::search_template`); its `%s` must
/// be a query-parameter value (`…?q=%s`) so a GET form can produce it,
/// otherwise DuckDuckGo HTML is used. `search_name` is the engine's display
/// name for the placeholder ("Search DuckDuckGo"); `None` shows the
/// template's host.
/// `sites`: names and addresses of the sites offered below it.
pub fn html(
    theme: &Theme,
    search_template: &str,
    search_name: Option<&str>,
    sites: &[(String, String)],
    icons: &mut IconSheet<'_>,
) -> String {
    let (form, name) = match SearchForm::parse(search_template) {
        Some(form) => {
            let name = search_name.map_or_else(|| form.host.clone(), str::to_owned);
            (form, name)
        }
        None => (
            SearchForm::parse(FALLBACK_TEMPLATE)
                .expect("the fallback template is a valid search form"),
            FALLBACK_NAME.to_owned(),
        ),
    };
    let scheme = match theme.scheme {
        ColorScheme::Light => "light",
        ColorScheme::Dark => "dark",
    };
    let (bg, text, field, line, accent, on_accent, muted) = (
        hex(theme.ntp_background),
        hex(theme.ntp_text),
        hex(theme.ntp_field),
        hex(theme.surface_line),
        hex(theme.accent),
        hex(theme.highlight_text),
        hex(theme.omnibox_placeholder),
    );
    let mut out = String::with_capacity(2048);
    let _ = write!(
        out,
        "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>New Tab</title>\
<meta name=\"color-scheme\" content=\"{scheme}\">\n<style>\
html,body{{margin:0;background:{bg};color:{text};font-family:system-ui,sans-serif}}\
main{{max-width:600px;margin:22vh auto 0;padding:0 24px;text-align:center}}\
h1{{font-size:56px;font-weight:300;letter-spacing:2px;margin:0 0 32px}}\
form{{display:flex;gap:8px}}\
input{{flex:1;font-size:16px;padding:12px 20px;border:1px solid {line};border-radius:24px;\
background:{field};color:{text};outline:none}}\
input:focus{{border-color:{accent}}}\
input::placeholder{{color:{muted}}}\
button{{font-size:15px;padding:12px 22px;border:0;border-radius:24px;background:{accent};color:{on_accent}}}\
p{{font-size:13px;color:{muted};margin-top:20px}}\
</style></head>\n<body><main><h1>Lumen</h1>\
<form method=\"get\" action=\"{action}\" role=\"search\">",
        action = esc(&form.action),
    );
    for (name, value) in &form.hidden {
        let _ = write!(
            out,
            "<input type=\"hidden\" name=\"{}\" value=\"{}\">",
            esc(name),
            esc(value)
        );
    }
    let _ = writeln!(
        out,
        "<input type=\"text\" name=\"{query}\" placeholder=\"Search {name}\" \
autocomplete=\"off\" autofocus aria-label=\"Search\"><button type=\"submit\">Search</button>\
</form><p>Or type an address in the bar above.</p>",
        query = esc(&form.query),
        name = esc(&name),
    );
    if !sites.is_empty() {
        let hover = &field;
        let _ = write!(
            out,
            "<style>nav{{display:grid;grid-template-columns:repeat(4,1fr);gap:4px;margin-top:36px}}\
nav a{{display:block;min-width:0;padding:14px 8px 10px;border-radius:4px;color:{text};\
font-size:12px;text-decoration:none}}nav a:hover{{background:{hover}}}\
nav a:focus-visible{{outline:2px solid {accent}}}\
nav b{{display:block;margin-top:10px;font-weight:400;overflow:hidden;white-space:nowrap;\
text-overflow:ellipsis}}{base}nav .ic{{width:24px;height:24px;margin:0}}</style>\
<nav aria-label=\"Most visited\">",
            base = IconSheet::BASE,
        );
        for (title, url) in sites {
            let _ = write!(
                out,
                "<a href=\"{0}\" title=\"{1}\"><span class=\"{2}\"></span><b>{1}</b></a>",
                esc(url),
                esc(title),
                icons.class(url),
            );
        }
        out.push_str("</nav>");
        out.push_str(&icons.style());
    }
    out.push_str("</main></body></html>\n");
    out
}

/// A search template as a GET form: `action?hidden…&query=<input>`.
#[derive(Debug, PartialEq)]
struct SearchForm {
    action: String,
    /// The other query parameters, decoded (the form re-encodes them).
    hidden: Vec<(String, String)>,
    /// Name of the parameter whose value is the user's input.
    query: String,
    /// Shown in the placeholder without an engine name ("Search s.test").
    host: String,
}

impl SearchForm {
    /// `None` unless `template` is an `http(s)` URL whose `%s` is the whole
    /// value of one query parameter.
    fn parse(template: &str) -> Option<SearchForm> {
        let template = template.trim();
        let without_fragment = template.split('#').next().unwrap_or_default();
        let (action, query) = without_fragment.split_once('?')?;
        let rest = action
            .strip_prefix("https://")
            .or_else(|| action.strip_prefix("http://"))?;
        let host = rest.split(['/', ':']).next().unwrap_or_default();
        if host.is_empty() || action.contains("%s") {
            return None;
        }
        let mut hidden = Vec::new();
        let mut name = None;
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if v == "%s" && name.is_none() {
                name = Some(decode(k));
            } else if v.contains("%s") || k.contains("%s") {
                return None;
            } else {
                hidden.push((decode(k), decode(v)));
            }
        }
        let host = host.strip_prefix("www.").unwrap_or(host).to_owned();
        Some(SearchForm {
            action: action.to_owned(),
            hidden,
            query: name.filter(|n| !n.is_empty())?,
            host,
        })
    }
}

/// Decode `application/x-www-form-urlencoded` (`+` = space, `%XX`).
fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match (hex_val(b[i + 1]), hex_val(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h << 4 | l);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

/// `#rrggbb`.
fn hex(c: Color) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
}

/// Escape for HTML text and double-quoted attribute values.
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::icons::Icons;

    fn page(
        theme: &Theme,
        template: &str,
        name: Option<&str>,
        sites: &[(String, String)],
    ) -> String {
        let mut icons = Icons::default();
        super::html(
            theme,
            template,
            name,
            sites,
            &mut IconSheet::new(&mut icons),
        )
    }

    fn html(theme: &Theme, template: &str, name: Option<&str>) -> String {
        page(theme, template, name, &[])
    }

    #[test]
    fn sites_are_links_with_their_names_escaped() {
        let sites = [("A <b>".to_owned(), "https://a.test/?x=1&y=\"".to_owned())];
        let page = page(&Theme::default(), FALLBACK_TEMPLATE, None, &sites);
        assert!(page.contains("href=\"https://a.test/?x=1&amp;y=&quot;\""));
        assert!(page.contains("<b>A &lt;b&gt;</b>"));
        assert!(!page.to_ascii_lowercase().contains("<script"));
    }
    use crate::theme::{ThemeId, resolve};

    #[test]
    fn every_theme_page_is_small_and_script_free() {
        for id in ThemeId::ALL {
            let theme = resolve(id, ColorScheme::Dark);
            let page = html(&theme, FALLBACK_TEMPLATE, Some(FALLBACK_NAME));
            assert!(page.len() <= MAX_BYTES, "{id:?}: {} bytes", page.len());
            let lower = page.to_ascii_lowercase();
            assert!(!lower.contains("<script"), "{id:?}");
            assert!(!lower.contains(" onload=") && !lower.contains(" onclick="));
            assert!(!lower.contains("<img"), "{id:?}");
            assert!(page.contains(&hex(theme.ntp_background)), "{id:?}");
            assert!(page.contains(&hex(theme.ntp_text)), "{id:?}");
        }
        let dark = html(
            &resolve(ThemeId::Dark, ColorScheme::Light),
            FALLBACK_TEMPLATE,
            None,
        );
        assert!(dark.contains("content=\"dark\""));
    }

    #[test]
    fn form_targets_the_search_engine() {
        let theme = Theme::default();
        let page = html(
            &theme,
            "https://html.duckduckgo.com/html/?q=%s",
            Some("DuckDuckGo"),
        );
        assert!(page.contains("action=\"https://html.duckduckgo.com/html/\""));
        assert!(page.contains("name=\"q\""));
        assert!(page.contains("placeholder=\"Search DuckDuckGo\""));
        // A custom engine without a name shows its host.
        let page = html(&theme, "https://www.s.test/find?q=%s", None);
        assert!(page.contains("placeholder=\"Search s.test\""));

        let page = html(
            &theme,
            "https://en.wikipedia.org/w/index.php?title=Special:Search&search=%s",
            Some("Wikipedia"),
        );
        assert!(page.contains("action=\"https://en.wikipedia.org/w/index.php\""));
        assert!(page.contains("<input type=\"hidden\" name=\"title\" value=\"Special:Search\">"));
        assert!(page.contains("name=\"search\""));

        // `%s` in the path, a non-HTTP scheme or no `%s`: DuckDuckGo HTML.
        for bad in [
            "https://example.com/search/%s",
            "javascript:alert(1)//?q=%s",
            "about:settings?theme=%s",
            "https://example.com/?q=x",
            "",
        ] {
            let page = html(&theme, bad, None);
            assert!(
                page.contains("action=\"https://html.duckduckgo.com/html/\""),
                "{bad}"
            );
            assert!(page.contains("placeholder=\"Search DuckDuckGo\""), "{bad}");
        }
    }

    #[test]
    fn action_and_parameters_are_escaped() {
        let page = html(
            &Theme::default(),
            "https://evil.test/\"><script>x</script>?a=%22%3Cb%3E&q=%s",
            Some("<b>"),
        );
        assert!(!page.to_ascii_lowercase().contains("<script"));
        assert!(
            page.contains("action=\"https://evil.test/&quot;&gt;&lt;script&gt;x&lt;/script&gt;\"")
        );
        assert!(page.contains("name=\"a\" value=\"&quot;&lt;b&gt;\""));
        assert!(page.contains("placeholder=\"Search &lt;b&gt;\""));
    }

    #[test]
    fn decodes_form_encoding() {
        assert_eq!(decode("a+b%20c%zz%4"), "a b c%zz%4");
        assert_eq!(decode("%E2%9C%93"), "\u{2713}");
    }
}
