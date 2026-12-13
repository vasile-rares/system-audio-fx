//! The COM object Windows actually sees: a hand-written, fully aggregable wrapper around `Apo`.
//!
//! `audiodg.exe` creates effect APOs with COM aggregation: `CreateInstance(outer, IID_IUnknown)`.
//! The rules (found the hard way, D-28..D-31):
//! - the factory returns a separate "inner" `IUnknown` that does not delegate;
//! - every *other* interface pointer must delegate `QueryInterface`, `AddRef` and `Release` to
//!   the outer object. The engine's wrapper relies on that: after asking the inner object for an
//!   interface it releases its own reference on the *outer* object to compensate for the
//!   `AddRef` it expects. Without delegation its count drops to zero early, the wrapper
//!   destroys itself and `audiodg.exe` crashes in its own code.
//!
//! `#[implement]` cannot do this, so this file builds the object by hand. The layout is a set of
//! "slots": a slot is `{ vtable pointer, back pointer }` and a COM interface pointer points at
//! one. Each interface has a static vtable whose methods forward to the real `Apo` behind it;
//! the `IUnknown` part of those vtables delegates to the outer object. Without aggregation the
//! outer object is the inner `IUnknown` itself, so everything shares one reference count.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{E_FAIL, E_NOINTERFACE, E_POINTER, HANDLE, S_OK};
use windows::Win32::Media::Audio::Apo::{
    APO_CONNECTION_DESCRIPTOR, APO_CONNECTION_PROPERTY, APO_NOTIFICATION,
    APO_NOTIFICATION_DESCRIPTOR, APO_REG_PROPERTIES, AUDIO_SYSTEMEFFECT, AUDIO_SYSTEMEFFECT_STATE,
    IAudioProcessingObject, IAudioProcessingObject_Vtbl, IAudioProcessingObjectConfiguration,
    IAudioProcessingObjectConfiguration_Vtbl, IAudioProcessingObjectNotifications,
    IAudioProcessingObjectNotifications_Vtbl, IAudioProcessingObjectRT,
    IAudioProcessingObjectRT_Vtbl, IAudioSystemEffects, IAudioSystemEffects_Vtbl,
    IAudioSystemEffects2, IAudioSystemEffects3, IAudioSystemEffects3_Vtbl,
};
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, Result};

use crate::com::{Apo, LIVE_OBJECTS};
use crate::log;

/// What an interface pointer points at.
#[repr(C)]
struct Slot {
    /// Must be the first field: a COM interface pointer points at its vtable pointer.
    vtable: *const c_void,
    aggregate: *const Aggregate,
}

impl Slot {
    const fn new(vtable: *const c_void) -> Self {
        Self {
            vtable,
            aggregate: ptr::null(),
        }
    }
}

pub(crate) struct Aggregate {
    /// The non-delegating `IUnknown` (its vtable counts `refs`).
    inner: Slot,
    apo_slot: Slot,
    rt_slot: Slot,
    config_slot: Slot,
    effects_slot: Slot,
    notifications_slot: Slot,
    /// References on the inner `IUnknown`. The object is freed when it reaches zero.
    refs: AtomicU32,
    /// The outer `IUnknown` interface pointer, or the inner one when not aggregated.
    outer: *mut c_void,
    apo: IAudioProcessingObject,
    rt: IAudioProcessingObjectRT,
    config: IAudioProcessingObjectConfiguration,
    effects: IAudioSystemEffects3,
    notifications: IAudioProcessingObjectNotifications,
}

