//! Libraries of Windows that are loaded when something in them is called for
//! the first time, not with the program.
//!
//! The browser needs most of them in the end, its helpers and the processes of
//! sites next to none. Loaded with the program they take a process 1.4 MB and
//! ten milliseconds, and a page with adverts has twenty of those.
//!
//! What calls a function of a library finds its address in `__imp_<name>`, or
//! calls `<name>`, which goes there. The linker takes these from the library
//! only if nobody else has them, and comes to this file first: here the address
//! is at first that of code that loads the library, puts the right address
//! there and goes on to it. So this works for the crates of others, too. (GNU's linker has no switch for it.) A function
//! not listed here is linked as ever, and its library loaded at once:
//! `tests/hardening.rs` looks at that.

use std::ffi::{CStr, c_void};
use std::sync::atomic::{AtomicPtr, Ordering};

use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExA,
};

/// A function and where its address is.
#[repr(C)]
struct Entry {
    library: &'static CStr,
    name: &'static CStr,
    slot: &'static AtomicPtr<c_void>,
}

/// Finds the function. Whoever calls it for the first time goes on with that.
extern "C" fn find(entry: &Entry) -> *const c_void {
    // SAFETY: both names are terminated; libraries come from System32 only and
    // are never let go of. (The last error is part of what some calls say.)
    unsafe {
        let error = GetLastError();
        let library = entry.library.as_ptr().cast();
        let library = LoadLibraryExA(library, std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        let found = match library.is_null() {
            true => None,
            false => GetProcAddress(library, entry.name.as_ptr().cast()),
        };
        let Some(found) = found else {
            // (Windows would not have started the program.)
            eprintln!("lumen: {:?} has no {:?}", entry.library, entry.name);
            std::process::abort();
        };
        let found = found as *mut c_void;
        entry.slot.store(found, Ordering::Release);
        SetLastError(error);
        found
    }
}

/// With an [`Entry`] in `rax`: keeps what a call passes in registers, and goes
/// on to the function as if it had been called at once.
#[unsafe(naked)]
unsafe extern "C" fn first_call() {
    std::arch::naked_asm!(
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "sub rsp, 104",
        "movaps [rsp + 32], xmm0",
        "movaps [rsp + 48], xmm1",
        "movaps [rsp + 64], xmm2",
        "movaps [rsp + 80], xmm3",
        "mov rcx, rax",
        "call {find}",
        "movaps xmm0, [rsp + 32]",
        "movaps xmm1, [rsp + 48]",
        "movaps xmm2, [rsp + 64]",
        "movaps xmm3, [rsp + 80]",
        "add rsp, 104",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "jmp rax",
        find = sym find,
    );
}

macro_rules! late {
    ($($library:literal: $($name:ident)*;)*) => { $($(const _: () = {
        #[used]
        #[unsafe(export_name = concat!("__imp_", stringify!($name)))]
        static SLOT: AtomicPtr<c_void> = AtomicPtr::new(stub as *mut c_void);
        static ENTRY: Entry = Entry {
            library: $library,
            name: {
                const NAME: &str = concat!(stringify!($name), "\0");
                match CStr::from_bytes_with_nul(NAME.as_bytes()) {
                    Ok(name) => name,
                    Err(_) => unreachable!(),
                }
            },
            slot: &SLOT,
        };
        #[unsafe(naked)]
        unsafe extern "C" fn stub() {
            std::arch::naked_asm!(
                "lea rax, [rip + {entry}]",
                "jmp {first}",
                entry = sym ENTRY,
                first = sym first_call,
            );
        }
        #[unsafe(naked)]
        #[unsafe(export_name = stringify!($name))]
        unsafe extern "C" fn jump() {
            std::arch::naked_asm!("jmp [rip + {slot}]", slot = sym SLOT);
        }
    };)*)* };
}

late! {
    c"api-ms-win-core-winrt-error-l1-1-0.dll":
        RoOriginateErrorW;
    c"api-ms-win-core-winrt-l1-1-0.dll":
        RoGetActivationFactory;
    c"combase.dll":
        CoTaskMemFree;
    c"comdlg32.dll":
        PrintDlgExW;
    c"crypt32.dll":
        CryptProtectData CryptUnprotectData;
    c"d3d11.dll":
        CreateDirect3D11DeviceFromDXGIDevice D3D11CreateDevice;
    c"dnsapi.dll":
        DnsFree DnsQuery_W;
    c"dwmapi.dll":
        DwmEnableBlurBehindWindow DwmGetWindowAttribute DwmSetWindowAttribute;
    c"dxgi.dll":
        CreateDXGIFactory1;
    c"gdi32.dll":
        AbortDoc BitBlt CreateBitmap CreateCompatibleBitmap CreateCompatibleDC CreateDCW
        CreateDIBSection CreateRectRgn DeleteDC DeleteObject EndDoc EndPage GetDeviceCaps
        SelectObject SetBitmapBits SetStretchBltMode StartDocW StartPage StretchDIBits;
    c"icu.dll":
        u_errorName u_strToLower u_strToUpper ubrk_close ubrk_first ubrk_getRuleStatus
        ubrk_next ubrk_open ubrk_setText ucal_close ucal_get ucal_getAttribute
        ucal_getCanonicalTimeZoneID ucal_getDefaultTimeZone ucal_getKeywordValuesForLocale
        ucal_getTimeZoneDisplayName ucal_getTimeZoneID ucal_getTimeZoneTransitionDate
        ucal_getType ucal_isWeekend ucal_open ucal_openTimeZones ucal_setMillis ucol_close
        ucol_getKeywordValuesForLocale ucol_open ucol_setAttribute ucol_strcollUTF8
        ucurr_getName ucurr_openISOCurrencies udat_close udat_format udat_formatForFields
        udat_getCalendar udat_open udat_toPattern udatpg_close udatpg_getBestPattern
        udatpg_open uenum_close uenum_next ufieldpositer_close ufieldpositer_next
        ufieldpositer_open uldn_close uldn_languageDisplayName uldn_openForContext
        uldn_regionDisplayName uldn_scriptDisplayName ulistfmt_close ulistfmt_format
        ulistfmt_openForType uloc_addLikelySubtags uloc_forLanguageTag uloc_getCountry
        uloc_getKeywordValue uloc_getLanguage uloc_getScript uloc_isRightToLeft
        uloc_minimizeSubtags uloc_toLanguageTag unum_close unum_formatDecimal
        unum_formatDouble unum_formatDoubleForFields unum_getAttribute unum_open
        unum_setAttribute unum_setTextAttribute unumf_close unumf_closeResult
        unumf_formatDouble unumf_openForSkeletonAndLocale unumf_openResult
        unumf_resultToString uplrules_close uplrules_getKeywords uplrules_openForType
        uplrules_select ureldatefmt_close ureldatefmt_format ureldatefmt_formatNumeric
        ureldatefmt_open;
    c"imm32.dll":
        ImmAssociateContextEx ImmGetCompositionStringW ImmGetContext ImmReleaseContext
        ImmSetCandidateWindow ImmSetCompositionWindow;
    c"iphlpapi.dll":
        GetAdaptersAddresses;
    c"mf.dll":
        MFCreateDeviceSource;
    c"mfplat.dll":
        MFCreateAttributes MFCreateDXGIDeviceManager MFCreateMFByteStreamOnStream
        MFCreateMediaType MFCreateMemoryBuffer MFCreateSample MFStartup MFTEnumEx;
    c"mfreadwrite.dll":
        MFCreateSourceReaderFromByteStream MFCreateSourceReaderFromMediaSource;
    c"mmdevapi.dll":
        ActivateAudioInterfaceAsync;
    c"ole32.dll":
        CoCreateFreeThreadedMarshaler CoCreateInstance CoIncrementMTAUsage CoInitializeEx
        CoUninitialize OleInitialize PropVariantClear PropVariantCopy RegisterDragDrop
        RevokeDragDrop RoGetAgileReference;
    c"oleaut32.dll":
        GetErrorInfo SafeArrayAccessData SafeArrayCreateVector SafeArrayDestroy
        SafeArrayGetElement SafeArrayPutElement SafeArrayUnaccessData SetErrorInfo
        SysAllocStringLen SysFreeString SysStringLen VariantClear VariantCopy;
    c"propsys.dll":
        PropVariantCompareEx PropVariantToBSTR PropVariantToBoolean PropVariantToDouble
        PropVariantToInt16 PropVariantToInt32 PropVariantToInt64 PropVariantToUInt16
        PropVariantToUInt32 PropVariantToUInt64 PropVariantToVariant VariantToBoolean
        VariantToDouble VariantToInt16 VariantToInt32 VariantToInt64 VariantToPropVariant
        VariantToUInt16 VariantToUInt32 VariantToUInt64;
    c"shell32.dll":
        DragFinish DragQueryFileW SHCreateItemFromParsingName SHQueryUserNotificationState
        ShellExecuteW SHGetKnownFolderPath;
    c"shlwapi.dll":
        AssocQueryStringW SHCreateMemStream;
    c"user32.dll":
        AdjustWindowRectEx CallWindowProcW ChangeDisplaySettingsExW ClientToScreen
        ClipCursor CloseClipboard CloseTouchInputHandle CreateIcon CreateIconIndirect
        CreateWindowExW DefWindowProcW DestroyCursor DestroyIcon DestroyWindow
        DispatchMessageW EmptyClipboard EnableMenuItem EnumDisplayMonitors EnumWindows
        GetActiveWindow GetAsyncKeyState GetClassNameW GetClientRect GetClipCursor
        GetClipboardData GetCursorPos GetDC GetDpiForWindow GetForegroundWindow GetKeyState
        GetKeyboardLayout GetKeyboardState GetMenu GetMonitorInfoW GetRawInputData
        GetRawInputDeviceInfoW GetSystemMenu GetSystemMetrics GetSystemMetricsForDpi
        GetTouchInputInfo GetWindowLongPtrW GetWindowLongW GetWindowPlacement GetWindowRect
        GetWindowTextLengthW GetWindowTextW InternalGetWindowText InvalidateRgn IsIconic
        IsProcessDPIAware IsWindowVisible IsZoomed LoadCursorW LoadImageW MapVirtualKeyExW
        MapVirtualKeyW MonitorFromPoint MonitorFromRect MonitorFromWindow
        MsgWaitForMultipleObjectsEx OpenClipboard PeekMessageW PostMessageW
        PostThreadMessageW RedrawWindow RegisterClassExW RegisterRawInputDevices
        RegisterTouchWindow RegisterWindowMessageA ReleaseCapture ReleaseDC ScreenToClient
        SendInput SendMessageW SetCapture SetClipboardData SetCursor SetCursorPos
        SetForegroundWindow SetMenuDefaultItem SetWindowDisplayAffinity SetWindowLongPtrW
        SetWindowLongW SetWindowPlacement SetWindowPos SetWindowTextW ShowCursor ShowWindow
        SystemParametersInfoA SystemParametersInfoW ToUnicode ToUnicodeEx TrackMouseEvent
        TrackPopupMenu TranslateMessage ValidateRect;
    c"userenv.dll":
        DeriveAppContainerSidFromAppContainerName GetUserProfileDirectoryW;
    c"uxtheme.dll":
        SetWindowTheme;
    c"winhttp.dll":
        WinHttpGetIEProxyConfigForCurrentUser;
    c"winmm.dll":
        timeBeginPeriod;
    c"winspool.drv":
        ClosePrinter DocumentPropertiesW EnumPrintersW GetDefaultPrinterW OpenPrinterW;
}
