//! Authenticated NTFS ownership receipts. No log text or credential is in a receipt.
use std::{
    io,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};

/// Seal a receipt for the running Windows account.
pub fn seal(bytes: &[u8]) -> io::Result<Vec<u8>> {
    transform(bytes, true)
}
/// Verify a receipt sealed for this Windows account.
pub fn unseal(bytes: &[u8]) -> io::Result<Vec<u8>> {
    transform(bytes, false)
}
fn transform(bytes: &[u8], protect: bool) -> io::Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into().map_err(io::Error::other)?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    // SAFETY: input points into the live slice for this synchronous call; output
    // receives a LocalAlloc buffer. UI is disabled, optional arguments are null.
    let ok = unsafe {
        if protect {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: DPAPI returned cbData initialized bytes. Zero length needs no slice.
    let result = if output.cbData == 0 {
        Vec::new()
    } else {
        // SAFETY: a nonempty successful result has cbData initialized bytes.
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec()
    };
    // SAFETY: DPAPI transfers the buffer to the caller, with LocalFree as its destructor.
    unsafe { LocalFree(output.pbData.cast()) };
    Ok(result)
}
