//! What the command line asks for, and whether this program may open the
//! user's own profile. Both are decided before anything of a profile is read.

use std::path::{Path, PathBuf};

const USAGE: &str = "usage: lumen [--version] [--size=WxH] [--position=X,Y] [--headless] \
                     [--disable-javascript] [--default-profile] [url…]";

/// Command-line options. What is none of them is a URL or a search, but
/// nothing that starts with `--`: a mistyped switch opens no window.
#[derive(Debug, Default, PartialEq)]
pub struct Options {
    pub size: Option<(u32, u32)>,
    /// Outer window position in physical desktop pixels (e.g. to open on
    /// a secondary monitor).
    pub position: Option<(i32, i32)>,
    /// `--headless`: the window exists (rendering, automation and captures
    /// work as usual) but is never shown: DWM-cloaked, no taskbar button,
    /// never activated.
    pub headless: bool,
    /// `--disable-javascript`: no script engine at all.
    pub no_javascript: bool,
    /// `--default-profile`: a test build may open the user's own profile.
    pub default_profile: bool,
    pub urls: Vec<String>,
}

/// What a command line asks for.
#[derive(Debug, PartialEq)]
pub enum Start {
    Browser(Options),
    /// `--version`: say it and end.
    Version,
    /// A switch Lumen does not have.
    Unknown(String),
}

impl Start {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Start {
        let mut opts = Options::default();
        for arg in args {
            if let Some(size) = arg.strip_prefix("--size=") {
                opts.size = size
                    .split_once(['x', 'X'])
                    .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                    .filter(|&(w, h): &(u32, u32)| w > 0 && h > 0);
            } else if let Some(pos) = arg.strip_prefix("--position=") {
                opts.position = pos
                    .split_once(',')
                    .and_then(|(x, y)| Some((x.trim().parse().ok()?, y.trim().parse().ok()?)));
            } else if !arg.starts_with("--") {
                opts.urls.push(arg);
            } else {
                match arg.as_str() {
                    "--headless" => opts.headless = true,
                    "--disable-javascript" => opts.no_javascript = true,
                    "--default-profile" => opts.default_profile = true,
                    "--version" => return Start::Version,
                    _ => return Start::Unknown(arg),
                }
            }
        }
        Start::Browser(opts)
    }
}

/// The options to start the browser with; ends the process when the command
/// line asks for something else or the profile is not for this program.
pub fn options(args: impl IntoIterator<Item = String>) -> Options {
    let end = |code, text: &str| -> ! {
        crate::sys::attach_console();
        if code == 0 {
            println!("{text}");
        } else {
            eprintln!("lumen: {text}");
        }
        std::process::exit(code)
    };
    let options = match Start::parse(args) {
        Start::Browser(options) => options,
        Start::Version => end(0, concat!("Lumen ", env!("CARGO_PKG_VERSION"))),
        Start::Unknown(arg) => end(2, &format!("unknown switch {arg}\n{USAGE}")),
    };
    let test_build = cfg!(debug_assertions)
        || std::env::current_exe().is_ok_and(|program| in_build_folder(&program));
    if test_build && !options.default_profile {
        let own = crate::sys::profile_folders();
        for (name, own) in ["APPDATA", "LOCALAPPDATA"].into_iter().zip(own) {
            let used = std::env::var_os(name).map(PathBuf::from);
            if used
                .zip(own)
                .is_some_and(|(used, own)| same_folder(&used, &own))
            {
                end(
                    2,
                    &format!(
                        "this is a test build and {name} is the user's own: point APPDATA and \
                         LOCALAPPDATA at another folder, or pass --default-profile"
                    ),
                );
            }
        }
    }
    options
}

/// Whether `program` lies anywhere below a folder cargo builds into (cargo
/// marks those).
fn in_build_folder(program: &Path) -> bool {
    program.ancestors().skip(1).any(|folder| {
        std::fs::read_to_string(folder.join("CACHEDIR.TAG"))
            .is_ok_and(|tag| tag.contains("created by cargo"))
    })
}

fn same_folder(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Start {
        Start::parse(args.iter().map(|&a| a.to_owned()))
    }

    fn browser(args: &[&str]) -> Options {
        match parse(args) {
            Start::Browser(options) => options,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn switches_and_addresses() {
        assert_eq!(
            browser(&[
                "--size=1920x1080",
                "--position=1950,-20",
                "--headless",
                "--disable-javascript",
                "--default-profile",
                "example.com",
                "foo --bar",
                "-5 + 3",
            ]),
            Options {
                size: Some((1920, 1080)),
                position: Some((1950, -20)),
                headless: true,
                no_javascript: true,
                default_profile: true,
                urls: ["example.com", "foo --bar", "-5 + 3"]
                    .map(String::from)
                    .into(),
            }
        );
        assert_eq!(browser(&["--size=0x5"]).size, None);
        assert_eq!(browser(&["--position=1,x"]).position, None);
    }

    #[test]
    fn unknown_switches_are_no_searches() {
        for arg in [
            "--help",
            "--Version",
            "--headless=new",
            "--lumen-helper=x",
            "--",
        ] {
            assert_eq!(parse(&["a.test", arg]), Start::Unknown(arg.to_owned()));
        }
        assert_eq!(parse(&["--headless", "--version"]), Start::Version);
    }

    #[test]
    fn programs_in_build_folders_are_told_from_installed_ones() {
        // This test itself is one cargo built.
        assert!(in_build_folder(&std::env::current_exe().unwrap()));
        let folder = std::env::temp_dir().join(format!("lumen-start-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        assert!(!in_build_folder(&folder.join("lumen.exe")));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn the_own_profile_is_known_by_any_spelling() {
        let [roaming, local] = crate::sys::profile_folders().map(Option::unwrap);
        assert_ne!(roaming, local);
        let spelled = roaming.join("..").join("ROAMING");
        assert!(same_folder(&spelled, &roaming));
        assert!(!same_folder(&std::env::temp_dir(), &roaming));
    }
}
