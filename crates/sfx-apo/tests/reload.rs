//! Edits the config file while the APO is running, through the real COM interfaces: the
//! sound must follow without a jump, a broken file must change nothing, and unlocking must
//! stop the watcher thread.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::ffi::c_void;
use std::fs;
use std::mem::ManuallyDrop;
use std::path::Path;
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use sfx_apo::com::CLSID_SFX_APO;
use sfx_apo::dll::DllGetClassObject;
use sfx_apo::paths;
use windows::Win32::Media::Audio::Apo::{
    APO_BUFFER_FLAGS, APO_CONNECTION_DESCRIPTOR, APO_CONNECTION_PROPERTY, BUFFER_VALID,
    IAudioMediaType, IAudioMediaType_Impl, IAudioProcessingObject,
    IAudioProcessingObjectConfiguration, IAudioProcessingObjectRT, UNCOMPRESSEDAUDIOFORMAT,
};
use windows::Win32::Media::Audio::WAVEFORMATEX;
use windows::Win32::System::Com::IClassFactory;
use windows::core::{BOOL, GUID, IUnknown, Interface, Result, implement};

const IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const FRAMES: usize = 480;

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

fn stereo_48k() -> IAudioMediaType {
    MediaType {
        uncompressed: UNCOMPRESSEDAUDIOFORMAT {
            guidFormatType: IEEE_FLOAT,
            dwSamplesPerFrame: 2,
            dwBytesPerSampleContainer: 4,
            dwValidBitsPerSample: 32,
            fFramesPerSecond: 48_000.0,
            dwChannelMask: 0,
        },
        wave: WAVEFORMATEX {
            wFormatTag: 3,
            nChannels: 2,
            nSamplesPerSec: 48_000,
            nAvgBytesPerSec: 48_000 * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        },
    }
    .into()
}

fn gain_config(gain_db: &str) -> String {
    format!(
        r#"{{ "version": 1, "headroom": "off", "chain": [ {{ "type": "preamp", "gain_db": {gain_db} }} ] }}"#
    )
}

fn write(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
}

/// One block of 1.0 through `APOProcess`, in place; returns the left channel.
fn process_block(apo: &IUnknown) -> Vec<f32> {
    let mut data = vec![1.0_f32; FRAMES * 2];
    let input = APO_CONNECTION_PROPERTY {
        pBuffer: data.as_mut_ptr() as usize,
        u32ValidFrameCount: FRAMES as u32,
        u32BufferFlags: APO_BUFFER_FLAGS(BUFFER_VALID.0),
        u32Signature: 0,
    };
    let mut output = APO_CONNECTION_PROPERTY {
        pBuffer: data.as_mut_ptr() as usize,
        ..Default::default()
    };
    let rt: IAudioProcessingObjectRT = apo.cast().unwrap();
    let inputs = [&input as *const APO_CONNECTION_PROPERTY];
    let mut outputs = [&mut output as *mut APO_CONNECTION_PROPERTY];
    // SAFETY: valid one-element arrays of pointers to live properties and buffers.
    unsafe { rt.APOProcess(1, inputs.as_ptr(), 1, outputs.as_mut_ptr()) };
    data.iter().step_by(2).copied().collect()
}

/// Processes blocks until the output settles near `target`; returns what it heard.
fn run_until(apo: &IUnknown, target: f32) -> Vec<f32> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut heard = Vec::new();
    loop {
        let out = process_block(apo);
        heard.extend(&out);
        if (out[out.len() - 1] - target).abs() < 1e-4 {
            return heard;
        }
        assert!(Instant::now() < deadline, "never reached {target}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn editing_the_config_changes_the_sound_of_a_running_apo() {
    let dir = std::env::temp_dir().join(format!("sfx-apo-reload-test-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let config = dir.join("config.json");
    write(&config, &gain_config("-12"));
    assert!(paths::use_config_file(config.clone()));

    let mut raw: *mut c_void = ptr::null_mut();
    // SAFETY: valid GUID pointers and a valid out-pointer.
    let hr = unsafe { DllGetClassObject(&CLSID_SFX_APO, &IClassFactory::IID, &mut raw) };
    assert!(hr.is_ok());
    // SAFETY: on success `raw` is an owned IClassFactory pointer.
    let factory = unsafe { IClassFactory::from_raw(raw) };
    // SAFETY: plain COM call with no outer object.
    let apo: IAudioProcessingObject = unsafe { factory.CreateInstance(None::<&IUnknown>) }.unwrap();
    let apo_unknown: IUnknown = apo.cast().unwrap();

    let format = stereo_48k();
    let descriptor = APO_CONNECTION_DESCRIPTOR {
        u32MaxFrameCount: FRAMES as u32,
        pFormat: ManuallyDrop::new(Some(format)),
        ..Default::default()
    };
    let configuration: IAudioProcessingObjectConfiguration = apo.cast().unwrap();
    // SAFETY: one valid descriptor on each side; the format outlives the call.
    unsafe { configuration.LockForProcess(&[&descriptor], &[&descriptor]) }.unwrap();

    // The first block already has the config's gain.
    let first = process_block(&apo_unknown);
    let before = first[first.len() - 1];
    assert!((before - 0.251_19).abs() < 1e-3, "{before}");

    // A new gain: the sound follows within the poll interval and the fade, with no jump
    // bigger than the slope of the 20 ms fade (960 frames).
    write(&config, &gain_config("-6.0206"));
    let heard = run_until(&apo_unknown, 0.5);
    let slope = (0.5 - before) / 960.0;
    let biggest_step = heard
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        biggest_step <= slope * 1.05,
        "step {biggest_step} against slope {slope}"
    );

    // A broken file changes nothing...
    write(
        &config,
        r#"{ "version": 1, "chain": [ { "type": "reverb" } ] }"#,
    );
    thread::sleep(Duration::from_millis(1_500));
    let out = process_block(&apo_unknown);
    assert!(
        out.iter().all(|s| (s - 0.5).abs() < 1e-3),
        "{:?}",
        &out[..4]
    );

    // ...and the next good one is still picked up.
    write(&config, &gain_config("0"));
    run_until(&apo_unknown, 1.0);

    // SAFETY: plain COM call; stops the watcher thread.
    unsafe { configuration.UnlockForProcess() }.unwrap();
    drop(apo_unknown);
    drop(apo);
    drop(factory);
    let _ = fs::remove_dir_all(&dir);
}
