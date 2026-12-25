//! Windows' protections of the running browser, asked for from outside.
#![cfg(windows)]

use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::*;

/// A headless browser with a profile of its own; ends with the test.
struct Lumen(Child, std::path::PathBuf);

impl Lumen {
    fn start(name: &str, hardening: bool) -> Lumen {
        let profile = std::env::temp_dir().join(format!("lumen-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&profile).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_lumen"));
        command
            .args(["--headless", "about:blank"])
            .env("LUMEN_AUTOMATION", "1")
            .env("APPDATA", &profile)
            .env("LOCALAPPDATA", &profile)
            .env_remove("LUMEN_NO_HARDENING")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if !hardening {
            command.env("LUMEN_NO_HARDENING", "1");
        }
        Lumen(command.spawn().unwrap(), profile)
    }

    fn policy(&self, policy: PROCESS_MITIGATION_POLICY) -> u32 {
        use std::os::windows::io::AsRawHandle;
        let mut flags = 0u32;
        let process: HANDLE = self.0.as_raw_handle();
        // SAFETY: a live process handle; the policies asked for are one word.
        let ok = unsafe {
            GetProcessMitigationPolicy(process, policy, (&raw mut flags).cast(), size_of::<u32>())
        };
        assert_ne!(ok, 0);
        flags
    }
}

impl Drop for Lumen {
    fn drop(&mut self) {
        let _ = self.0.stdin.take().map(|mut to| to.write_all(b"quit\n"));
        let end = Instant::now() + Duration::from_secs(10);
        while matches!(self.0.try_wait(), Ok(None)) {
            if Instant::now() > end {
                let _ = self.0.kill();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

const POLICIES: [(PROCESS_MITIGATION_POLICY, u32); 5] = [
    // Each library at another address in 64 bits, whatever it says.
    (ProcessASLRPolicy, 0b111),
    (ProcessStrictHandleCheckPolicy, 0b11),
    (ProcessExtensionPointDisablePolicy, 1),
    (ProcessImageLoadPolicy, 0b111),
    (ProcessFontDisablePolicy, 1),
];

#[test]
fn the_browser_protects_itself() {
    let lumen = Lumen::start("hardened", true);
    let end = Instant::now() + Duration::from_secs(30);
    // (The last one is set last.)
    while lumen.policy(ProcessFontDisablePolicy) & 1 == 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    for (policy, bits) in POLICIES {
        assert_eq!(lumen.policy(policy) & bits, bits, "policy {policy}");
    }
}

#[test]
fn the_switch_turns_it_off() {
    let mut lumen = Lumen::start("unhardened", false);
    std::thread::sleep(Duration::from_secs(2));
    assert!(matches!(lumen.0.try_wait(), Ok(None)));
    assert_eq!(lumen.policy(ProcessStrictHandleCheckPolicy), 0);
    assert_eq!(lumen.policy(ProcessExtensionPointDisablePolicy), 0);
}

/// What the program file asks Windows' loader for: the libraries Lumen is
/// linked with from System32 only, and shadow stacks.
#[test]
fn the_program_file_is_marked() {
    let file = std::fs::read(env!("CARGO_BIN_EXE_lumen")).unwrap();
    let u16_at = |at: usize| u16::from_le_bytes([file[at], file[at + 1]]);
    let u32_at = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap());
    let pe = u32_at(0x3C) as usize;
    let optional = pe + 24;
    // IMAGE_DLLCHARACTERISTICS: high-entropy addresses, any address, no
    // execution of data.
    assert_eq!(u16_at(optional + 70) & 0x160, 0x160);
    let sections = optional + usize::from(u16_at(pe + 20));
    let offset = |address: u32| {
        (0..usize::from(u16_at(pe + 6)))
            .map(|i| sections + i * 40)
            .find_map(|section| {
                let start = u32_at(section + 12);
                let size = u32_at(section + 16);
                (start..start + size)
                    .contains(&address)
                    .then(|| (address - start + u32_at(section + 20)) as usize)
            })
            .expect("in a section")
    };
    let directory = |index: usize| {
        let at = optional + 112 + index * 8;
        assert_ne!(u32_at(at), 0, "no directory {index}");
        (offset(u32_at(at)), u32_at(at + 4) as usize)
    };
    const LOAD_CONFIG: usize = 10;
    const DEPENDENT_LOAD_FLAGS: usize = 78;
    let (config, _) = directory(LOAD_CONFIG);
    assert_eq!(u16_at(config + DEPENDENT_LOAD_FLAGS), 0x800);
    // IMAGE_DEBUG_TYPE_EX_DLLCHARACTERISTICS with ..._CET_COMPAT.
    const DEBUG: usize = 6;
    let (debug, len) = directory(DEBUG);
    let extended = (debug..debug + len)
        .step_by(28)
        .find(|entry| u32_at(entry + 12) == 20)
        .expect("extended characteristics");
    assert_eq!(u32_at(u32_at(extended + 24) as usize) & 1, 1);
}
