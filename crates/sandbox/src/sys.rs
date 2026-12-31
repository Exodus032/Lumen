//! The Win32 calls of this crate.

use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
    SetHandleInformation, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Isolation::DeriveAppContainerSidFromAppContainerName;
use windows_sys::Win32::Security::{
    CreateRestrictedToken, DISABLE_MAX_PRIVILEGE, FreeSid, PSID, SECURITY_CAPABILITIES,
    TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
};
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
    SetDllDirectoryW,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, HeapEnableTerminationOnCorruption,
    HeapSetInformation, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::*;

/// `BOOL` to a result.
fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// A pipe: what reads, what writes.
pub fn pipe() -> io::Result<(File, File)> {
    let (mut read, mut write) = (null_mut(), null_mut());
    // SAFETY: both out pointers are valid; the handles are ours alone.
    unsafe {
        check(CreatePipe(&mut read, &mut write, null(), 64 << 10))?;
        Ok((File::from_raw_handle(read), File::from_raw_handle(write)))
    }
}

/// A block of memory both sides see.
pub struct Section {
    handle: OwnedHandle,
    view: *mut u8,
    len: usize,
}

// SAFETY: the view is valid in the whole process until the drop, and only
// used through `&self`/`&mut self` copies.
unsafe impl Send for Section {}

impl Section {
    pub fn new(len: usize) -> io::Result<Section> {
        // SAFETY: a new, unnamed block of the page file.
        let handle = unsafe {
            let handle = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                null(),
                PAGE_READWRITE,
                (len as u64 >> 32) as u32,
                len as u32,
                null(),
            );
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(handle)
        };
        Section::map(handle, len, FILE_MAP_READ)
    }

    fn map(handle: OwnedHandle, len: usize, access: u32) -> io::Result<Section> {
        // SAFETY: Windows checks the handle and that the block is this long.
        let view = unsafe { MapViewOfFile(handle.as_raw_handle(), access, 0, 0, len) };
        if view.Value.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Section {
            handle,
            view: view.Value.cast(),
            len,
        })
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// A handle of `process` (or of this one) that can write here.
    pub fn give(&self, process: Option<&OwnedHandle>) -> io::Result<u64> {
        give(&self.handle, process, Some(FILE_MAP_READ | FILE_MAP_WRITE))
    }

    /// The bytes (only for a section from [`given_section`]).
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: `given_section` mapped `self.len` bytes for writing, and in
        // this process nothing else refers to them. The browser never writes.
        unsafe { std::slice::from_raw_parts_mut(self.view, self.len) }
    }

    /// As [`Section::bytes_mut`], as pixels.
    pub fn pixels_mut(&mut self) -> &mut [u32] {
        // SAFETY: as there; a view begins at a multiple of 64 KiB, and every
        // bit pattern is a number.
        unsafe { std::slice::from_raw_parts_mut(self.view.cast(), self.len / 4) }
    }

    /// Copy the pixels from `at` on to `out`.
    pub fn copy_pixels(&self, at: usize, out: &mut [u32]) {
        assert!(at <= self.len / 4 && out.len() <= self.len / 4 - at);
        // SAFETY: as in `append_to`.
        unsafe {
            let from = self.view.cast::<u32>().add(at);
            std::ptr::copy_nonoverlapping(from, out.as_mut_ptr(), out.len());
        }
    }

    /// Append the bytes of `part` to `out`.
    pub fn append_to(&self, part: Range<usize>, out: &mut Vec<u8>) {
        assert!(part.start <= part.end && part.end <= self.len);
        out.reserve(part.len());
        // SAFETY: the view is `self.len` bytes long and `out` has the room.
        // The helper may write at any time (it should not): then the bytes
        // are others, which is all they can be. Nothing refers to the view.
        unsafe {
            let end = out.as_mut_ptr().add(out.len());
            std::ptr::copy_nonoverlapping(self.view.add(part.start), end, part.len());
            out.set_len(out.len() + part.len());
        }
    }

    /// Copy the bytes of `part` to `out`, which is as long.
    pub fn copy_to(&self, part: Range<usize>, out: &mut [u8]) {
        assert!(part.start <= part.end && part.end <= self.len && part.len() == out.len());
        // SAFETY: as in `append_to`: both are long enough, and the bytes are
        // what they are.
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.view.add(part.start),
                out.as_mut_ptr(),
                part.len(),
            );
        }
    }

    /// Put `bytes` at `at` (only for a section from [`given_section`]).
    pub fn fill(&self, at: usize, bytes: &[u8]) {
        assert!(at <= self.len && bytes.len() <= self.len - at);
        // SAFETY: as in `append_to`; the browser reads when it is told to.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.view.add(at), bytes.len()) };
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        let view = MEMORY_MAPPED_VIEW_ADDRESS {
            Value: self.view.cast(),
        };
        // SAFETY: mapped in `map`, unmapped once.
        unsafe { UnmapViewOfFile(view) };
    }
}

