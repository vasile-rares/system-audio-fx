//! Which endpoint is this APO instance for? Windows tells it in the data given to `Initialize`
//! (D-49, D-60): the endpoint's property store has `PKEY_AudioEndpoint_GUID`, the GUID of the
//! endpoint's key under `MMDevices\Audio\Render`.

use std::mem::{align_of, size_of};
use std::panic::{AssertUnwindSafe, catch_unwind};

use sfx_ipc::paths::normalize_endpoint_id;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::Apo::APOInitSystemEffects;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::core::{GUID, PWSTR};

/// `PKEY_AudioEndpoint_GUID`. Found in the step 4 spike; `{24DBB0FC-...},0` looks like an
/// endpoint ID too, but it is another GUID.
const PKEY_AUDIOENDPOINT_GUID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e),
    pid: 4,
};

/// The endpoint's ID (lowercase GUID, no braces) from the data `Initialize` received, or `None`
/// when it is not there. Never panics out: a failure here only means the APO uses the default
/// files, the audio does not depend on it.
pub fn endpoint_id(size: u32, data: *const u8) -> Option<String> {
    catch_unwind(AssertUnwindSafe(|| find(size as usize, data))).unwrap_or_else(|_| {
        crate::log::warn("endpoint: PANIC caught while reading the init data");
        None
    })
}

fn find(size: usize, data: *const u8) -> Option<String> {
    // Windows sends one of three structs (56, 88 or 80 bytes). They differ after the first
    // three fields, and the endpoint's property store is the same field in all of them, so the
    // smallest one is enough to reach it.
    if data.is_null()
        || size < size_of::<APOInitSystemEffects>()
        || data.align_offset(align_of::<APOInitSystemEffects>()) != 0
    {
        crate::log::warn(&format!(
            "endpoint: the init data ({size} bytes) cannot be read; using the default files"
        ));
        return None;
    }
    // SAFETY: `size` bytes are readable at `data` for the duration of `Initialize`, enough for
    // this struct, and the pointer is aligned. The interface inside is only borrowed.
    let init = unsafe { &*data.cast::<APOInitSystemEffects>() };
    let Some(store) = init.pAPOEndpointProperties.as_ref() else {
        crate::log::warn("endpoint: no endpoint properties; using the default files");
        return None;
    };
    let id = property_text(store, &PKEY_AUDIOENDPOINT_GUID).and_then(|t| normalize_endpoint_id(&t));
    match &id {
        Some(id) => crate::log::info(&format!("endpoint: {id}")),
        None => crate::log::warn(
            "endpoint: no endpoint GUID in the properties; using the default files",
        ),
    }
    id
}

/// The value of `key` as text.
fn property_text(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    // SAFETY: `store` is a live interface that Windows keeps alive during `Initialize`.
    let mut value = unsafe { store.GetValue(key) }.ok()?;
    // SAFETY: `value` is a valid PROPVARIANT; the string it returns is ours to free.
    let text = unsafe { PropVariantToStringAlloc(&value) }
        .ok()
        .map(take_wide);
    // SAFETY: `value` came from GetValue and is cleared exactly once.
    let _ = unsafe { PropVariantClear(&mut value) };
    text
}

/// Copies a string that Windows allocated with `CoTaskMemAlloc`, then frees it.
fn take_wide(text: PWSTR) -> String {
    // SAFETY: `text` is a NUL-terminated string from a COM allocation, and it is freed once.
    unsafe {
        let copy = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0.cast_const().cast()));
        copy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_data_means_no_endpoint() {
        assert_eq!(endpoint_id(0, std::ptr::null()), None);
    }

    #[test]
    fn data_that_is_too_short_is_not_read() {
        let bytes = [0_u64; 2];
        assert_eq!(endpoint_id(16, bytes.as_ptr().cast()), None);
    }

    #[test]
    fn a_struct_without_endpoint_properties_means_no_endpoint() {
        // All zero: a null `pAPOEndpointProperties`. u64 keeps the alignment the struct needs.
        let bytes = [0_u64; 11];
        assert_eq!(
            endpoint_id(
                size_of::<APOInitSystemEffects>() as u32,
                bytes.as_ptr().cast()
            ),
            None
        );
    }
}