impl Aggregate {
    /// Creates the `Apo` and its wrapper. `outer` is the controlling `IUnknown` (null: none).
    /// Returns the inner `IUnknown` with one reference.
    pub(crate) fn create(outer: *mut c_void) -> Result<*mut c_void> {
        let unknown: IUnknown = Apo::new().into();
        let object = Box::new(Self {
            inner: Slot::new(ptr::from_ref(&INNER_VTABLE).cast()),
            apo_slot: Slot::new(ptr::from_ref(&APO_VTABLE).cast()),
            rt_slot: Slot::new(ptr::from_ref(&RT_VTABLE).cast()),
            config_slot: Slot::new(ptr::from_ref(&CONFIG_VTABLE).cast()),
            effects_slot: Slot::new(ptr::from_ref(&EFFECTS_VTABLE).cast()),
            notifications_slot: Slot::new(ptr::from_ref(&NOTIFICATIONS_VTABLE).cast()),
            refs: AtomicU32::new(1),
            outer: ptr::null_mut(),
            apo: unknown.cast()?,
            rt: unknown.cast()?,
            config: unknown.cast()?,
            effects: unknown.cast()?,
            notifications: unknown.cast()?,
        });
        LIVE_OBJECTS.fetch_add(1, Ordering::SeqCst);

        let raw = Box::into_raw(object);
        // SAFETY: `raw` is a valid, unique pointer to the object just allocated; nothing else can
        // see it yet. The slots keep this address for the object's whole life.
        unsafe {
            (*raw).inner.aggregate = raw;
            (*raw).apo_slot.aggregate = raw;
            (*raw).rt_slot.aggregate = raw;
            (*raw).config_slot.aggregate = raw;
            (*raw).effects_slot.aggregate = raw;
            (*raw).notifications_slot.aggregate = raw;
            let inner = ptr::addr_of_mut!((*raw).inner).cast::<c_void>();
            (*raw).outer = if outer.is_null() { inner } else { outer };
            Ok(inner)
        }
    }
}

impl Drop for Aggregate {
    fn drop(&mut self) {
        LIVE_OBJECTS.fetch_sub(1, Ordering::SeqCst);
        log::debug("aggregate released");
    }
}

/// The object a slot belongs to.
///
/// # Safety
/// `this` must be an interface pointer handed out by this module, whose object is alive.
unsafe fn aggregate_of<'a>(this: *mut c_void) -> &'a Aggregate {
    // SAFETY: by the caller's promise `this` points at a `Slot`, whose back pointer is valid.
    unsafe { &*(*this.cast::<Slot>()).aggregate }
}

/// The outer object's `IUnknown` vtable.
///
/// # Safety
/// `object.outer` must be a live `IUnknown` interface pointer (it is: the caller of
/// `CreateInstance` keeps it alive for the lifetime of the aggregate, or it is the inner slot).
unsafe fn outer_vtable(object: &Aggregate) -> &IUnknown_Vtbl {
    // SAFETY: an interface pointer points at its vtable pointer, which points at the vtable.
    unsafe { &**object.outer.cast::<*const IUnknown_Vtbl>() }
}

// ---- the inner (non-delegating) IUnknown ---------------------------------------------------

static INNER_VTABLE: IUnknown_Vtbl = IUnknown_Vtbl {
    QueryInterface: inner_query_interface,
    AddRef: inner_add_ref,
    Release: inner_release,
};

unsafe extern "system" fn inner_query_interface(
    this: *mut c_void,
    iid: *const GUID,
    interface: *mut *mut c_void,
) -> HRESULT {
    catch_unwind(AssertUnwindSafe(|| {
        if this.is_null() || iid.is_null() || interface.is_null() {
            return E_POINTER;
        }
        // SAFETY: `this` is the inner slot of a live object; `iid` and `interface` are non-null.
        let (object, iid) = unsafe { (aggregate_of(this), *iid) };
        // SAFETY: `interface` is a valid out-pointer.
        unsafe { interface.write(ptr::null_mut()) };

        if iid == IUnknown::IID {
            object.refs.fetch_add(1, Ordering::SeqCst);
            // SAFETY: as above.
            unsafe { interface.write(this) };
            return S_OK;
        }
        let slot: Option<&Slot> = if iid == IAudioProcessingObject::IID {
            Some(&object.apo_slot)
        } else if iid == IAudioProcessingObjectRT::IID {
            Some(&object.rt_slot)
        } else if iid == IAudioProcessingObjectConfiguration::IID {
            Some(&object.config_slot)
        } else if iid == IAudioSystemEffects::IID
            || iid == IAudioSystemEffects2::IID
            || iid == IAudioSystemEffects3::IID
        {
            Some(&object.effects_slot)
        } else if iid == IAudioProcessingObjectNotifications::IID {
            Some(&object.notifications_slot)
        } else {
            None
        };
        let hr = match slot {
            Some(slot) => {
                // An interface pointer counts on the outer object (COM aggregation rule).
                // SAFETY: the outer object is alive, see `outer_vtable`.
                unsafe { (outer_vtable(object).AddRef)(object.outer) };
                // SAFETY: as above.
                unsafe { interface.write(ptr::from_ref(slot).cast_mut().cast()) };
                S_OK
            }
            None => E_NOINTERFACE,
        };
        log::debug(&format!("QueryInterface {iid:?} -> {hr:?}"));
        hr
    }))
    .unwrap_or(E_FAIL)
}