/// Where `program` is now. An update may have moved this process's own file
/// and put another in its place, whose helpers speak another version of the
/// conversations.
pub fn where_now(program: &Path) -> PathBuf {
    if !std::env::current_exe().is_ok_and(|own| own == program) {
        return program.to_owned();
    }
    let mut name = vec![0; 32 << 10];
    let mut len = name.len() as u32;
    // SAFETY: a buffer of the length told, and this process.
    let found = unsafe {
        QueryFullProcessImageNameW(
            GetCurrentProcess(),
            PROCESS_NAME_WIN32,
            name.as_mut_ptr(),
            &mut len,
        )
    };
    if found == 0 {
        return program.to_owned();
    }
    std::ffi::OsString::from_wide(&name[..len as usize]).into()
}

/// The section the browser gave this helper.
pub fn given_section(handle: u64, len: usize) -> io::Result<Section> {
    Section::map(given(handle), len, FILE_MAP_WRITE)
}

/// A handle that the browser put into this process.
fn given(handle: u64) -> OwnedHandle {
    // SAFETY: the browser made the handle for this process and told this
    // place alone.
    unsafe { OwnedHandle::from_raw_handle(handle as usize as RawHandle) }
}

pub fn given_pipe(handle: u64) -> File {
    given(handle).into()
}

/// Duplicate `handle` into `process` (`None`: this one).
fn give(
    handle: &impl AsRawHandle,
    process: Option<&OwnedHandle>,
    access: Option<u32>,
) -> io::Result<u64> {
    let mut out = null_mut();
    // SAFETY: live handles; the pseudo handle stands for this process.
    unsafe {
        let own = GetCurrentProcess();
        check(DuplicateHandle(
            own,
            handle.as_raw_handle(),
            process.map_or(own, |p| p.as_raw_handle()),
            &mut out,
            access.unwrap_or(0),
            0,
            if access.is_some() {
                0
            } else {
                DUPLICATE_SAME_ACCESS
            },
        ))?;
    }
    Ok(out as usize as u64)
}

/// Move a pipe end into `process`.
pub fn give_pipe(pipe: File, process: &OwnedHandle) -> io::Result<u64> {
    give(&pipe, Some(process), None)
}

/// What a helper is started with.
pub struct Limits {
    /// `PROCESS_CREATION_MITIGATION_POLICY*`, both words.
    pub mitigations: [u64; 2],
    /// Most memory the process may commit.
    pub memory: usize,
}

/// A process in an AppContainer without capabilities, alone in a job that
/// ends with the last handle to it.
pub struct Contained {
    pub process: OwnedHandle,
    job: OwnedHandle,
}

struct Sid(PSID);

impl Drop for Sid {
    fn drop(&mut self) {
        // SAFETY: allocated by `DeriveAppContainerSidFromAppContainerName`.
        unsafe { FreeSid(self.0) };
    }
}

/// The attributes of a new process; `Vec<usize>` for its alignment.
struct Attributes(Vec<usize>);

impl Attributes {
    fn new(count: u32) -> io::Result<Attributes> {
        let mut size = 0;
        // SAFETY: the first call only tells the size, the second one gets
        // that much.
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size);
            let mut list = vec![0usize; size.div_ceil(size_of::<usize>())];
            let at = list.as_mut_ptr().cast();
            check(InitializeProcThreadAttributeList(at, count, 0, &mut size))?;
            Ok(Attributes(list))
        }
    }

    /// `value` has to live until the process is made.
    fn set<T>(&mut self, attribute: usize, value: &T) -> io::Result<()> {
        // SAFETY: an initialized list; the caller keeps `value`.
        check(unsafe {
            UpdateProcThreadAttribute(
                self.0.as_mut_ptr().cast(),
                0,
                attribute,
                std::ptr::from_ref(value).cast(),
                size_of::<T>(),
                null_mut(),
                null(),
            )
        })
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: initialized in `new`.
        unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) };
    }
}

