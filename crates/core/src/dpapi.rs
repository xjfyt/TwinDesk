//! Per-user DPAPI protection for bounded local records. Never requests UI.
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};

use std::io;

pub fn protect(data: &[u8], context: &[u8]) -> io::Result<Vec<u8>> {
    crypt(data, context, true)
}
pub fn unprotect(data: &[u8], context: &[u8]) -> io::Result<Vec<u8>> {
    crypt(data, context, false)
}
fn crypt(data: &[u8], context: &[u8], encrypt: bool) -> io::Result<Vec<u8>> {
    if data.len() > u32::MAX as usize || context.len() > u32::MAX as usize {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let blob = |bytes: &[u8]| CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: DPAPI reads the bounded input and entropy for this call
    // only. On success we copy and release its LocalAlloc buffer once.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(
                &blob(data),
                null(),
                &blob(context),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &blob(data),
                null_mut(),
                &blob(context),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 || out.pbData.is_null() {
            return Err(io::Error::last_os_error());
        }
        let result = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        Ok(result)
    }
}
