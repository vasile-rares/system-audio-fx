//! The COM objects Windows talks to. Every `unsafe` block here is about one of two things:
//! raw pointers that Windows gives us, or the promise that Windows never calls `APOProcess`
//! at the same time as `LockForProcess` (the documented APO threading contract).

use std::cell::UnsafeCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_NOTIMPL, E_POINTER, HANDLE};
use windows::Win32::Media::Audio::Apo::{
    APO_CONNECTION_DESCRIPTOR, APO_CONNECTION_PROPERTY, APO_FLAG,
    APO_FLAG_BITSPERSAMPLE_MUST_MATCH, APO_FLAG_FRAMESPERSECOND_MUST_MATCH, APO_FLAG_INPLACE,
    APO_NOTIFICATION, APO_NOTIFICATION_DESCRIPTOR, APO_REG_PROPERTIES, APOERR_FORMAT_NOT_SUPPORTED,
    AUDIO_SYSTEMEFFECT, AUDIO_SYSTEMEFFECT_STATE, BUFFER_SILENT, BUFFER_VALID, IAudioMediaType,
    IAudioProcessingObject, IAudioProcessingObject_Impl, IAudioProcessingObjectConfiguration,
    IAudioProcessingObjectConfiguration_Impl, IAudioProcessingObjectNotifications,
    IAudioProcessingObjectNotifications_Impl, IAudioProcessingObjectRT,
    IAudioProcessingObjectRT_Impl, IAudioSystemEffects_Impl, IAudioSystemEffects2_Impl,
    IAudioSystemEffects3, IAudioSystemEffects3_Impl, UNCOMPRESSEDAUDIOFORMAT,
};
use windows::Win32::System::Com::CoTaskMemAlloc;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::core::{GUID, Interface, Ref, Result, implement};

use crate::engine::EngineEffect;
use crate::fpu::DenormalGuard;
use crate::paths::EndpointFiles;
use crate::processor::{Format, Processor};
use crate::timing::Timing;
use crate::{log, paths};

/// Identifies our APO; the registration script writes the same value into the registry.
pub const CLSID_SFX_APO: GUID = GUID::from_u128(0xc2f56748_6e41_4ea0_be72_fb8c8ce9a401);

