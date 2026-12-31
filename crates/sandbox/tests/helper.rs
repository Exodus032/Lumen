//! Helper processes for real: what they cannot do, and what their end does to
//! others. (Without the test harness: the helpers are this program again.)

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if lumen_sandbox::broker::run_helper(&args, helper::serve) {
        return;
    }
    browser::rights();
    println!("rights: ok");
    browser::mitigations();
    println!("mitigations: ok");
    browser::the_end_of_a_helper();
    println!("the end of a helper: ok");
    browser::a_question_outlives_its_helper();
    println!("a question outlives its helper: ok");
    browser::only_the_cause_of_a_crash_fails();
    println!("only the cause of a crash fails: ok");
    browser::lies_end_the_helper();
    println!("lies end the helper: ok");
    browser::an_update_changes_nothing();
    println!("an update changes nothing: ok");
    browser::no_helper_at_all();
    println!("no helper at all: ok");
}

#[cfg(windows)]
const TRY: u8 = 1;
#[cfg(windows)]
const ECHO: u8 = 2;
#[cfg(windows)]
const CRASH: u8 = 3;

#[cfg(windows)]
mod helper {
    use std::net::{SocketAddr, TcpStream};
    use std::process::Command;
    use std::time::Duration;

    use lumen_sandbox::Role;
    use lumen_sandbox::channel::Answerer;
    use lumen_sandbox::wire::Reader;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc,
    };

    /// What worked, by name.
    fn rights(file: &str, port: u16) -> Vec<&'static str> {
        let folder = std::path::Path::new(file).parent().unwrap();
        let address = SocketAddr::from(([127, 0, 0, 1], port));
        // SAFETY: fresh memory, never used.
        let code = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        };
        let tried = [
            ("read a file", std::fs::read(file).is_ok()),
            ("list a folder", std::fs::read_dir(folder).is_ok()),
            (
                "write a file",
                std::fs::write(folder.join("new"), b"x").is_ok(),
            ),
            (
                "write to the temporary folder",
                std::fs::write(std::env::temp_dir().join("lumen-helper-test"), b"x").is_ok(),
            ),
            (
                "connect",
                TcpStream::connect_timeout(&address, Duration::from_secs(1)).is_ok(),
            ),
            (
                "start a program",
                Command::new(r"C:\Windows\System32\whoami.exe")
                    .output()
                    .is_ok(),
            ),
            (
                "see the user's environment",
                std::env::vars_os().any(|(name, _)| name == "USERPROFILE" || name == "PATH"),
            ),
            ("make code", !code.is_null()),
        ];
        tried
            .iter()
            .filter(|(_, ok)| *ok)
            .map(|(name, _)| *name)
            .collect()
    }

    pub fn serve(_: Role, mut to: Answerer) {
        while let Ok((tag, body)) = to.question() {
            let answered = match tag {
                super::TRY => {
                    let mut r = Reader::new(&body);
                    let worked = rights(r.str().unwrap(), r.u16().unwrap());
                    to.answer(0, worked.join(", ").into_bytes(), &[])
                }
                super::ECHO => to.answer(0, Vec::new(), &[&body]),
                super::CRASH => std::process::abort(),
                _ => return,
            };
            if answered.is_err() {
                return;
            }
        }
    }
}

#[cfg(windows)]
mod browser {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use lumen_sandbox::broker::{Broker, Fallback, Session};
    use lumen_sandbox::wire::Writer;
    use lumen_sandbox::{Failure, Role};
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::*;

    use super::{CRASH, ECHO, TRY};

    fn broker(role: Role) -> Arc<Broker> {
        Broker::new(
            std::env::current_exe().unwrap(),
            role,
            Fallback::Here,
            |_, _, e| panic!("{e}"),
        )
    }