unsafe extern "system" fn inner_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: `this` is the inner slot of a live object.
    unsafe { aggregate_of(this) }
        .refs
        .fetch_add(1, Ordering::SeqCst)
        + 1
}

unsafe extern "system" fn inner_release(this: *mut c_void) -> u32 {
    // SAFETY: `this` is the inner slot of a live object.
    let object = unsafe { aggregate_of(this) };
    let remaining = object.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if remaining == 0 {
        let raw = ptr::from_ref(object).cast_mut();
        // SAFETY: that was the last reference to the inner object, so nobody else can use it.
        // A panic must not unwind into Windows.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(raw) })));
    }
    remaining
}

// ---- the delegating IUnknown shared by every interface vtable ------------------------------

const DELEGATING: IUnknown_Vtbl = IUnknown_Vtbl {
    QueryInterface: delegate_query_interface,
    AddRef: delegate_add_ref,
    Release: delegate_release,
};

unsafe extern "system" fn delegate_query_interface(
    this: *mut c_void,
    iid: *const GUID,
    interface: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: `this` is one of our interface slots; the outer object is alive.
    unsafe {
        let object = aggregate_of(this);
        (outer_vtable(object).QueryInterface)(object.outer, iid, interface)
    }
}

unsafe extern "system" fn delegate_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: as above.
    unsafe {
        let object = aggregate_of(this);
        (outer_vtable(object).AddRef)(object.outer)
    }
}

unsafe extern "system" fn delegate_release(this: *mut c_void) -> u32 {
    // SAFETY: as above.
    unsafe {
        let object = aggregate_of(this);
        (outer_vtable(object).Release)(object.outer)
    }
}

// ---- forwarding the interface methods to the real Apo --------------------------------------

/// Defines `extern "system" fn $name(this, args..) -> ret` that calls `$method` on the `Apo`
/// interface stored in field `$field`.
macro_rules! forward {
    ($name:ident, $field:ident, $method:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)?) => {
        unsafe extern "system" fn $name(this: *mut c_void $(, $arg: $ty)*) $(-> $ret)? {
            // SAFETY: `this` is one of our interface slots, its object is alive, and the real
            // interface pointer in the field is valid for as long as the object.
            unsafe {
                let target = &aggregate_of(this).$field;
                (target.vtable().$method)(target.as_raw() $(, $arg)*)
            }
        }
    };
}

forward!(apo_reset, apo, Reset() -> HRESULT);
forward!(
    apo_get_latency,
    apo,
    GetLatency(latency: *mut i64) -> HRESULT
);
forward!(
    apo_get_registration_properties,
    apo,
    GetRegistrationProperties(properties: *mut *mut APO_REG_PROPERTIES) -> HRESULT
);
forward!(
    apo_initialize,
    apo,
    Initialize(size: u32, data: *const u8) -> HRESULT
);
forward!(
    apo_is_input_format_supported,
    apo,
    IsInputFormatSupported(
        opposite: *mut c_void,
        requested: *mut c_void,
        supported: *mut *mut c_void,
    ) -> HRESULT
);
forward!(
    apo_is_output_format_supported,
    apo,
    IsOutputFormatSupported(
        opposite: *mut c_void,
        requested: *mut c_void,
        supported: *mut *mut c_void,
    ) -> HRESULT
);
forward!(
    apo_get_input_channel_count,
    apo,
    GetInputChannelCount(count: *mut u32) -> HRESULT
);

