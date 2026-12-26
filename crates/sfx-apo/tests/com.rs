//! Drives the APO the way Windows does: through the exported entry points and the real COM
//! interfaces, with no registry and no `audiodg.exe`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod alloc_counter;

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::path::PathBuf;
use std::ptr;
use std::sync::Once;

use sfx_apo::com::{CLSID_SFX_APO, REGISTRATION_FLAGS};
use sfx_apo::dll::DllGetClassObject;
use sfx_apo::paths;
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION};
use windows::Win32::Media::Audio::Apo::{
    APO_CONNECTION_DESCRIPTOR, APO_CONNECTION_PROPERTY, APOERR_FORMAT_NOT_SUPPORTED,
    BUFFER_INVALID, BUFFER_SILENT, BUFFER_VALID, IAudioMediaType, IAudioMediaType_Impl,
    IAudioProcessingObject, IAudioProcessingObjectConfiguration,
    IAudioProcessingObjectNotifications, IAudioProcessingObjectRT, IAudioSystemEffects,
    IAudioSystemEffects2, IAudioSystemEffects3, UNCOMPRESSEDAUDIOFORMAT,
};
use windows::Win32::Media::Audio::WAVEFORMATEX;
use windows::Win32::System::Com::{CoTaskMemFree, IClassFactory};
use windows::core::{BOOL, GUID, IUnknown, Interface, Result, implement};

const IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);

/// -12 dB as a linear factor.
const MINUS_12_DB: f32 = 0.251_188_64;

/// A format object like the ones Windows passes in.
#[implement(IAudioMediaType)]
struct MediaType {
    uncompressed: UNCOMPRESSEDAUDIOFORMAT,
    wave: WAVEFORMATEX,
}

impl IAudioMediaType_Impl for MediaType_Impl {
    fn IsCompressedFormat(&self) -> Result<BOOL> {
        Ok(false.into())
    }

    fn IsEqual(&self, _other: windows::core::Ref<IAudioMediaType>) -> Result<u32> {
        Ok(0)
    }

    fn GetAudioFormat(&self) -> *mut WAVEFORMATEX {
        ptr::from_ref(&self.wave).cast_mut()
    }

    fn GetUncompressedAudioFormat(&self, out: *mut UNCOMPRESSEDAUDIOFORMAT) -> Result<()> {
        // SAFETY: the caller passes a valid out-pointer.
        unsafe { out.write(self.uncompressed) };
        Ok(())
    }
}

fn media_type(sample_rate: u32, channels: u16, float: bool) -> IAudioMediaType {
    let bytes: u16 = if float { 4 } else { 2 };
    MediaType {
        uncompressed: UNCOMPRESSEDAUDIOFORMAT {
            guidFormatType: if float { IEEE_FLOAT } else { PCM },
            dwSamplesPerFrame: u32::from(channels),
            dwBytesPerSampleContainer: u32::from(bytes),
            dwValidBitsPerSample: u32::from(bytes) * 8,
            fFramesPerSecond: sample_rate as f32,
            dwChannelMask: 0,
        },
        wave: WAVEFORMATEX {
            wFormatTag: if float { 3 } else { 1 },
            nChannels: channels,
            nSamplesPerSec: sample_rate,
            nAvgBytesPerSec: sample_rate * u32::from(channels) * u32::from(bytes),
            nBlockAlign: channels * bytes,
            wBitsPerSample: bytes * 8,
            cbSize: 0,
        },
    }
    .into()
}

/// The APO reads its chain from a config file; these tests use one of their own (a -12 dB
/// preamp, no headroom) instead of whatever is on the machine.
fn use_test_config() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let dir: PathBuf =
            std::env::temp_dir().join(format!("sfx-apo-com-tests-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.json");
        std::fs::write(
            &file,
            r#"{ "version": 1, "headroom": "off",
                 "chain": [ { "type": "preamp", "gain_db": -12 } ] }"#,
        )
        .unwrap();
        assert!(paths::use_config_file(file));
    });
}

fn class_factory() -> IClassFactory {
    use_test_config();
    let mut raw: *mut c_void = ptr::null_mut();
    // SAFETY: valid GUID pointers and a valid out-pointer.
    let hr = unsafe { DllGetClassObject(&CLSID_SFX_APO, &IClassFactory::IID, &mut raw) };
    assert!(hr.is_ok(), "DllGetClassObject failed: {hr:?}");
    // SAFETY: on success `raw` is an owned IClassFactory pointer.
    unsafe { IClassFactory::from_raw(raw) }
}