    fn echo(session: &mut Session, data: &[u8]) -> Result<Vec<u8>, Failure> {
        let answer = session.ask(ECHO, &[], data)?;
        assert_eq!(answer.pixels, data.len());
        let mut out = Vec::new();
        session.pixels(answer.pixels, &mut out)?;
        Ok(out)
    }

    pub fn rights() {
        // Everything tried works here, so a refusal is the container's.
        let folder = std::env::temp_dir().join(format!("lumen-rights-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("cookies");
        std::fs::write(&file, b"secret").unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());

        let mut question = Writer::new();
        question.str(file.to_str().unwrap()).u16(port);
        let question = question.finish();
        for role in Role::ALL {
            let worked = broker(role)
                .ask(|session| session.ask(TRY, &question, &[]))
                .unwrap();
            let worked = String::from_utf8(worked.body).unwrap();
            assert_eq!(worked, "", "{}", role.name());
        }
        let left: Vec<_> = std::fs::read_dir(&folder).unwrap().collect();
        assert_eq!(left.len(), 1);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    fn policy(process: u32, policy: PROCESS_MITIGATION_POLICY) -> u32 {
        let mut flags = 0u32;
        // SAFETY: a process of ours; the policies asked for are one word.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_INFORMATION, 0, process);
            assert!(!process.is_null());
            let to = (&raw mut flags).cast();
            assert_ne!(GetProcessMitigationPolicy(process, policy, to, 4), 0);
            CloseHandle(process);
        }
        flags
    }

    /// As Windows reports them from outside.
    pub fn mitigations() {
        for role in Role::ALL {
            let broker = broker(role);
            let session = broker.session().unwrap();
            let id = broker.process_id().unwrap();
            let on = |which, bits: u32, what: &str| {
                assert_eq!(policy(id, which) & bits, bits, "{} {what}", role.name());
            };
            on(ProcessASLRPolicy, 0b111, "addresses");
            on(ProcessStrictHandleCheckPolicy, 0b11, "handles");
            on(ProcessExtensionPointDisablePolicy, 1, "extension points");
            on(ProcessImageLoadPolicy, 0b111, "library folders");
            on(ProcessFontDisablePolicy, 1, "fonts");
            on(ProcessSignaturePolicy, 1, "signatures");
            on(ProcessChildProcessPolicy, 1, "child processes");
            // (… and `AllowThreadOptOut` where WebAssembly runs.)
            let code = policy(id, ProcessDynamicCodePolicy) & 0b11;
            let expected = if role == Role::Site { 0b11 } else { 1 };
            assert_eq!(code, expected, "{} code", role.name());
            if role != Role::Site {
                on(ProcessUserShadowStackPolicy, 1, "shadow stacks");
            }
            drop(session);
        }
    }

    pub fn the_end_of_a_helper() {
        let broker = broker(Role::Pictures);
        let mut session = broker.session().unwrap();
        assert_eq!(echo(&mut session, b"one"), Ok(b"one".to_vec()));
        let (first, starts) = (broker.process_id(), broker.starts());
        assert_eq!(session.ask(CRASH, &[], &[]).unwrap_err(), Failure::Lost);
        assert!(session.guilty());
        // This conversation is over for good; the next one works.
        assert_eq!(echo(&mut session, b"two"), Err(Failure::Lost));
        let mut next = broker.session().unwrap();
        assert_eq!(echo(&mut next, b"three"), Ok(b"three".to_vec()));
        assert_ne!(broker.process_id(), first);
        assert_eq!(broker.starts(), starts + 1);
        // One that did nothing when its helper ended is not to blame.
        let mut other = broker.session().unwrap();
        assert!(other.ask(CRASH, &[], &[]).is_err());
        while echo(&mut next, b"four").is_ok() {}
        assert!(!next.guilty() || other.guilty());
    }

    /// Whatever ended it, and at whatever moment: a process is not gone at
    /// once, and what is asked meanwhile must not go to it.
    pub fn a_question_outlives_its_helper() {
        let broker = broker(Role::Pictures);
        let data = vec![7; 300_000];
        for round in 0..40 {
            assert_eq!(broker.ask(|s| echo(s, &data)).unwrap(), data);
            // SAFETY: a process this test started.
            unsafe {
                let process = OpenProcess(PROCESS_TERMINATE, 0, broker.process_id().unwrap());
                assert!(!process.is_null() && TerminateProcess(process, 1) != 0);
                CloseHandle(process);
            }
            let answer = broker.ask(|s| echo(s, &data));
            assert_eq!(answer.map(|a| a == data), Ok(true), "round {round}");
        }
    }

    pub fn only_the_cause_of_a_crash_fails() {
        let broker = broker(Role::Pictures);
        let over = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let others: Vec<_> = (0..3u8)
                .map(|n| {
                    let (broker, over) = (&broker, &over);
                    scope.spawn(move || {
                        let data = vec![n; 300_000];
                        while !over.load(Ordering::Relaxed) {
                            assert_eq!(broker.ask(|s| echo(s, &data)), Ok(data.clone()));
                        }
                    })
                })
                .collect();
            for _ in 0..5 {
                let crash = broker.ask(|s| s.ask(CRASH, &[], &[]).map(|_| ()));
                assert_eq!(crash, Err(Failure::Lost));
            }
            over.store(true, Ordering::Relaxed);
            for other in others {
                other.join().unwrap();
            }
        });
        // (Those that met others were tried once more, alone.)
        assert!(broker.starts() >= 5, "{} starts", broker.starts());
    }

    /// The program was moved away for a new one since it started: the helpers
    /// are of the old one.
    pub fn an_update_changes_nothing() {
        let own = std::env::current_exe().unwrap();
        let away = own.with_extension("old");
        std::fs::rename(&own, &away).unwrap();
        std::fs::write(&own, b"the next version").unwrap();
        let answer = broker(Role::Pictures).ask(|s| echo(s, b"still here"));
        std::fs::remove_file(&own).unwrap();
        std::fs::rename(&away, &own).unwrap();
        assert_eq!(answer, Ok(b"still here".to_vec()));
    }

    /// The role, and whether the browser decodes instead.
    static TOLD: std::sync::Mutex<Vec<(Role, bool)>> = std::sync::Mutex::new(Vec::new());

    pub fn no_helper_at_all() {
        let try_with = |fallback| {
            let broker = Broker::new(
                "no such program.exe".into(),
                Role::Media,
                fallback,
                |r, h, _| {
                    TOLD.lock().unwrap().push((r, h));
                },
            );
            for _ in 0..2 {
                let answer = broker.ask(|s| s.ask(ECHO, &[], &[]).map(|_| ()));
                assert_eq!(answer, Err(Failure::Unavailable));
            }
            (
                broker.given_up(),
                std::mem::take(&mut *TOLD.lock().unwrap()),
            )
        };
        let told = |here| (Role::Media, here);
        assert_eq!(try_with(Fallback::Here), (true, vec![told(true)]));
        assert_eq!(try_with(Fallback::Never), (false, vec![told(false); 2]));
        // Crashes are no reason to decode in the browser process.
        let broker = broker(Role::Pictures);
        assert!(broker.ask(|s| s.ask(CRASH, &[], &[]).map(|_| ())).is_err());
        assert!(!broker.given_up());
    }

    pub fn lies_end_the_helper() {
        let broker = broker(Role::Pictures);
        let mut session = broker.session().unwrap();
        let answer = session.ask(ECHO, &[], &[1, 2, 3]).unwrap();
        // More than announced is no lie of the helper's, but of ours: the
        // conversation is over either way.
        let mut out = Vec::new();
        assert_eq!(
            session.pixels(answer.pixels + 1, &mut out),
            Err(Failure::Lost)
        );
        assert!(session.guilty());
        let mut next = broker.session().unwrap();
        assert_eq!(echo(&mut next, b"on"), Ok(b"on".to_vec()));
    }
}
