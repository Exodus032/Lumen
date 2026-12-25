//! Data only the current Windows user can read (DPAPI).

/// Encrypt `data` for the current Windows user with DPAPI
/// (`CryptProtectData`, no UI). `None` when the
/// call fails.
pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
    crypt(data, true)
}

/// Decrypt a [`protect`] blob (`CryptUnprotectData`); `None` for
/// damaged blobs or ones of another user.
pub fn unprotect(blob: &[u8]) -> Option<Vec<u8>> {
    crypt(blob, false)
}

fn crypt(data: &[u8], protect: bool) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(data.len()).ok()?,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: `input` points at `data`, which outlives the call and is only
    // read; every optional pointer is null; on success the API allocates
    // `output.pbData` (`cbData` bytes) with LocalAlloc, copied out here and
    // released with `LocalFree` exactly once.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 || output.pbData.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Some(bytes)
    }
}