// `ProcThreadAttributeValue` of winbase.h.
const ATTRIBUTE_HANDLE_LIST: usize = 0x2_0002;
const ATTRIBUTE_MITIGATION_POLICY: usize = 0x2_0007;
const ATTRIBUTE_JOB_LIST: usize = 0x2_000D;
const ATTRIBUTE_CHILD_PROCESS_POLICY: usize = 0x2_000E;
/// `PROCESS_CREATION_CHILD_PROCESS_RESTRICTED`
const NO_CHILD_PROCESSES: u32 = 1;

/// `CreateAppContainerToken` of kernelbase.dll: the token a process in this
/// container has, together with the container's place for named objects (which
/// Windows' libraries need). `CreateProcess` calls it for an AppContainer,
/// too, but wants the container installed first: a folder and registry
/// entries of the user's. It is in no import library.
type CreateAppContainerToken =
    unsafe extern "system" fn(HANDLE, *const SECURITY_CAPABILITIES, *mut HANDLE) -> i32;

/// The user's token without privileges, in an AppContainer without
/// capabilities. Nothing about the container is stored on the computer.
fn contained_token(container: &str) -> io::Result<OwnedHandle> {
    let mut sid = Sid(null_mut());
    let container = wide(container);
    let access = TOKEN_ASSIGN_PRIMARY | TOKEN_DUPLICATE | TOKEN_QUERY;
    // SAFETY: a terminated name, valid out pointers, handles that are ours,
    // and no pointer to anything without a count of zero.
    unsafe {
        let hr = DeriveAppContainerSidFromAppContainerName(container.as_ptr(), &mut sid.0);
        if hr < 0 {
            return Err(io::Error::from_raw_os_error(hr));
        }
        let mut token = null_mut();
        check(OpenProcessToken(GetCurrentProcess(), access, &mut token))?;
        let own = OwnedHandle::from_raw_handle(token);
        check(CreateRestrictedToken(
            own.as_raw_handle(),
            DISABLE_MAX_PRIVILEGE,
            0,
            null(),
            0,
            null(),
            0,
            null(),
            &mut token,
        ))?;
        let without_privileges = OwnedHandle::from_raw_handle(token);
        let create = GetProcAddress(
            GetModuleHandleW(windows_sys::w!("kernelbase.dll")),
            windows_sys::s!("CreateAppContainerToken"),
        );
        let create = create.ok_or_else(io::Error::last_os_error)?;
        // (Its signature is above.)
        let create = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            CreateAppContainerToken,
        >(create);
        let capabilities = SECURITY_CAPABILITIES {
            AppContainerSid: sid.0,
            ..Default::default()
        };
        check(create(
            without_privileges.as_raw_handle(),
            &capabilities,
            &mut token,
        ))?;
        Ok(OwnedHandle::from_raw_handle(token))
    }
}

fn new_job(memory: usize) -> io::Result<OwnedHandle> {
    // SAFETY: a new unnamed job; the structures are plain numbers of the
    // sizes told.
    unsafe {
        let job = CreateJobObjectW(null(), null());
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(job);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.ProcessMemoryLimit = memory;
        check(SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size_of_val(&limits) as u32,
        ))?;
        // No clipboard, no windows of others, no desktop or display changes.
        let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
            UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
                | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                | JOB_OBJECT_UILIMIT_EXITWINDOWS
                | JOB_OBJECT_UILIMIT_GLOBALATOMS
                | JOB_OBJECT_UILIMIT_HANDLES
                | JOB_OBJECT_UILIMIT_READCLIPBOARD
                | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
                | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
        };
        check(SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectBasicUIRestrictions,
            std::ptr::from_ref(&ui).cast(),
            size_of_val(&ui) as u32,
        ))?;
        Ok(job)
    }
}

