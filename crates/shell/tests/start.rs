//! Command lines that open no browser. (Always with a profile of their own
//! and `--headless`, should one of them open one after all.)
#![cfg(windows)]

use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn run(name: &str, arg: &str) -> Output {
    let profile = std::env::temp_dir().join(format!("lumen-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&profile).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_lumen"))
        .args(["--headless", arg])
        .env("APPDATA", &profile)
        .env("LOCALAPPDATA", &profile)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > until {
            child.kill().unwrap();
            panic!("{arg} opened the browser");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let written = std::fs::read_dir(&profile).unwrap().count();
    std::fs::remove_dir_all(&profile).unwrap();
    assert_eq!(written, 0, "{arg} wrote to the profile");
    child.wait_with_output().unwrap()
}

#[test]
fn the_version_is_said_without_a_browser() {
    let out = run("version", "--version");
    assert!(out.status.success());
    let said = String::from_utf8(out.stdout).unwrap();
    assert_eq!(said.trim(), concat!("Lumen ", env!("CARGO_PKG_VERSION")));
}

#[test]
fn unknown_switches_open_nothing() {
    let out = run("unknown", "--no-such-switch");
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("--no-such-switch")
    );
}