fn new_apo() -> IAudioProcessingObject {
    // SAFETY: plain COM call with no outer object.
    unsafe { class_factory().CreateInstance(None::<&IUnknown>) }.unwrap()
}

/// Locks the APO for processing with the same format on both sides.
fn lock(apo: &impl Interface, format: &IAudioMediaType, max_frames: u32) {
    let descriptor = APO_CONNECTION_DESCRIPTOR {
        u32MaxFrameCount: max_frames,
        pFormat: ManuallyDrop::new(Some(format.clone())),
        ..Default::default()
    };
    let config: IAudioProcessingObjectConfiguration = apo.cast().unwrap();
    // SAFETY: one valid descriptor on each side; the format outlives the call.
    unsafe { config.LockForProcess(&[&descriptor], &[&descriptor]) }.unwrap();
}

/// Runs one block through `APOProcess` and returns the output samples.
fn process(apo: &impl Interface, input: &[f32], flags: i32, in_place: bool) -> Vec<f32> {
    let mut input_buffer = input.to_vec();
    let mut output_buffer = vec![0.0_f32; input.len()];
    let frames = u32::try_from(input.len() / 2).unwrap();

    let out_ptr = if in_place {
        input_buffer.as_mut_ptr()
    } else {
        output_buffer.as_mut_ptr()
    };
    let input_property = APO_CONNECTION_PROPERTY {
        pBuffer: input_buffer.as_mut_ptr() as usize,
        u32ValidFrameCount: frames,
        u32BufferFlags: windows::Win32::Media::Audio::Apo::APO_BUFFER_FLAGS(flags),
        u32Signature: 0,
    };
    let mut output_property = APO_CONNECTION_PROPERTY {
        pBuffer: out_ptr as usize,
        ..Default::default()
    };

    let rt: IAudioProcessingObjectRT = apo.cast().unwrap();
    let inputs = [&input_property as *const APO_CONNECTION_PROPERTY];
    let mut outputs = [&mut output_property as *mut APO_CONNECTION_PROPERTY];
    let allocations = alloc_counter::counting(|| {
        // SAFETY: valid one-element arrays of pointers to live properties and buffers.
        unsafe { rt.APOProcess(1, inputs.as_ptr(), 1, outputs.as_mut_ptr()) };
    });
    assert_eq!(allocations, 0, "APOProcess called the allocator");

    assert_eq!(output_property.u32ValidFrameCount, frames);
    assert_eq!(output_property.u32BufferFlags.0, flags);
    if in_place {
        input_buffer
    } else {
        output_buffer
    }
}

fn assert_close(actual: &[f32], expected: &[f32]) {
    assert_eq!(actual.len(), expected.len());
    for (a, e) in actual.iter().zip(expected) {
        assert!((a - e).abs() < 1e-5, "{actual:?} vs {expected:?}");
    }
}

const SAMPLES: [f32; 8] = [1.0, -1.0, 0.5, -0.5, 0.25, -0.25, 0.0, 0.1];

fn gained() -> Vec<f32> {
    SAMPLES.iter().map(|s| s * MINUS_12_DB).collect()
}

#[test]
fn factory_rejects_an_unknown_class() {
    let other = GUID::from_u128(0x1234);
    let mut raw: *mut c_void = ptr::null_mut();
    // SAFETY: valid pointers.
    let hr = unsafe { DllGetClassObject(&other, &IClassFactory::IID, &mut raw) };
    assert_eq!(hr, CLASS_E_CLASSNOTAVAILABLE);
    assert!(raw.is_null());
}

#[test]
fn factory_rejects_aggregation() {
    let outer: IUnknown = class_factory().cast().unwrap();
    // SAFETY: plain COM call.
    let result = unsafe { class_factory().CreateInstance::<_, IAudioProcessingObject>(&outer) };
    assert_eq!(result.unwrap_err().code(), CLASS_E_NOAGGREGATION);
}

