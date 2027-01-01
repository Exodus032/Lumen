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

/// The program file asks Windows' loader for the libraries Lumen is linked
/// with from System32 only.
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
    const LOAD_CONFIG: usize = 10;
    const DEPENDENT_LOAD_FLAGS: usize = 78;
    let directory = u32_at(optional + 112 + LOAD_CONFIG * 8);
    assert_ne!(directory, 0, "no load configuration");
    let config = offset(directory);
    assert_eq!(u16_at(config + DEPENDENT_LOAD_FLAGS), 0x800);
}

/// The libraries `file` cannot start without.
#[cfg(target_arch = "x86_64")]
fn libraries(file: &[u8]) -> Vec<String> {
    let at = |offset: usize, bytes: usize| {
        let bytes = file[offset..offset + bytes].iter().rev();
        bytes.fold(0, |number, &byte| number << 8 | usize::from(byte))
    };
    let header = at(0x3c, 4) + 4;
    let optional = header + 20;
    let sections = optional + at(header + 16, 2);
    let place = |address: usize| {
        let mut all = (0..at(header + 2, 2)).map(|n| sections + n * 40);
        let of = |section: &usize| {
            (at(section + 12, 4)..at(section + 12, 4) + at(section + 16, 4)).contains(&address)
        };
        let section = all.find(of).expect("a section");
        address - at(section + 12, 4) + at(section + 20, 4)
    };
    let list = place(at(optional + 120, 4));
    let names = (0..).map(|n| at(list + n * 20 + 12, 4));
    let names = names.take_while(|&name| name != 0).map(|name| {
        let name = &file[place(name)..];
        let end = name.iter().position(|&byte| byte == 0).unwrap();
        String::from_utf8_lossy(&name[..end]).to_lowercase()
    });
    names.collect()
}

/// A page with adverts has twenty processes; libraries they never use are a
/// third of each. (A new function of one of them belongs into `src/late.rs`.)
#[cfg(all(target_env = "gnu", target_arch = "x86_64"))]
#[test]
fn the_program_starts_with_few_libraries() {
    let mut all = libraries(&std::fs::read(env!("CARGO_BIN_EXE_lumen")).unwrap());
    all.retain(|name| !name.starts_with("api-ms-win-core-synch"));
    all.sort();
    all.dedup();
    let few = [
        "advapi32.dll",
        "bcrypt.dll",
        "bcryptprimitives.dll",
        "kernel32.dll",
        "msvcrt.dll",
        "ntdll.dll",
        "rpcrt4.dll",
        "ws2_32.dll",
    ];
    all.retain(|name| !few.contains(&name.as_str()));
    assert!(all.is_empty(), "{all:?}");
}