/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`: 32-bit float samples.
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

/// What the registry entry under `AudioEngine\\AudioProcessingObjects` must say too: works in
/// place, keeps the sample rate and sample size. Same value (13) as Equalizer APO's.
pub const REGISTRATION_FLAGS: APO_FLAG = APO_FLAG(
    APO_FLAG_INPLACE.0
        | APO_FLAG_FRAMESPERSECOND_MUST_MATCH.0
        | APO_FLAG_BITSPERSAMPLE_MUST_MATCH.0,
);

/// Number of live `Apo` objects, for `DllCanUnloadNow`.
pub(crate) static LIVE_OBJECTS: AtomicUsize = AtomicUsize::new(0);

/// Runs `f`; a panic becomes an error code instead of unwinding into Windows, which would
/// abort `audiodg.exe` and stop all system audio. Every outcome is logged: these are lifecycle
/// methods, never called on the audio thread, and the log is the only view inside `audiodg`.
fn guard<T>(what: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let result = catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| {
        log::debug(&format!("{what}: PANIC caught"));
        Err(E_FAIL.into())
    });
    match &result {
        Ok(_) => log::debug(&format!("{what}: ok")),
        Err(error) => log::debug(&format!("{what}: FAILED {:?}", error.code())),
    }
    result
}

/// Everything `APOProcess` needs, set in `LockForProcess`.
struct State {
    processor: Processor,
    channels: usize,
    /// Largest block Windows promised to send; a longer one is never touched.
    max_frames: usize,
}

/// `UnsafeCell` that may be shared between threads.
///
/// COM objects must be `Sync`. Ours is only touched by `LockForProcess` and `APOProcess`, and
/// the APO contract says Windows never runs those two at the same time.
struct SharedCell<T>(UnsafeCell<T>);

// SAFETY: see the type's comment; access is serialised by the caller (Windows).
unsafe impl<T: Send> Sync for SharedCell<T> {}

impl<T> SharedCell<T> {
    fn get(&self) -> *mut T {
        self.0.get()
    }
}

#[implement(
    IAudioProcessingObject,
    IAudioProcessingObjectRT,
    IAudioProcessingObjectConfiguration,
    IAudioProcessingObjectNotifications,
    IAudioSystemEffects3
)]
pub(crate) struct Apo {
    /// Only `LockForProcess` and `APOProcess` use it, and Windows never runs them together.
    state: SharedCell<State>,
    /// Read from any thread, so kept outside `state`.
    latency_100ns: AtomicI64,
    /// Blocks seen by `APOProcess`; logged when the APO is unlocked or destroyed.
    blocks: AtomicU64,
    /// How long the processed blocks took; summarised in the log when the APO is unlocked.
    timing: Timing,
    /// Set in `LockForProcess`, used for the timing summary.
    ticks_per_second: AtomicU64,
    sample_rate: AtomicU32,
    /// Learns its endpoint in `Initialize`; the engine asks it for the file names (D-49).
    files: Arc<EndpointFiles>,
}

impl Apo {
    pub(crate) fn new() -> Self {
        LIVE_OBJECTS.fetch_add(1, Ordering::SeqCst);
        log::debug("APO created");
        let files = Arc::new(EndpointFiles::default());
        Self {
            state: SharedCell(UnsafeCell::new(State {
                processor: Processor::new(Box::new(
                    EngineEffect::new(paths::config_path()).with_files(Arc::clone(&files)),
                )),
                channels: 0,
                max_frames: 0,
            })),
            latency_100ns: AtomicI64::new(0),
            blocks: AtomicU64::new(0),
            timing: Timing::default(),
            ticks_per_second: AtomicU64::new(0),
            sample_rate: AtomicU32::new(0),
            files,
        }
    }
}

impl Default for Apo {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Apo {
    fn drop(&mut self) {
        LIVE_OBJECTS.fetch_sub(1, Ordering::SeqCst);
        log::debug(&format!(
            "APO destroyed after {} blocks",
            self.blocks.load(Ordering::Relaxed)
        ));
    }
}

/// The performance counter, in ticks (`ticks_per_second` of them in a second).
fn now_ticks() -> u64 {
    let mut ticks = 0_i64;
    // SAFETY: `ticks` is a valid out-pointer for the duration of the call.
    let _ = unsafe { QueryPerformanceCounter(&mut ticks) };
    u64::try_from(ticks).unwrap_or(0)
}

fn ticks_per_second() -> u64 {
    let mut frequency = 0_i64;
    // SAFETY: `frequency` is a valid out-pointer for the duration of the call.
    let _ = unsafe { QueryPerformanceFrequency(&mut frequency) };
    u64::try_from(frequency).unwrap_or(0)
}

/// Reads the sample format out of Windows' format object.
fn read_format(media_type: &IAudioMediaType) -> Result<Format> {
    let mut raw = UNCOMPRESSEDAUDIOFORMAT::default();
    // SAFETY: `raw` is a valid out-pointer for the duration of the call.
    unsafe { media_type.GetUncompressedAudioFormat(&mut raw)? };
    Ok(Format {
        sample_rate: raw.fFramesPerSecond.round() as u32,
        channels: raw.dwSamplesPerFrame as usize,
        is_float32: raw.guidFormatType == SUBTYPE_IEEE_FLOAT && raw.dwBytesPerSampleContainer == 4,
    })
}

/// We change the sound, never the format: input and output must match and be supported.
fn accept_format(
    label: &str,
    opposite: Ref<IAudioMediaType>,
    requested: Ref<IAudioMediaType>,
) -> Result<IAudioMediaType> {
    let requested = requested.ok()?;
    let format = read_format(requested)?;
    let opposite_format = match opposite.as_ref() {
        Some(opposite) => Some(read_format(opposite)?),
        None => None,
    };
    log::debug(&format!(
        "{label}: requested {format:?}, opposite {opposite_format:?}"
    ));
    if !format.is_supported() || opposite_format.is_some_and(|other| other != format) {
        return Err(APOERR_FORMAT_NOT_SUPPORTED.into());
    }
    Ok(requested.clone())
}

impl IAudioProcessingObject_Impl for Apo_Impl {
    fn Reset(&self) -> Result<()> {
        log::debug("Reset");
        Ok(())
    }

    fn GetLatency(&self) -> Result<i64> {
        Ok(self.latency_100ns.load(Ordering::Relaxed))
    }

    fn GetRegistrationProperties(&self) -> Result<*mut APO_REG_PROPERTIES> {
        guard("GetRegistrationProperties", || {
            let mut props = APO_REG_PROPERTIES {
                clsid: CLSID_SFX_APO,
                Flags: REGISTRATION_FLAGS,
                u32MajorVersion: 1,
                u32MinorVersion: 0,
                u32MinInputConnections: 1,
                u32MaxInputConnections: 1,
                u32MinOutputConnections: 1,
                u32MaxOutputConnections: 1,
                u32MaxInstances: u32::MAX,
                u32NumAPOInterfaces: 1,
                iidAPOInterfaceList: [IAudioProcessingObject::IID],
                ..Default::default()
            };
            copy_utf16(&mut props.szFriendlyName, "System Audio FX");
            copy_utf16(&mut props.szCopyrightInfo, "System Audio FX contributors");

            // SAFETY: Windows frees this block with CoTaskMemFree, so it must come from
            // CoTaskMemAlloc; it is big enough for one APO_REG_PROPERTIES.
            let block = unsafe { CoTaskMemAlloc(size_of::<APO_REG_PROPERTIES>()) }
                .cast::<APO_REG_PROPERTIES>();
            if block.is_null() {
                return Err(E_FAIL.into());
            }
            // SAFETY: `block` is non-null, large enough and suitably aligned (CoTaskMemAlloc
            // aligns for any type).
            unsafe { block.write(props) };
            Ok(block)
        })
    }

    fn Initialize(&self, cbdatasize: u32, pbydata: *const u8) -> Result<()> {
        log::debug(&format!("Initialize ({cbdatasize} bytes of data)"));
        if let Some(id) = crate::endpoint::endpoint_id(cbdatasize, pbydata) {
            self.files.set_endpoint(id);
        }
        Ok(())
    }

    fn IsInputFormatSupported(
        &self,
        poppositeformat: Ref<IAudioMediaType>,
        prequestedinputformat: Ref<IAudioMediaType>,
    ) -> Result<IAudioMediaType> {
        guard("IsInputFormatSupported", || {
            accept_format("input", poppositeformat, prequestedinputformat)
        })
    }

    fn IsOutputFormatSupported(
        &self,
        poppositeformat: Ref<IAudioMediaType>,
        prequestedoutputformat: Ref<IAudioMediaType>,
    ) -> Result<IAudioMediaType> {
        guard("IsOutputFormatSupported", || {
            accept_format("output", poppositeformat, prequestedoutputformat)
        })
    }

    fn GetInputChannelCount(&self) -> Result<u32> {
        // SAFETY: not called while processing (see the module comment).
        let channels = unsafe { (*self.state.get()).channels };
        log::debug(&format!("GetInputChannelCount -> {channels}"));
        u32::try_from(channels).map_err(|_| E_FAIL.into())
    }
}

/// Copies `text` into a fixed, NUL-terminated UTF-16 field, cutting it if too long.
fn copy_utf16(dest: &mut [u16], text: &str) {
    let room = dest.len().saturating_sub(1);
    for (slot, unit) in dest.iter_mut().zip(text.encode_utf16().take(room)) {
        *slot = unit;
    }
}

/// The one connection descriptor on each side, as a reference.
///
/// # Safety
/// `connections` must point to `count` valid pointers to valid descriptors.
unsafe fn single_descriptor<'a>(
    count: u32,
    connections: *const *const APO_CONNECTION_DESCRIPTOR,
) -> Result<&'a APO_CONNECTION_DESCRIPTOR> {
    if count != 1 || connections.is_null() {
        return Err(E_INVALIDARG.into());
    }
    // SAFETY: the caller promised `count` (= 1) valid pointers.
    let descriptor = unsafe { *connections };
    if descriptor.is_null() {
        return Err(E_POINTER.into());
    }
    // SAFETY: non-null and valid by the caller's promise.
    Ok(unsafe { &*descriptor })
}

impl IAudioProcessingObjectConfiguration_Impl for Apo_Impl {
    fn LockForProcess(
        &self,
        u32numinputconnections: u32,
        ppinputconnections: *const *const APO_CONNECTION_DESCRIPTOR,
        u32numoutputconnections: u32,
        ppoutputconnections: *const *const APO_CONNECTION_DESCRIPTOR,
    ) -> Result<()> {
        guard("LockForProcess", || {
            // SAFETY: Windows passes valid descriptor arrays to LockForProcess.
            let (input, output) = unsafe {
                (
                    single_descriptor(u32numinputconnections, ppinputconnections)?,
                    single_descriptor(u32numoutputconnections, ppoutputconnections)?,
                )
            };
            let input_format = read_format(input.pFormat.as_ref().ok_or(E_POINTER)?)?;
            let output_format = read_format(output.pFormat.as_ref().ok_or(E_POINTER)?)?;
            if input_format != output_format {
                return Err(APOERR_FORMAT_NOT_SUPPORTED.into());
            }

            // SAFETY: Windows does not call APOProcess while locking.
            let state = unsafe { &mut *self.state.get() };
            let mode = state.processor.configure(input_format);
            state.channels = input_format.channels;
            state.max_frames = input.u32MaxFrameCount.min(output.u32MaxFrameCount) as usize;

            let frames = state.processor.latency_frames() as i64;
            let latency = frames * 10_000_000 / i64::from(input_format.sample_rate.max(1));
            self.latency_100ns.store(latency, Ordering::Relaxed);
            self.ticks_per_second
                .store(ticks_per_second(), Ordering::Relaxed);
            self.sample_rate
                .store(input_format.sample_rate, Ordering::Relaxed);

            log::debug(&format!(
                "LockForProcess: {} Hz, {} ch, float32={}, mode={mode:?}",
                input_format.sample_rate, input_format.channels, input_format.is_float32
            ));
            Ok(())
        })
    }

    fn UnlockForProcess(&self) -> Result<()> {
        // SAFETY: Windows does not call APOProcess while unlocking.
        let processor = unsafe { &mut (*self.state.get()).processor };
        log::debug(&format!(
            "UnlockForProcess after {} blocks, processor mode {:?}",
            self.blocks.load(Ordering::Relaxed),
            processor.mode()
        ));
        log::info(&format!(
            "timing: {}",
            self.timing.take_summary(
                self.ticks_per_second.load(Ordering::Relaxed),
                self.sample_rate.load(Ordering::Relaxed)
            )
        ));
        // Stops the config watcher thread and logs what the runner did.
        processor.release();
        Ok(())
    }
}

impl IAudioProcessingObjectRT_Impl for Apo_Impl {
    fn APOProcess(
        &self,
        u32numinputconnections: u32,
        ppinputconnections: *const *const APO_CONNECTION_PROPERTY,
        u32numoutputconnections: u32,
        ppoutputconnections: *mut *mut APO_CONNECTION_PROPERTY,
    ) {
        self.blocks.fetch_add(1, Ordering::Relaxed);
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: Windows passes valid connection arrays to APOProcess, and does not run
            // it together with LockForProcess.
            unsafe {
                self.process_block(
                    u32numinputconnections,
                    ppinputconnections,
                    u32numoutputconnections,
                    ppoutputconnections,
                );
            }
        }));
        if outcome.is_err() {
            // SAFETY: as above.
            unsafe { (*self.state.get()).processor.mark_faulted() };
        }
    }

    fn CalcInputFrames(&self, u32outputframecount: u32) -> u32 {
        u32outputframecount
    }

    fn CalcOutputFrames(&self, u32inputframecount: u32) -> u32 {
        u32inputframecount
    }
}

impl Apo_Impl {
    /// One block: copy input to output if they are different buffers, then let the
    /// processor work on the output in place. A silent block stays silent without any work.
    ///
    /// # Safety
    /// The pointers must be what Windows gives `APOProcess`, and nothing else may use
    /// `self.state` meanwhile.
    unsafe fn process_block(
        &self,
        num_inputs: u32,
        inputs: *const *const APO_CONNECTION_PROPERTY,
        num_outputs: u32,
        outputs: *mut *mut APO_CONNECTION_PROPERTY,
    ) {
        if num_inputs != 1 || num_outputs != 1 || inputs.is_null() || outputs.is_null() {
            return;
        }
        // SAFETY: one valid pointer on each side, checked above.
        let (input, output) = unsafe { (*inputs, *outputs) };
        if input.is_null() || output.is_null() {
            return;
        }
        // SAFETY: both non-null and valid for this call.
        let (input, output) = unsafe { (&*input, &mut *output) };

        output.u32ValidFrameCount = input.u32ValidFrameCount;
        output.u32BufferFlags = input.u32BufferFlags;
        if input.u32BufferFlags == BUFFER_SILENT || input.u32BufferFlags != BUFFER_VALID {
            return;
        }

        // SAFETY: see the function's contract.
        let state = unsafe { &mut *self.state.get() };
        let frames = (input.u32ValidFrameCount as usize).min(state.max_frames);
        let samples = frames * state.channels;
        let (src, dst) = (input.pBuffer as *const f32, output.pBuffer as *mut f32);
        if samples == 0 || src.is_null() || dst.is_null() || !src.is_aligned() || !dst.is_aligned()
        {
            return;
        }

        if src != dst.cast_const() {
            // SAFETY: Windows sized both buffers for `max_frames` frames of `channels`.
            unsafe { ptr::copy(src, dst, samples) };
        }
        // SAFETY: as above; the output buffer is ours to modify for this call.
        let block = unsafe { slice::from_raw_parts_mut(dst, samples) };

        let started = now_ticks();
        {
            let _flush_denormals = DenormalGuard::new();
            state.processor.process(block);
        }
        self.timing
            .record(now_ticks().saturating_sub(started), frames as u64);
    }
}

impl IAudioSystemEffects_Impl for Apo_Impl {}

// The engine asks for this right after IAudioSystemEffects3 and, when it is missing, throws away
// its own half-built wrapper and then crashes in `CSystemEffectWrapper::QIInternal` (D-30).
// We want no notifications, so the registration list is empty and handling one does nothing.
impl IAudioProcessingObjectNotifications_Impl for Apo_Impl {
    fn GetApoNotificationRegistrationInfo(
        &self,
        aponotifications: *mut *mut APO_NOTIFICATION_DESCRIPTOR,
        count: *mut u32,
    ) -> Result<()> {
        guard("GetApoNotificationRegistrationInfo", || {
            if aponotifications.is_null() || count.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: both pointers are non-null, checked above.
            unsafe {
                aponotifications.write(ptr::null_mut());
                count.write(0);
            }
            Ok(())
        })
    }

    fn HandleNotification(&self, _aponotification: *const APO_NOTIFICATION) {}
}

// The engine asks every effect APO for `IAudioSystemEffects3` and drops it if it is missing
// (seen in the first MFX test, D-29). We expose no user-switchable effects, so both lists are empty.
impl IAudioSystemEffects2_Impl for Apo_Impl {
    fn GetEffectsList(
        &self,
        ppeffectsids: *mut *mut GUID,
        pceffects: *mut u32,
        _event: HANDLE,
    ) -> Result<()> {
        guard("GetEffectsList", || {
            if ppeffectsids.is_null() || pceffects.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: both pointers are non-null, checked above.
            unsafe {
                ppeffectsids.write(ptr::null_mut());
                pceffects.write(0);
            }
            Ok(())
        })
    }
}

impl IAudioSystemEffects3_Impl for Apo_Impl {
    fn GetControllableSystemEffectsList(
        &self,
        effects: *mut *mut AUDIO_SYSTEMEFFECT,
        numeffects: *mut u32,
        _event: HANDLE,
    ) -> Result<()> {
        guard("GetControllableSystemEffectsList", || {
            if effects.is_null() || numeffects.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: both pointers are non-null, checked above.
            unsafe {
                effects.write(ptr::null_mut());
                numeffects.write(0);
            }
            Ok(())
        })
    }

    fn SetAudioSystemEffectState(
        &self,
        _effectid: &GUID,
        _state: AUDIO_SYSTEMEFFECT_STATE,
    ) -> Result<()> {
        guard("SetAudioSystemEffectState", || Err(E_NOTIMPL.into()))
    }
}