#[test]
fn aggregation_returns_an_inner_iunknown_that_serves_the_apo_interfaces() {
    // This is how audiodg.exe creates effect APOs (D-28).
    let outer: IUnknown = class_factory().cast().unwrap();
    // SAFETY: plain COM call.
    let inner: IUnknown = unsafe { class_factory().CreateInstance(&outer) }.unwrap();

    // The interface pointers delegate QueryInterface to the outer object (here the class
    // factory, which knows nothing about APOs), so every interface comes from the inner one.
    let apo: IAudioProcessingObject = inner.cast().unwrap();
    assert!(inner.cast::<IAudioProcessingObjectRT>().is_ok());
    assert!(inner.cast::<IAudioSystemEffects3>().is_ok());
    assert!(inner.cast::<IAudioProcessingObjectNotifications>().is_ok());
    assert!(
        apo.cast::<IAudioProcessingObjectRT>().is_err(),
        "an interface pointer asks the outer object, not the inner one"
    );
    assert!(
        inner.cast::<IClassFactory>().is_err(),
        "unknown interfaces are refused"
    );

    lock(&inner, &media_type(48_000, 2, true), 480);
    let out = process(&inner, &SAMPLES, BUFFER_VALID.0, true);
    assert_close(&out, &gained());
}

#[test]
fn the_object_exposes_every_apo_interface() {
    let apo = new_apo();
    assert!(apo.cast::<IAudioProcessingObjectRT>().is_ok());
    assert!(apo.cast::<IAudioProcessingObjectConfiguration>().is_ok());
    assert!(apo.cast::<IAudioSystemEffects>().is_ok());
    assert!(apo.cast::<IAudioSystemEffects2>().is_ok());
    assert!(apo.cast::<IAudioSystemEffects3>().is_ok());
    assert!(apo.cast::<IAudioProcessingObjectNotifications>().is_ok());
}

#[test]
fn we_ask_for_no_notifications() {
    // audiodg asks for this interface right after IAudioSystemEffects3 (D-30).
    let notifications: IAudioProcessingObjectNotifications = new_apo().cast().unwrap();
    let mut list = ptr::null_mut();
    let mut count = 7;
    // SAFETY: valid out-pointers.
    unsafe { notifications.GetApoNotificationRegistrationInfo(&mut list, &mut count) }.unwrap();
    assert!(list.is_null());
    assert_eq!(count, 0);
}

#[test]
fn the_system_effects_lists_are_empty() {
    // audiodg asks for IAudioSystemEffects3 right after creating an effect APO (D-29).
    let effects: IAudioSystemEffects3 = new_apo().cast().unwrap();
    let mut list = ptr::null_mut();
    let mut count = 7;
    // SAFETY: valid out-pointers; the event handle is optional.
    unsafe { effects.GetControllableSystemEffectsList(&mut list, &mut count, None) }.unwrap();
    assert!(list.is_null());
    assert_eq!(count, 0);

    let mut ids = ptr::null_mut();
    let mut count = 7;
    // SAFETY: as above.
    unsafe { effects.GetEffectsList(&mut ids, &mut count, Default::default()) }.unwrap();
    assert!(ids.is_null());
    assert_eq!(count, 0);
}

#[test]
fn registration_properties_describe_a_one_in_one_out_in_place_apo() {
    let apo = new_apo();
    // SAFETY: plain COM call; the block is freed with CoTaskMemFree as Windows would.
    unsafe {
        let props = apo.GetRegistrationProperties().unwrap();
        assert_eq!((*props).clsid, CLSID_SFX_APO);
        assert_eq!((*props).Flags, REGISTRATION_FLAGS);
        assert_eq!(REGISTRATION_FLAGS.0, 13, "the registry entry says 13");
        assert_eq!((*props).u32NumAPOInterfaces, 1);
        assert_eq!((*props).iidAPOInterfaceList[0], IAudioProcessingObject::IID);
        assert_eq!((*props).u32MinInputConnections, 1);
        assert_eq!((*props).u32MaxInputConnections, 1);
        assert_eq!((*props).u32MinOutputConnections, 1);
        assert_eq!((*props).u32MaxOutputConnections, 1);
        assert_eq!((*props).szFriendlyName[0], u16::from(b'S'));
        CoTaskMemFree(Some(props.cast_const().cast()));
    }
}