impl Contained {
    /// Start `program` with the argument `argument(control)`, `control` being
    /// the value of its handle for the reading end `control`. `container`
    /// names the AppContainer.
    pub fn start(
        program: &Path,
        argument: impl FnOnce(u64) -> String,
        control: File,
        container: &str,
        limits: &Limits,
    ) -> io::Result<Contained> {
        let token = contained_token(container)?;
        let job = new_job(limits.memory)?;
        let jobs: [HANDLE; 1] = [job.as_raw_handle()];
        let inherited: [HANDLE; 1] = [control.as_raw_handle()];
        // SAFETY: a live handle of ours.
        check(unsafe {
            SetHandleInformation(inherited[0], HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT)
        })?;
        let mut attributes = Attributes::new(4)?;
        attributes.set(ATTRIBUTE_HANDLE_LIST, &inherited)?;
        attributes.set(ATTRIBUTE_JOB_LIST, &jobs)?;
        attributes.set(ATTRIBUTE_MITIGATION_POLICY, &limits.mitigations)?;
        attributes.set(ATTRIBUTE_CHILD_PROCESS_POLICY, &NO_CHILD_PROCESSES)?;

        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of_val(&startup) as u32;
        startup.StartupInfo.dwFlags = STARTF_FORCEOFFFEEDBACK;
        startup.lpAttributeList = attributes.0.as_mut_ptr().cast();
        let argument = argument(inherited[0] as usize as u64);
        let mut command = wide(format!("\"{}\" {argument}", program.display()));
        let program = wide(program);
        // Of the user's environment only what Windows' own libraries need.
        let mut environment = Vec::new();
        for name in ["SystemDrive", "SystemRoot", "windir"] {
            if let Some(value) = std::env::var_os(name) {
                environment.extend(OsStr::new(name).encode_wide());
                environment.push(u16::from(b'='));
                environment.extend(wide(value));
            }
        }
        environment.extend([0, 0]);
        let folder = std::env::var_os("SystemRoot").map(wide);
        let mut made = PROCESS_INFORMATION::default();
        // SAFETY: every string is terminated, the attributes and what they
        // point to are alive, and both handles made become ours.
        unsafe {
            check(CreateProcessAsUserW(
                token.as_raw_handle(),
                program.as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                1,
                // (Detached: a console would need a process of its own.)
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | DETACHED_PROCESS,
                environment.as_ptr().cast(),
                folder.as_ref().map_or(null(), |f| f.as_ptr()),
                std::ptr::from_ref(&startup.StartupInfo),
                &mut made,
            ))?;
            drop(OwnedHandle::from_raw_handle(made.hThread));
            Ok(Contained {
                process: OwnedHandle::from_raw_handle(made.hProcess),
                job,
            })
        }
    }

    /// End it, and wait until it has ended: nobody turns to it any more.
    pub fn end(&self) {
        // SAFETY: live handles.
        unsafe {
            TerminateJobObject(self.job.as_raw_handle(), 1);
            WaitForSingleObject(self.process.as_raw_handle(), 2000);
        }
    }

    pub fn ended(&self) -> bool {
        // SAFETY: a live process handle.
        unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) == WAIT_OBJECT_0 }
    }

    pub fn id(&self) -> u32 {
        // SAFETY: as above.
        unsafe { GetProcessId(self.process.as_raw_handle()) }
    }
}

/// Set one policy of this process; its flags are the bits of a `u32` in all
/// structures used here.
pub fn set_policy(policy: PROCESS_MITIGATION_POLICY, flags: u32) -> io::Result<()> {
    // SAFETY: the flags word is the whole structure.
    check(unsafe {
        SetProcessMitigationPolicy(policy, std::ptr::from_ref(&flags).cast(), size_of::<u32>())
    })
}

pub fn heap_ends_on_corruption() -> io::Result<()> {
    // SAFETY: this class takes no data.
    check(unsafe {
        HeapSetInformation(
            null_mut(),
            HeapEnableTerminationOnCorruption,
            null::<c_void>(),
            0,
        )
    })
}

/// A fault in this process ends it at once: no message, no report.
pub fn faults_are_silent() {
    // SAFETY: flags only.
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX)
    };
}

/// Libraries come from System32 unless their full path is given.
pub fn libraries_from_system32() -> io::Result<()> {
    // SAFETY: a flag, and an empty terminated string (the current directory
    // is no place to look in either).
    unsafe {
        check(SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32))?;
        check(SetDllDirectoryW(wide("").as_ptr()))
    }
}
