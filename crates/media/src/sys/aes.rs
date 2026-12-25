//! AES-128 blocks of the system's CNG (`bcrypt.dll`), which uses the
//! processor's AES instructions.

use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_AES_ECB_ALG_HANDLE, BCRYPT_KEY_HANDLE, BCryptDecrypt, BCryptDestroyKey, BCryptEncrypt,
    BCryptGenerateSymmetricKey,
};

/// A key, for whole blocks one by one (ECB).
pub struct Aes(BCRYPT_KEY_HANDLE);

// SAFETY: a CNG key handle belongs to no thread; `&self` calls pass no IV,
// the only state such a call changes.
unsafe impl Send for Aes {}

impl Aes {
    pub fn new(key: &[u8; 16]) -> Option<Aes> {
        let mut handle = std::ptr::null_mut();
        // SAFETY: the algorithm is a pseudo handle; CNG allocates the key
        // object itself (no buffer given) and copies the 16 key bytes.
        let status = unsafe {
            BCryptGenerateSymmetricKey(
                BCRYPT_AES_ECB_ALG_HANDLE,
                &mut handle,
                std::ptr::null_mut(),
                0,
                key.as_ptr(),
                key.len() as u32,
                0,
            )
        };
        (status >= 0).then_some(Aes(handle))
    }

    /// Encrypt the blocks of `data` in place; `false`: it failed.
    #[must_use]
    pub fn encrypt(&self, data: &mut [u8]) -> bool {
        let (at, len) = (data.as_mut_ptr(), data.len() as u32);
        let mut done = 0;
        // SAFETY: in- and output are the same `len` bytes, which CNG allows;
        // ECB takes no IV and no padding was asked for.
        let status = unsafe {
            BCryptEncrypt(
                self.0,
                at,
                len,
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
                at,
                len,
                &mut done,
                0,
            )
        };
        status >= 0 && done == len
    }

    /// The same for decrypting.
    #[must_use]
    pub fn decrypt(&self, data: &mut [u8]) -> bool {
        let (at, len) = (data.as_mut_ptr(), data.len() as u32);
        let mut done = 0;
        // SAFETY: as in `encrypt`.
        let status = unsafe {
            BCryptDecrypt(
                self.0,
                at,
                len,
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
                at,
                len,
                &mut done,
                0,
            )
        };
        status >= 0 && done == len
    }
}

impl Drop for Aes {
    fn drop(&mut self) {
        // SAFETY: the handle is owned and not used any more.
        unsafe { BCryptDestroyKey(self.0) };
    }
}
