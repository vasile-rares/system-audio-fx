//! `DllCanUnloadNow` depends on a process-wide object count, so it gets its own test binary:
//! tests in `com.rs` run in parallel and create objects of their own.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::ffi::c_void;
use std::ptr;

use sfx_apo::com::CLSID_SFX_APO;
use sfx_apo::dll::{DllCanUnloadNow, DllGetClassObject};
use windows::Win32::Foundation::{S_FALSE, S_OK};
use windows::Win32::Media::Audio::Apo::IAudioProcessingObject;
use windows::Win32::System::Com::IClassFactory;
use windows::core::{IUnknown, Interface};

#[test]
fn the_dll_unloads_only_when_nothing_of_ours_is_alive() {
    assert_eq!(DllCanUnloadNow(), S_OK, "nothing created yet");

    let mut raw: *mut c_void = ptr::null_mut();
    // SAFETY: valid GUID pointers and a valid out-pointer.
    let hr = unsafe { DllGetClassObject(&CLSID_SFX_APO, &IClassFactory::IID, &mut raw) };
    assert!(hr.is_ok());
    // SAFETY: on success `raw` is an owned IClassFactory pointer.
    let factory = unsafe { IClassFactory::from_raw(raw) };

    // SAFETY: plain COM calls.
    let apo: IAudioProcessingObject = unsafe { factory.CreateInstance(None::<&IUnknown>) }.unwrap();
    assert_eq!(DllCanUnloadNow(), S_FALSE, "an APO is alive");

    drop(apo);
    assert_eq!(DllCanUnloadNow(), S_OK, "the APO is gone");

    // The aggregated object (what audiodg creates). Interface pointers count on the outer
    // object (here: the class factory), only the inner IUnknown keeps the object alive.
    let outer: IUnknown = factory.cast().unwrap();
    // SAFETY: plain COM call.
    let inner: IUnknown = unsafe { factory.CreateInstance(&outer) }.unwrap();
    let apo: IAudioProcessingObject = inner.cast().unwrap();
    drop(apo);
    assert_eq!(
        DllCanUnloadNow(),
        S_FALSE,
        "the inner IUnknown is still held"
    );
    drop(inner);
    assert_eq!(
        DllCanUnloadNow(),
        S_OK,
        "the aggregate and its APO are gone"
    );

    // SAFETY: plain COM calls.
    unsafe { factory.LockServer(true) }.unwrap();
    assert_eq!(DllCanUnloadNow(), S_FALSE, "the server is locked");
    unsafe { factory.LockServer(false) }.unwrap();
    assert_eq!(DllCanUnloadNow(), S_OK, "the lock is released");
}