#[test]
fn float32_formats_are_accepted_and_returned() {
    let apo = new_apo();
    let stereo = media_type(48_000, 2, true);
    // SAFETY: plain COM calls.
    let accepted = unsafe { apo.IsInputFormatSupported(None::<&IAudioMediaType>, &stereo) };
    assert_eq!(accepted.unwrap(), stereo);
    let accepted = unsafe { apo.IsOutputFormatSupported(&stereo, &stereo) };
    assert!(accepted.is_ok());
}

#[test]
fn other_formats_are_refused() {
    let apo = new_apo();
    let pcm16 = media_type(48_000, 2, false);
    let stereo = media_type(48_000, 2, true);
    let mono = media_type(48_000, 1, true);
    let nine = media_type(48_000, 9, true);
    // SAFETY: plain COM calls.
    unsafe {
        for (opposite, requested) in [
            (None, &pcm16),
            (None, &nine),
            (Some(&mono), &stereo), // input and output must match
        ] {
            let err = apo.IsInputFormatSupported(opposite, requested).unwrap_err();
            assert_eq!(err.code(), APOERR_FORMAT_NOT_SUPPORTED);
        }
    }
}

#[test]
fn locking_reports_the_channel_count_and_no_latency() {
    let apo = new_apo();
    lock(&apo, &media_type(48_000, 2, true), 480);
    // SAFETY: plain COM calls.
    unsafe {
        assert_eq!(apo.GetInputChannelCount().unwrap(), 2);
        assert_eq!(apo.GetLatency().unwrap(), 0);
    }
}

#[test]
fn a_block_is_processed_in_place() {
    let apo = new_apo();
    lock(&apo, &media_type(48_000, 2, true), 480);
    let out = process(&apo, &SAMPLES, BUFFER_VALID.0, true);
    assert_close(&out, &gained());
}

#[test]
fn a_block_is_processed_into_a_separate_output_buffer() {
    let apo = new_apo();
    lock(&apo, &media_type(48_000, 2, true), 480);
    let out = process(&apo, &SAMPLES, BUFFER_VALID.0, false);
    assert_close(&out, &gained());
}

#[test]
fn a_silent_block_stays_flagged_silent_and_is_not_touched() {
    let apo = new_apo();
    lock(&apo, &media_type(48_000, 2, true), 480);
    let out = process(&apo, &SAMPLES, BUFFER_SILENT.0, false);
    assert!(out.iter().all(|&s| s == 0.0), "output buffer was written");
}

#[test]
fn an_invalid_block_is_passed_on_flagged_invalid() {
    let apo = new_apo();
    lock(&apo, &media_type(48_000, 2, true), 480);
    let out = process(&apo, &SAMPLES, BUFFER_INVALID.0, false);
    assert!(out.iter().all(|&s| s == 0.0));
}

#[test]
fn an_unsupported_format_passes_the_sound_through() {
    let apo = new_apo();
    lock(&apo, &media_type(48_000, 2, false), 480);
    let out = process(&apo, &SAMPLES, BUFFER_VALID.0, false);
    assert_close(&out, &SAMPLES);
}

#[test]
fn frames_beyond_the_promised_maximum_are_left_alone() {
    let apo = new_apo();
    lock(&apo, &media_type(48_000, 2, true), 2);
    let out = process(&apo, &SAMPLES, BUFFER_VALID.0, false);
    let expected: Vec<f32> = gained()[..4].iter().copied().chain([0.0; 4]).collect();
    assert_close(&out, &expected);
}

#[test]
fn locking_with_different_input_and_output_formats_fails() {
    let apo = new_apo();
    let (stereo, mono) = (media_type(48_000, 2, true), media_type(48_000, 1, true));
    let input = APO_CONNECTION_DESCRIPTOR {
        u32MaxFrameCount: 480,
        pFormat: ManuallyDrop::new(Some(stereo)),
        ..Default::default()
    };
    let output = APO_CONNECTION_DESCRIPTOR {
        u32MaxFrameCount: 480,
        pFormat: ManuallyDrop::new(Some(mono)),
        ..Default::default()
    };
    let config: IAudioProcessingObjectConfiguration = apo.cast().unwrap();
    // SAFETY: valid descriptors.
    let err = unsafe { config.LockForProcess(&[&input], &[&output]) }.unwrap_err();
    assert_eq!(err.code(), APOERR_FORMAT_NOT_SUPPORTED);
}
