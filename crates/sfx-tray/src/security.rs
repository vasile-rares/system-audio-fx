//! Who may connect to the pipe: only the user the tray runs as (D-48).
//!
//! This is the one place of the tray with `unsafe`: the Win32 security calls, wrapped into
//! `PipeSecurity` so that the rest of the crate sees a safe type.

use std::ffi::c_void;
use std::io;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
    TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{PCWSTR, PWSTR};

/// A `SECURITY_ATTRIBUTES` whose descriptor allows exactly the current user.
#[derive(Debug)]
pub struct PipeSecurity {
    descriptor: PSECURITY_DESCRIPTOR,
    attributes: SECURITY_ATTRIBUTES,
}

// SAFETY: the descriptor is private, allocated once, never mutated and freed only in `Drop`;
// sharing a pointer to immutable memory between threads is fine.
unsafe impl Send for PipeSecurity {}
unsafe impl Sync for PipeSecurity {}

impl PipeSecurity {
    pub fn for_current_user() -> io::Result<Self> {
        let sid = current_user_sid()?;
        // D:P = protected DACL (inherits nothing); A = allow; GA = generic all; then the SID.
        let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid})\0").encode_utf16().collect();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is a NUL-terminated UTF-16 string that outlives the call;
        // `descriptor` is a valid out-pointer. On success Windows allocates the descriptor
        // with LocalAlloc and we free it in `Drop`.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }
        .map_err(io::Error::other)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(0),
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        Ok(Self {
            descriptor,
            attributes,
        })
    }

    /// The pointer `create_with_security_attributes_raw` wants. Valid while `self` is.
    pub fn as_raw(&self) -> *mut c_void {
        std::ptr::from_ref(&self.attributes).cast_mut().cast()
    }

    /// The descriptor as SDDL text, for tests and logs.
    pub fn sddl(&self) -> io::Result<String> {
        let mut text = PWSTR::null();
        // SAFETY: the descriptor is valid; `text` is a valid out-pointer. Windows allocates
        // the string with LocalAlloc; it is copied and freed below.
        unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                self.descriptor,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                None,
            )
        }
        .map_err(io::Error::other)?;
        // SAFETY: on success `text` is a NUL-terminated string we own.
        let result = unsafe { text.to_string() }.map_err(io::Error::other);
        // SAFETY: allocated by LocalAlloc in the call above, freed once.
        unsafe { LocalFree(Some(HLOCAL(text.0.cast()))) };
        result
    }
}

impl Drop for PipeSecurity {
    fn drop(&mut self) {
        // SAFETY: the descriptor came from LocalAlloc in `for_current_user` and is freed once.
        unsafe { LocalFree(Some(HLOCAL(self.descriptor.0))) };
    }
}

/// The SID of the user this process runs as, as text (`S-1-5-21-...`).
pub fn current_user_sid() -> io::Result<String> {
    let mut token = HANDLE::default();
    // SAFETY: `token` is a valid out-pointer; the handle is closed below.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        .map_err(io::Error::other)?;
    let sid = user_sid_of(token);
    // SAFETY: `token` was opened above and is closed once.
    let _ = unsafe { CloseHandle(token) };
    sid
}

fn user_sid_of(token: HANDLE) -> io::Result<String> {
    // First call: ask how many bytes TOKEN_USER needs (it fails with "insufficient buffer").
    let mut needed = 0_u32;
    // SAFETY: a null buffer of length 0 is the documented way to query the size.
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
    // u64 elements keep the buffer 8-byte aligned, as TOKEN_USER needs.
    let mut buffer = vec![0_u64; (needed as usize).div_ceil(8).max(1)];
    // SAFETY: the buffer is at least `needed` bytes and aligned.
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
    }
    .map_err(io::Error::other)?;
    // SAFETY: the call above filled the buffer with a TOKEN_USER whose SID pointer points
    // into the same buffer, which is alive for the rest of this function.
    let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut text = PWSTR::null();
    // SAFETY: `sid` is valid (see above); `text` is a valid out-pointer.
    unsafe { ConvertSidToStringSidW(sid, &mut text) }.map_err(io::Error::other)?;
    // SAFETY: on success `text` is a NUL-terminated string we own; freed right after.
    let result = unsafe { text.to_string() }.map_err(io::Error::other);
    // SAFETY: allocated by LocalAlloc in `ConvertSidToStringSidW`, freed once.
    unsafe { LocalFree(Some(HLOCAL(text.0.cast()))) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pipe_gives_full_access_to_the_current_user_and_nobody_else() {
        let security = PipeSecurity::for_current_user().unwrap();
        let sddl = security.sddl().unwrap();
        let sid = current_user_sid().unwrap();
        assert!(sid.starts_with("S-1-5-"), "{sid}");
        // D:P = a protected DACL (nothing inherited), one allow entry: generic-all for our SID.
        assert_eq!(sddl, format!("D:P(A;;GA;;;{sid})"));
    }

    #[test]
    fn the_attributes_point_at_a_live_descriptor() {
        let security = PipeSecurity::for_current_user().unwrap();
        assert!(!security.as_raw().is_null());
    }
}
