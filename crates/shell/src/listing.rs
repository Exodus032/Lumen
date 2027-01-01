//! `about:history`, `about:bookmarks` and `about:downloads` (rendered by
//! `internal::Pages`):
//! day grouping and labels, history search and its cap, the pages' HTML and
//! their action URLs (`about:history?remove=…`, `?clear=all`,
//! `about:downloads?do=…&id=…`, `?clear=all`), which the shell applies only
//! from internal documents, like settings forms.

use std::fmt::Write as _;
use std::path::PathBuf;

use lumen_common::Url;
use lumen_import::Bookmark;

use crate::backups::Backup;
use crate::downloads::DownloadAction;
use crate::history::HistoryEntry;
use crate::icons::IconSheet;
use crate::internal::{esc, pct_encode};
use crate::settings::{SavedTab, SavedWindows};

pub const HISTORY_URL: &str = "about:history";
pub const DOWNLOADS_URL: &str = "about:downloads";

/// History rows on one page at most (the newest matches).
pub const HISTORY_PAGE_CAP: usize = 500;

const SECS_PER_DAY: i64 = 86_400;

/// A state change requested by a link on one of the pages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListAction {
    /// Forget one history entry; the page re-renders with search `q`.
    RemoveHistory { url: String, q: String },
    /// "Clear browsing data": all history.
    ClearHistory,
    /// Open an earlier session again, or only one of its windows.
    RestoreSession { id: String, window: Option<usize> },
    /// Forget a bookmark; the page re-renders with search `q`.
    RemoveBookmark { url: String, q: String },
    /// Give the bookmark of `url` another name and address.
    EditBookmark {
        url: String,
        title: String,
        to: String,
        q: String,
    },
    /// A button of download `id`.
    Download(u64, DownloadAction),
    /// "Clear all": forget the finished downloads (the files stay).
    ClearDownloads,
}

/// `about:history`, `about:bookmarks` or `about:downloads` (with or without
/// a query).
pub fn is_list_page(url: &Url) -> bool {
    url.scheme() == "about" && matches!(url.path(), "history" | "bookmarks" | "downloads")
}

/// The action `url` asks for; `None` for anything else (a plain or search
/// render, another page).
pub fn parse_action(url: &Url) -> Option<ListAction> {
    if url.scheme() != "about" {
        return None;
    }
    let get = |name: &str| {
        url.query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    };
    match url.path() {
        "history" => {
            if get("clear").as_deref() == Some("all") {
                return Some(ListAction::ClearHistory);
            }
            if let Some(id) = get("session") {
                let window = get("window").and_then(|n| n.parse().ok());
                return Some(ListAction::RestoreSession { id, window });
            }
            let url = get("remove").filter(|u| !u.is_empty())?;
            Some(ListAction::RemoveHistory {
                url,
                q: get("q").unwrap_or_default(),
            })
        }
        "bookmarks" => {
            let q = get("q").unwrap_or_default();
            if let Some(url) = get("remove").filter(|u| !u.is_empty()) {
                return Some(ListAction::RemoveBookmark { url, q });
            }
            Some(ListAction::EditBookmark {
                url: get("edit").filter(|u| !u.is_empty())?,
                title: get("title").unwrap_or_default(),
                to: get("to").unwrap_or_default(),
                q,
            })
        }
        "downloads" => {
            if get("clear").as_deref() == Some("all") {
                return Some(ListAction::ClearDownloads);
            }
            let action = DownloadAction::parse(&get("do")?)?;
            Some(ListAction::Download(get("id")?.parse().ok()?, action))
        }
        _ => None,
    }
}

/// The URL that re-renders the history page after an action (search kept).
pub fn history_url(q: &str) -> Url {
    search_page(HISTORY_URL, q)
}

/// The URL that re-renders the bookmarks page after an action.
pub fn bookmarks_url(q: &str) -> Url {
    search_page(crate::internal::BOOKMARKS_URL, q)
}

fn search_page(page: &str, q: &str) -> Url {
    let s = if q.is_empty() {
        page.to_owned()
    } else {
        format!("{page}?q={}", pct_encode(q))
    };
    Url::parse(&s).expect("about: URL")
}

