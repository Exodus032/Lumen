//! Saved passwords as a CSV file, the way browsers and password managers hand
//! them to each other.

use lumen_common::Url;

/// Longest file read (thousands of passwords are a few 100 KB).
pub const MAX_FILE: u64 = 16 << 20;

/// A password read from a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub origin: String,
    pub username: String,
    pub password: String,
}

/// The rows of `text`: fields in quotes may hold anything, a quote twice.
fn rows(text: &str, separator: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let (mut row, mut field) = (Vec::new(), String::new());
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            '"' if quoted || field.is_empty() => quoted = !quoted,
            _ if quoted => field.push(c),
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            _ if c == separator => row.push(std::mem::take(&mut field)),
            _ => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// The passwords in the CSV `text` of Chrome, Edge, Firefox, Safari or a
/// password manager, and how many lines were left out (no web address or no
/// password). `Err`: what is wrong with the file.
pub fn read(text: &str) -> Result<(Vec<Entry>, usize), &'static str> {
    let text = text.trim_start_matches('\u{feff}');
    let head = text.lines().next().unwrap_or_default();
    let separator = if head.contains(',') { ',' } else { ';' };
    let mut rows = rows(text, separator).into_iter();
    let names: Vec<String> = rows
        .next()
        .unwrap_or_default()
        .iter()
        .map(|n| n.trim().to_ascii_lowercase())
        .collect();
    let column = |known: &[&str]| known.iter().find_map(|k| names.iter().position(|n| n == k));
    let url = column(&[
        "url",
        "login_uri",
        "website",
        "web site",
        "location",
        "site",
    ]);
    let username = column(&["username", "login_username", "user name", "login", "user"]);
    let password = column(&["password", "login_password"]);
    let (Some(url), Some(password)) = (url, password) else {
        return Err("It has no columns named \u{201c}url\u{201d} and \u{201c}password\u{201d}");
    };
    let (mut entries, mut skipped) = (Vec::new(), 0);
    for row in rows {
        let get = |i: usize| row.get(i).map_or("", |f| f.as_str());
        if row.iter().all(|f| f.is_empty()) {
            continue;
        }
        // (Some leave out the scheme.)
        let address = get(url).trim();
        let address = match address.contains("://") {
            true => Url::parse(address),
            false => Url::parse(&format!("https://{address}")),
        };
        match address {
            Ok(u) if matches!(u.scheme(), "http" | "https") && !get(password).is_empty() => {
                entries.push(Entry {
                    origin: u.origin().ascii_serialization(),
                    username: username.map_or("", get).to_owned(),
                    password: get(password).to_owned(),
                });
            }
            _ => skipped += 1,
        }
    }
    Ok((entries, skipped))
}

/// `entries` in the columns of Chrome.
pub fn write<'a>(entries: impl Iterator<Item = (&'a str, &'a str, &'a str)>) -> String {
    let mut out = "name,url,username,password,note\r\n".to_owned();
    for (origin, username, password) in entries {
        let name = Url::parse(origin)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_default();
        for field in [&name, &format!("{origin}/"), username, password] {
            if field.contains([',', '"', '\r', '\n']) || field.trim() != field {
                out.push('"');
                out.push_str(&field.replace('"', "\"\""));
                out.push('"');
            } else {
                out.push_str(field);
            }
            out.push(',');
        }
        out.push_str("\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(origin: &str, username: &str, password: &str) -> Entry {
        Entry {
            origin: origin.to_owned(),
            username: username.to_owned(),
            password: password.to_owned(),
        }
    }

    #[test]
    fn what_is_written_is_read_again() {
        let all = [
            ("https://a.test", "me", "plain"),
            ("http://b.test:8080", "", " \"q\",\r\nend "),
            ("https://c.test", "\u{e4};x", "=1+1"),
        ];
        let (entries, skipped) = read(&write(all.into_iter())).unwrap();
        assert_eq!(skipped, 0);
        assert_eq!(entries, all.map(|(o, u, p)| entry(o, u, p)));
    }

    #[test]
    fn files_of_others_are_understood() {
        let firefox = "\u{feff}\"url\",\"username\",\"password\",\"httpRealm\",\"formActionOrigin\"\n\
            \"https://a.test\",\"me\",\"p\"\"w\",,\"https://a.test\"\n";
        assert_eq!(
            read(firefox).unwrap(),
            (vec![entry("https://a.test", "me", "p\"w")], 0)
        );
        let manager = "folder,type,name,login_uri,login_username,login_password\n\
            ,login,A,a.test/login,me,pw\n,note,B,,,\n,login,C,androidapp://c,me,pw\n\n";
        assert_eq!(
            read(manager).unwrap(),
            (vec![entry("https://a.test", "me", "pw")], 2)
        );
        assert_eq!(
            read("Url;Password\nhttps://a.test/x;pw").unwrap().0.len(),
            1
        );
        assert!(read("a,b\n1,2").is_err() && read("").is_err());
    }
}
