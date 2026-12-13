//! The entry points Windows looks for in a COM DLL: `DllGetClassObject` and `DllCanUnloadNow`.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_POINTER, S_FALSE, S_OK,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::core::{
    BOOL, GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, Ref, Result, implement,
};

use crate::aggregate::Aggregate;
use crate::com::{CLSID_SFX_APO, LIVE_OBJECTS};
use crate::log;

/// Number of `LockServer(true)` calls not yet undone.
static SERVER_LOCKS: AtomicUsize = AtomicUsize::new(0);

#[implement(IClassFactory)]
struct ClassFactory;

impl IClassFactory_Impl for ClassFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Ref<IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> Result<()> {
        if ppvobject.is_null() || riid.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: checked non-null just above.
        log::debug(&format!("IClassFactory::CreateInstance iid={:?}", unsafe {
            *riid
        }));
        // SAFETY: checked non-null just above.
        unsafe { ppvobject.write(ptr::null_mut()) };
        // SAFETY: checked non-null above.
        let iid = unsafe { *riid };
        let outer = punkouter
            .as_ref()
            .map_or(ptr::null_mut(), Interface::as_raw);

        // COM rule: an aggregated object is created through its non-delegating IUnknown only.
        if !outer.is_null() && iid != IUnknown::IID {
            log::debug("CreateInstance: aggregation with a non-IUnknown iid refused");
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let inner = Aggregate::create(outer)?;
        if !outer.is_null() {
            // SAFETY: `ppvobject` is a valid out-pointer; the caller gets our one reference.
            unsafe { ppvobject.write(inner) };
            log::debug("CreateInstance: aggregated, returned the inner IUnknown");
            return Ok(());
        }

        // Not aggregated: ask the new object for the requested interface, then drop the
        // creation reference so only the caller's remains.
        // SAFETY: `inner` is the inner IUnknown of the object just made; the pointers are valid.
        let hr = unsafe {
            let vtable = &**inner.cast::<*const IUnknown_Vtbl>();
            let hr = (vtable.QueryInterface)(inner, riid, ppvobject);
            (vtable.Release)(inner);
            hr
        };
        log::debug(&format!("CreateInstance: query -> {hr:?}"));
        hr.ok()
    }

    fn LockServer(&self, flock: BOOL) -> Result<()> {
        if flock.as_bool() {
            SERVER_LOCKS.fetch_add(1, Ordering::SeqCst);
        } else {
            // Never below zero, even if a client unlocks too often.
            let _ =
                SERVER_LOCKS.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
        }
        Ok(())
    }
}

/// Windows calls this to get the factory that creates our APO.
///
/// # Safety
/// `rclsid` and `riid` must be valid GUID pointers and `ppv` a valid out-pointer.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    catch_unwind(AssertUnwindSafe(|| {
        if rclsid.is_null() || riid.is_null() || ppv.is_null() {
            return E_POINTER;
        }
        // SAFETY: non-null, valid by the caller's promise.
        let (clsid, iid) = unsafe { (*rclsid, *riid) };
        log::debug(&format!("DllGetClassObject clsid={clsid:?} iid={iid:?}"));
        // SAFETY: non-null, valid by the caller's promise.
        unsafe { ppv.write(ptr::null_mut()) };
        // SAFETY: as above.
        if unsafe { *rclsid } != CLSID_SFX_APO {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IClassFactory = ClassFactory.into();
        // SAFETY: `riid` and `ppv` are valid.
        unsafe { factory.query(riid, ppv) }
    }))
    .unwrap_or(E_FAIL)
}

/// Windows asks this before unloading the DLL: yes only if nothing of ours is alive.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if LIVE_OBJECTS.load(Ordering::SeqCst) == 0 && SERVER_LOCKS.load(Ordering::SeqCst) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}