forward!(
    rt_process,
    rt,
    APOProcess(
        inputs: u32,
        input: *const *const APO_CONNECTION_PROPERTY,
        outputs: u32,
        output: *mut *mut APO_CONNECTION_PROPERTY,
    )
);
forward!(
    rt_calc_input_frames,
    rt,
    CalcInputFrames(frames: u32) -> u32
);
forward!(
    rt_calc_output_frames,
    rt,
    CalcOutputFrames(frames: u32) -> u32
);

forward!(
    config_lock,
    config,
    LockForProcess(
        inputs: u32,
        input: *const *const APO_CONNECTION_DESCRIPTOR,
        outputs: u32,
        output: *const *const APO_CONNECTION_DESCRIPTOR,
    ) -> HRESULT
);
forward!(config_unlock, config, UnlockForProcess() -> HRESULT);

/// `GetEffectsList` belongs to `IAudioSystemEffects2`, which sits one level down in the
/// `IAudioSystemEffects3` vtable, so the `forward!` macro cannot reach it.
unsafe extern "system" fn effects_get_list(
    this: *mut c_void,
    ids: *mut *mut GUID,
    count: *mut u32,
    event: HANDLE,
) -> HRESULT {
    // SAFETY: as in `forward!`.
    unsafe {
        let target = &aggregate_of(this).effects;
        (target.vtable().base__.GetEffectsList)(target.as_raw(), ids, count, event)
    }
}
forward!(
    effects_get_controllable,
    effects,
    GetControllableSystemEffectsList(
        effects: *mut *mut AUDIO_SYSTEMEFFECT,
        count: *mut u32,
        event: HANDLE,
    ) -> HRESULT
);
forward!(
    effects_set_state,
    effects,
    SetAudioSystemEffectState(id: GUID, state: AUDIO_SYSTEMEFFECT_STATE) -> HRESULT
);

forward!(
    notifications_get_info,
    notifications,
    GetApoNotificationRegistrationInfo(
        descriptors: *mut *mut APO_NOTIFICATION_DESCRIPTOR,
        count: *mut u32,
    ) -> HRESULT
);
forward!(
    notifications_handle,
    notifications,
    HandleNotification(notification: *const APO_NOTIFICATION)
);

static APO_VTABLE: IAudioProcessingObject_Vtbl = IAudioProcessingObject_Vtbl {
    base__: DELEGATING,
    Reset: apo_reset,
    GetLatency: apo_get_latency,
    GetRegistrationProperties: apo_get_registration_properties,
    Initialize: apo_initialize,
    IsInputFormatSupported: apo_is_input_format_supported,
    IsOutputFormatSupported: apo_is_output_format_supported,
    GetInputChannelCount: apo_get_input_channel_count,
};

static RT_VTABLE: IAudioProcessingObjectRT_Vtbl = IAudioProcessingObjectRT_Vtbl {
    base__: DELEGATING,
    APOProcess: rt_process,
    CalcInputFrames: rt_calc_input_frames,
    CalcOutputFrames: rt_calc_output_frames,
};

static CONFIG_VTABLE: IAudioProcessingObjectConfiguration_Vtbl =
    IAudioProcessingObjectConfiguration_Vtbl {
        base__: DELEGATING,
        LockForProcess: config_lock,
        UnlockForProcess: config_unlock,
    };

/// One vtable for `IAudioSystemEffects`, `2` and `3`: each extends the previous one.
static EFFECTS_VTABLE: IAudioSystemEffects3_Vtbl = IAudioSystemEffects3_Vtbl {
    base__: windows::Win32::Media::Audio::Apo::IAudioSystemEffects2_Vtbl {
        base__: IAudioSystemEffects_Vtbl { base__: DELEGATING },
        GetEffectsList: effects_get_list,
    },
    GetControllableSystemEffectsList: effects_get_controllable,
    SetAudioSystemEffectState: effects_set_state,
};

static NOTIFICATIONS_VTABLE: IAudioProcessingObjectNotifications_Vtbl =
    IAudioProcessingObjectNotifications_Vtbl {
        base__: DELEGATING,
        GetApoNotificationRegistrationInfo: notifications_get_info,
        HandleNotification: notifications_handle,
    };