/// The body of `about:bookmarks?q=…`: by folder, each with a form to change
/// it and a link to remove it.
pub fn bookmarks_body(items: &[Bookmark], q: &str, icons: &mut IconSheet<'_>) -> String {
    let page = crate::internal::BOOKMARKS_URL;
    let mut html = String::from("<h1>Bookmarks</h1>");
    if items.is_empty() {
        html.push_str(
            "<p class=\"muted\">No bookmarks yet. The star in the address bar adds one.</p>\
             <p><a href=\"about:settings#import\">Import bookmarks</a></p>",
        );
        return html;
    }
    let _ = write!(
        html,
        "<form action=\"{page}\" method=\"get\" class=\"row\">\
         <input class=\"wide\" name=\"q\" value=\"{}\" placeholder=\"Search bookmarks\"> \
         <button>Search</button></form>",
        esc(q)
    );
    let wanted = q.trim().to_lowercase();
    let found = |b: &&Bookmark| {
        wanted.is_empty()
            || b.title.to_lowercase().contains(&wanted)
            || b.url.to_lowercase().contains(&wanted)
    };
    let mut folder: Option<&[String]> = None;
    for b in items.iter().filter(found) {
        if folder != Some(b.folder.as_slice()) {
            if folder.is_some() {
                html.push_str("</section>");
            }
            folder = Some(b.folder.as_slice());
            let name = if b.folder.is_empty() {
                "Other bookmarks".to_owned()
            } else {
                b.folder.join(" / ")
            };
            let _ = write!(html, "<section><h2>{}</h2>", esc(&name));
        }
        let title = if b.title.trim().is_empty() {
            &b.url
        } else {
            &b.title
        };
        let host = Url::parse(&b.url).ok();
        let host = host.as_ref().and_then(Url::host_str).unwrap_or_default();
        let _ = write!(
            html,
            "<details class=\"mark\"><summary><span class=\"{6}\"></span><a href=\"{0}\">{1}</a> \
             <span class=\"muted small\">{2}</span><span class=\"kind muted small\">Edit</span></summary>\
             <form action=\"{page}\" method=\"get\" class=\"about\">\
             <input type=\"hidden\" name=\"edit\" value=\"{0}\">\
             <input type=\"hidden\" name=\"q\" value=\"{3}\">\
             <p class=\"row\"><label><span class=\"field\">Name</span>\
             <input type=\"text\" name=\"title\" value=\"{1}\"></label></p>\
             <p class=\"row\"><label><span class=\"field\">Address</span>\
             <input type=\"text\" name=\"to\" value=\"{0}\"></label></p>\
             <p class=\"row\"><button type=\"submit\">Save</button> \
             <a href=\"{page}?remove={4}&amp;q={5}\">Remove</a></p></form></details>",
            esc(&b.url),
            esc(title),
            esc(host),
            esc(q),
            pct_encode(&b.url),
            pct_encode(q),
            icons.class(&b.url),
        );
    }
    html.push_str(if folder.is_some() {
        "</section>"
    } else {
        "<p class=\"muted\">No matching bookmarks</p>"
    });
    html.push_str(&icons.style());
    html
}

/// The history entries matching `q` (case-insensitive, in title or URL),
/// newest first, at most [`HISTORY_PAGE_CAP`].
pub fn filter<'a>(entries: &'a [HistoryEntry], q: &str) -> Vec<&'a HistoryEntry> {
    let q = q.trim().to_lowercase();
    entries
        .iter()
        .rev()
        .filter(|e| {
            q.is_empty() || e.title.to_lowercase().contains(&q) || e.url.to_lowercase().contains(&q)
        })
        .take(HISTORY_PAGE_CAP)
        .collect()
}

/// (year, month 1–12, day 1–31) of `days` since 1970-01-01.
fn civil(days: i64) -> (i64, u32, u32) {
    // Howard Hinnant's `civil_from_days`.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// The local day number of Unix time `secs` (`offset`: local − UTC, s).
fn local_day(secs: u64, offset: i64) -> i64 {
    (secs as i64 + offset).div_euclid(SECS_PER_DAY)
}

/// The day heading for a visit at `secs`, seen at `now`: `Today`,
/// `Yesterday`, else `Monday, December 15, 2026`.
pub fn day_label(secs: u64, now: u64, offset: i64) -> String {
    let day = local_day(secs, offset);
    match local_day(now, offset) - day {
        0 => "Today".to_owned(),
        1 => "Yesterday".to_owned(),
        _ => {
            let (y, m, d) = civil(day);
            let weekday = WEEKDAYS[(day + 4).rem_euclid(7) as usize];
            format!("{weekday}, {} {d}, {y}", MONTHS[m as usize - 1])
        }
    }
}

/// Local clock time of `secs`: `9:41 AM`.
pub fn time_label(secs: u64, offset: i64) -> String {
    let in_day = (secs as i64 + offset).rem_euclid(SECS_PER_DAY);
    let (h, min) = (in_day / 3600, in_day % 3600 / 60);
    let (h12, half) = match h {
        0 => (12, "AM"),
        1..=11 => (h, "AM"),
        12 => (12, "PM"),
        _ => (h - 12, "PM"),
    };
    format!("{h12}:{min:02} {half}")
}

/// Local date and time of `secs`: `5/27/25, 3:41 PM`.
pub fn short_date(secs: u64, offset: i64) -> String {
    let (y, m, d) = civil(local_day(secs, offset));
    format!(
        "{m}/{d}/{:02}, {}",
        y.rem_euclid(100),
        time_label(secs, offset)
    )
}

/// `n` `what`s.
pub fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// How many tabs, and windows if there are several.
pub fn session_size(saved: &SavedWindows) -> String {
    let tabs = count(saved.tab_count(), "tab");
    match saved.windows.len() {
        1 => tabs,
        n => format!("{tabs} in {}", count(n, "window")),
    }
}

/// The sessions with pages that match `q`, to open them again.
fn sessions_section(
    html: &mut String,
    sessions: &[Backup],
    q: &str,
    now: u64,
    offset: i64,
    icons: &mut IconSheet<'_>,
) {
    let wanted = q.trim().to_lowercase();
    let shown = |t: &&SavedTab| {
        let url = t.url.as_str();
        url != crate::omnibox::NEW_TAB_URL
            && (wanted.is_empty()
                || t.title.to_lowercase().contains(&wanted)
                || url.to_lowercase().contains(&wanted))
    };
    let found = |b: &&Backup| {
        b.saved
            .windows
            .iter()
            .any(|w| w.tabs.iter().any(|t| shown(&t)))
    };
    let mut sessions = sessions.iter().filter(found).peekable();
    if sessions.peek().is_none() {
        return;
    }
    html.push_str("<section id=\"sessions\"><h2>Earlier sessions</h2>");
    for b in sessions {
        let _ = write!(
            html,
            "<details{}><summary>{}, {} <span class=\"muted small\">{}</span>\
             <a class=\"btn kind\" href=\"{HISTORY_URL}?session={}\">Open all</a></summary>\
             <div class=\"about\">",
            if wanted.is_empty() { "" } else { " open" },
            day_label(b.at, now, offset),
            time_label(b.at, offset),
            session_size(&b.saved),
            b.id,
        );
        for (i, w) in b.saved.windows.iter().enumerate() {
            let mut tabs = w.tabs.iter().filter(shown).peekable();
            if tabs.peek().is_none() {
                continue;
            }
            if b.saved.windows.len() > 1 {
                let _ = write!(
                    html,
                    "<p class=\"label\">Window {} <a class=\"btn\" \
                     href=\"{HISTORY_URL}?session={}&amp;window={i}\">Open window</a></p>",
                    i + 1,
                    b.id,
                );
            }
            for t in tabs {
                let url = t.url.as_str();
                let _ = write!(
                    html,
                    "<p><span class=\"{}\"></span><a href=\"{}\">{}</a> \
                     <span class=\"muted small\">{}</span></p>",
                    icons.class(url),
                    esc(url),
                    esc(if t.title.trim().is_empty() {
                        url
                    } else {
                        &t.title
                    }),
                    esc(t.url.host_str().unwrap_or_default()),
                );
            }
        }
        html.push_str("</div></details>");
    }
    html.push_str("</section>");
}

/// The body of `about:history?q=…` for `entries` (oldest first) at Unix
/// time `now` in a zone `offset` seconds east of UTC.
pub fn history_body(
    entries: &[HistoryEntry],
    sessions: &[Backup],
    q: &str,
    now: u64,
    offset: i64,
    icons: &mut IconSheet<'_>,
) -> String {
    let mut html = String::from("<h1>History</h1>");
    let _ = write!(
        html,
        "<form action=\"{HISTORY_URL}\" method=\"get\" class=\"row\">\
         <input class=\"wide\" name=\"q\" value=\"{}\" placeholder=\"Search history\"> \
         <button>Search</button></form>",
        esc(q)
    );
    sessions_section(&mut html, sessions, q, now, offset, icons);
    let rows = filter(entries, q);
    if rows.is_empty() {
        html.push_str(if q.trim().is_empty() {
            "<p class=\"muted\">Pages you visit show up here</p>"
        } else {
            "<p class=\"muted\">No matching pages</p>"
        });
    }
    let mut day = None;
    for e in rows {
        let d = local_day(e.last_visit, offset);
        if day != Some(d) {
            if day.is_some() {
                html.push_str("</table></section>");
            }
            day = Some(d);
            let _ = write!(
                html,
                "<section><h2>{}</h2><table>",
                day_label(e.last_visit, now, offset)
            );
        }
        let title = if e.title.trim().is_empty() {
            &e.url
        } else {
            &e.title
        };
        let host = Url::parse(&e.url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_default();
        let _ = write!(
            html,
            "<tr><td class=\"time muted\">{}</td>\
             <td><span class=\"{}\"></span><a href=\"{}\">{}</a> \
             <span class=\"muted small\">{}</span></td>\
             <td class=\"num\"><a class=\"x\" title=\"Remove from history\" \
             href=\"{HISTORY_URL}?remove={}&amp;q={}\">\u{00d7}</a></td></tr>",
            time_label(e.last_visit, offset),
            icons.class(&e.url),
            esc(&e.url),
            esc(title),
            esc(&host),
            pct_encode(&e.url),
            pct_encode(q)
        );
    }
    if day.is_some() {
        html.push_str("</table></section>");
    }
    html.push_str(&icons.style());
    if !entries.is_empty() {
        let _ = write!(
            html,
            "<p><a class=\"btn\" href=\"{HISTORY_URL}?clear=all\">Clear browsing data</a></p>"
        );
    }
    html
}

/// One download as `about:downloads` shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct DownloadRow {
    pub id: u64,
    pub name: String,
    pub path: PathBuf,
    pub from: Url,
    pub status: String,
    pub complete: bool,
    pub actions: &'static [DownloadAction],
}

/// The body of `about:downloads` (`rows` newest first).
pub fn downloads_body(rows: &[DownloadRow]) -> String {
    let mut html = String::from("<h1>Downloads</h1>");
    if rows.is_empty() {
        html.push_str("<p class=\"muted\">Files you download show up here</p>");
        return html;
    }
    html.push_str("<section><table>");
    for row in rows {
        let name = match row.complete.then(|| Url::from_file_path(&row.path).ok()) {
            Some(Some(file)) => {
                format!("<a href=\"{}\">{}</a>", esc(file.as_str()), esc(&row.name))
            }
            _ => esc(&row.name),
        };
        let mut buttons = String::new();
        for action in row.actions {
            let _ = write!(
                buttons,
                "<a class=\"btn\" href=\"{DOWNLOADS_URL}?do={}&amp;id={}\">{}</a> ",
                action.as_str(),
                row.id,
                action.label()
            );
        }
        let from = match row.from.scheme() {
            "http" | "https" => row.from.host_str().unwrap_or_default(),
            _ => "",
        };
        let dot = if from.is_empty() { "" } else { " \u{2022} " };
        let _ = write!(
            html,
            "<tr><td>{name}<div class=\"muted small\">{}{dot}{}</div></td>\
             <td class=\"num\">{buttons}</td></tr>",
            esc(&row.status),
            esc(from)
        );
    }
    let _ = write!(
        html,
        "</table></section><p><a class=\"btn\" href=\"{DOWNLOADS_URL}?clear=all\">Clear all</a></p>"
    );
    html
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::GlobalHistory;
    use crate::icons::Icons;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    // 2026-12-19 15:30 UTC, a Saturday.
    const NOW: u64 = 1_797_694_200;

    #[test]
    fn day_labels_and_times() {
        assert_eq!(day_label(NOW, NOW, 0), "Today");
        assert_eq!(day_label(NOW - 86_400, NOW, 0), "Yesterday");
        assert_eq!(
            day_label(NOW - 4 * 86_400, NOW, 0),
            "Tuesday, December 15, 2026"
        );
        assert_eq!(day_label(0, NOW, 0), "Thursday, January 1, 1970");
        assert_eq!(day_label(951_782_400, NOW, 0), "Tuesday, February 29, 2000");
        // 09:30 UTC: the day before "now" at UTC+9, the same day at UTC−8.
        assert_eq!(day_label(NOW - 6 * 3600, NOW, 9 * 3600), "Yesterday");
        assert_eq!(day_label(NOW - 6 * 3600, NOW, -8 * 3600), "Today");
        assert_eq!(time_label(NOW, 0), "3:30 PM");
        assert_eq!(time_label(NOW, -8 * 3600), "7:30 AM");
        assert_eq!(time_label(NOW - 15 * 3600 - 1800, 0), "12:00 AM");
        assert_eq!(time_label(NOW - 3 * 3600 - 1800, 0), "12:00 PM");
    }

    #[test]
    fn filter_is_newest_first_case_insensitive_and_capped() {
        let mut h = GlobalHistory::in_memory();
        h.add_visit(&u("https://rust-lang.org/"), "Rust Programming Language");
        h.add_visit(&u("https://example.com/"), "Example Domain");
        let titles: Vec<&str> = filter(h.entries(), "")
            .iter()
            .map(|e| e.title.as_str())
            .collect();
        assert_eq!(titles, ["Example Domain", "Rust Programming Language"]);
        assert_eq!(filter(h.entries(), "  RUST ").len(), 1);
        assert_eq!(filter(h.entries(), "example.com").len(), 1);
        assert!(filter(h.entries(), "nothing").is_empty());
        let mut many = GlobalHistory::in_memory();
        for i in 0..HISTORY_PAGE_CAP + 20 {
            many.add_visit(&u(&format!("https://a.test/{i}")), "");
        }
        let rows = filter(many.entries(), "a.test");
        assert_eq!(rows.len(), HISTORY_PAGE_CAP);
        assert_eq!(
            rows[0].url,
            format!("https://a.test/{}", HISTORY_PAGE_CAP + 19)
        );
    }

    #[test]
    fn earlier_sessions_open_whole_or_by_window() {
        let tab = |url: &str, title: &str| SavedTab {
            title: title.to_owned(),
            ..SavedTab::of_user(u(url))
        };
        let window = |tabs| crate::settings::SavedSession {
            tabs,
            ..Default::default()
        };
        let sessions = [Backup {
            id: "17-4".to_owned(),
            at: NOW - 86_400,
            saved: SavedWindows {
                windows: vec![
                    window(vec![
                        tab("https://a.test/?x=\"1", "A <b>"),
                        tab("about:newtab", ""),
                    ]),
                    window(vec![tab("https://b.test/", "Bees")]),
                ],
                running: false,
            },
        }];
        let html = |q: &str| {
            let mut icons = Icons::default();
            history_body(&[], &sessions, q, NOW, 0, &mut IconSheet::new(&mut icons))
        };
        let all = html("");
        assert!(all.contains("Yesterday, 3:30 PM") && all.contains("2 tabs in 2 windows"));
        assert!(all.contains("A &lt;b&gt;") && !all.contains("newtab"));
        let actions: Vec<_> = all
            .split("href=\"about:history?session=")
            .skip(1)
            .map(|s| s.split('"').next().unwrap().replace("&amp;", "&"))
            .map(|s| parse_action(&u(&format!("about:history?session={s}"))))
            .collect();
        let open = |window| {
            let id = "17-4".to_owned();
            Some(ListAction::RestoreSession { id, window })
        };
        assert_eq!(actions, [open(None), open(Some(0)), open(Some(1))]);
        // A search shows the matching tabs only.
        let bees = html("bee");
        assert!(bees.contains("Window 2") && !bees.contains("Window 1"));
        assert!(!html("wasps").contains("Earlier sessions"));
    }

    #[test]
    fn action_urls() {
        assert_eq!(parse_action(&u("about:history")), None);
        assert_eq!(parse_action(&u("about:history?q=rust")), None);
        assert_eq!(
            parse_action(&u(
                "about:history?remove=https%3A%2F%2Fa.test%2F%3Fx%3D1&q=a"
            )),
            Some(ListAction::RemoveHistory {
                url: "https://a.test/?x=1".into(),
                q: "a".into()
            })
        );
        assert_eq!(
            parse_action(&u("about:history?clear=all")),
            Some(ListAction::ClearHistory)
        );
        assert_eq!(parse_action(&u("about:history?clear=no")), None);
        assert_eq!(
            parse_action(&u("about:downloads?do=show&id=7")),
            Some(ListAction::Download(7, DownloadAction::ShowInFolder))
        );
        assert_eq!(parse_action(&u("about:downloads?do=show&id=x")), None);
        assert_eq!(
            parse_action(&u("about:downloads?clear=all")),
            Some(ListAction::ClearDownloads)
        );
        assert_eq!(parse_action(&u("https://a.test/history?clear=all")), None);
        assert_eq!(
            parse_action(&u(
                "about:bookmarks?edit=https%3A%2F%2Fa.test%2F&title=A&to=b.test"
            )),
            Some(ListAction::EditBookmark {
                url: "https://a.test/".into(),
                title: "A".into(),
                to: "b.test".into(),
                q: String::new()
            })
        );
        assert_eq!(parse_action(&u("about:bookmarks?q=x")), None);
        assert_eq!(history_url("").as_str(), "about:history");
        assert_eq!(history_url("a b").as_str(), "about:history?q=a%20b");
        let mark = |title: &str, url: &str| Bookmark {
            folder: vec!["Bar".into()],
            title: title.into(),
            url: url.into(),
        };
        let items = [
            mark("A \"<b>\"", "https://a.test/?x=1&y=2"),
            mark("Other", "https://b.test/"),
        ];
        let html = bookmarks_body(&items, "a.test", &mut IconSheet::new(&mut Icons::default()));
        assert!(!html.contains("b.test") && !html.contains("<b>"));
        let link = html.split("href=\"about:bookmarks?remove=").nth(1).unwrap();
        let link = link.split('"').next().unwrap().replace("&amp;", "&");
        assert_eq!(
            parse_action(&u(&format!("about:bookmarks?remove={link}"))),
            Some(ListAction::RemoveBookmark {
                url: "https://a.test/?x=1&y=2".into(),
                q: "a.test".into()
            })
        );
        // The remove link round-trips through the parser.
        let html = history_body(
            &{
                let mut h = GlobalHistory::in_memory();
                h.add_visit(&u("https://a.test/?x=1&y=<2>"), "A & B");
                h.entries().to_vec()
            },
            &[],
            "",
            NOW,
            0,
            &mut IconSheet::new(&mut Icons::default()),
        );
        assert!(html.contains("A &amp; B"));
        let href = html
            .split("href=\"about:history?remove=")
            .nth(1)
            .and_then(|s| s.split('"').next())
            .unwrap()
            .replace("&amp;", "&");
        assert_eq!(
            parse_action(&u(&format!("about:history?remove={href}"))),
            Some(ListAction::RemoveHistory {
                url: "https://a.test/?x=1&y=%3C2%3E".into(),
                q: String::new()
            })
        );
    }
}
