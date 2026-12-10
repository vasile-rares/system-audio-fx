# References

Reading material and code to learn from, grouped by the milestone where it helps
(see [roadmap.md](roadmap.md)). Each entry says why it matters for this project.

Licences matter: read code for ideas, but only copy from sources whose licence fits the
project (the project licence is still open). GPL code is read-only for now.
Versions, maintenance status and some claims below come from a quick search, not from
using the code: check before depending on anything.

## Start here

The few sources with the most value for the next milestones:

1. [Audio EQ Cookbook (W3C)](https://www.w3.org/TR/audio-eq-cookbook): the biquad formulas for M1.
2. [`tympan-apo`](https://docs.rs/crate/tympan-apo/latest): a Rust APO framework; decides how M2 is built.
3. [SwapAPO sample (Microsoft)](https://github.com/Microsoft/Windows-driver-samples/tree/main/audio/sysvad/APO): the official APO example, in C++.
4. [Equalizer APO developer documentation](https://sourceforge.net/p/equalizerapo/wiki/Developer%20documentation/): how a third-party APO is registered in practice.
5. [Real-time audio programming 101](https://hn.jakechampion.name/reader/http://www.rossbencina.com/code/real-time-audio-programming-101-time-waits-for-nothing) (Ross Bencina): why the audio-thread rules exist.

## Learning DSP

- [The Scientist and Engineer's Guide to Digital Signal Processing](https://www.analog.com/en/resources/technical-books/scientist_engineers_guide.html) (Steven W. Smith). Free, little heavy maths, general DSP. Good first read.
- [Awesome-Audio-DSP: free textbooks and courses](https://github.com/hollance/Awesome-Audio-DSP/blob/main/FREE_ONLINE_TEXTBOOKS_AND_COURSES.md). Curated list; includes *Think DSP* (Allen Downey), which teaches DSP through code.
- [Introduction to Digital Filters](https://www.dsprelated.com/freebooks/filters/) (Julius O. Smith, Stanford). Free, audio-oriented, maths-heavy: read selectively when a filter needs to be understood in depth.

## M1 · Filters and EQ

- [Audio EQ Cookbook (W3C)](https://www.w3.org/TR/audio-eq-cookbook) (Robert Bristow-Johnson). The standard biquad coefficient formulas: peaking, shelves, low/high pass, notch. Also the formulas Equalizer APO users' presets assume. Classic copy: [musicdsp.org](https://musicdsp.readthedocs.io/en/latest/Filters/198-rbj-audio-eq-cookbook.html).
- Andrew Simper (Cytomic), *Solving the Continuous SVF Equations Using Trapezoidal Integration and Equivalent Circuits* ([PDF](https://cytomic.com/files/dsp/SvfLinearTrapOptimised2.pdf), [C++ version](https://gist.github.com/hollance/2891d89c57adc71d9560bcf0e1e55c4b), [Rust crate `simper-filter`](https://docs.rs/simper-filter)). Same frequency response as the cookbook biquads, but stays well-behaved when parameters change while audio plays. Relevant because sliders must glide without clicks: a candidate for the EQ's filter structure, or for the filters whose parameters move.

Existing Rust crates, to read and compare against (not dependencies):

- [`biquad`](https://docs.rs/crate/biquad/latest/source/). General-purpose, `f32` and `f64`; recommends Direct Form II Transposed for static filters.
- [`reflow_dsp`](https://docs.rs/crate/reflow_dsp/latest). Direct Form II Transposed, MIT or Apache-2.0.
- [`math-iir-fir`](https://docs.rs/math-iir-fir/0.3.2/src/math_audio_iir_fir/mod.rs.html). Parametric EQ, exports Equalizer APO presets; useful for the `config.txt` import idea.
- [`synfx-dsp`](https://docs.rs/crate/synfx-dsp/0.5.1/source/src/biquad.rs). GPL-3.0: read only.

Reference implementation of a whole effect framework in Rust:

- [NIH-plug](https://github.com/robbert-vdh/nih-plug), now in maintenance mode; active fork [nice-plug](https://codeberg.org/BillyDM/nih-plug). A VST3/CLAP plugin framework: good to read for parameter smoothing, parameter descriptions, and how to structure real-time code in Rust. Check the licence of the parts you read.

## M2 · APO and Windows

- [`tympan-apo`](https://docs.rs/crate/tympan-apo/latest) ([overview](https://docs.rs/crate/tympan-apo/0.1.0/source/docs/overview.md), [architecture](https://docs.rs/crate/tympan-apo/latest/source/docs/architecture.md), [passthrough example](https://docs.rs/crate/tympan-apo/latest/source/examples/passthrough.rs)). Rust framework for APOs: COM plumbing, format types, real-time primitives, INF generation, a `register_apo!` macro. Version 0.1.0; its source repository wasn't found. The first thing to evaluate in M2.
- [SwapAPO, Windows-driver-samples](https://github.com/Microsoft/Windows-driver-samples/tree/main/audio/sysvad/APO). Microsoft's sample APO (swaps left and right); also the "compress" sample. The official reference for what an APO must implement.
- [Implementing Audio Processing Objects](https://learn.microsoft.com/windows-hardware/drivers/audio/implementing-audio-processing-objects), [APO architecture](https://learn.microsoft.com/windows-hardware/drivers/audio/audio-processing-object-architecture), [Windows 11 APIs for APOs](https://learn.microsoft.com/windows-hardware/drivers/audio/windows-11-apis-for-audio-processing-objects), [Combine custom and Windows APOs](https://learn.microsoft.com/windows-hardware/drivers/audio/combine-custom-and-windows-apos) (Microsoft Learn).
- [Equalizer APO developer documentation](https://sourceforge.net/p/equalizerapo/wiki/Developer%20documentation/). How it registers itself: per endpoint under `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render\{endpoint}\FxProperties`, backing up the original APO values it replaces and chaining to them. This is the mechanism our install service has to reproduce. Equalizer APO is GPL: read, don't copy.
- [dechamps/APO](https://github.com/dechamps/APO). Notes on third-party APOs: slots (SFX/MFX/EFX and the older LFX/GFX), what Windows actually does. Sources disagree on how LFX/GFX map to the modern slots: check against Microsoft's docs.
- [`windows` crate `#[implement]`](https://docs.rs/windows-implement) and [`windows_core::implement`](https://docs.rs/windows-core/0.57.0/windows_core/attr.implement.html). How to implement a COM interface in Rust, if we write the APO without `tympan-apo`. The macro changed between versions: read the docs of the version we use.
- [Equalizer APO downloads and changelog](https://sourceforge.net/projects/equalizerapo/files) and [VST plugin issues inside audiodg](https://sourceforge.net/p/equalizerapo/tickets/228) (ticket #228).

## M3 · Real-time audio

- [Real-time audio programming 101: time waits for nothing](https://hn.jakechampion.name/reader/http://www.rossbencina.com/code/real-time-audio-programming-101-time-waits-for-nothing) (Ross Bencina). The basis for the rules in [crates/CLAUDE.md](../crates/CLAUDE.md).
- Timur Doumler's talks (search the CppCon and ADC YouTube channels): *C++ in the Audio Industry* (CppCon 2015), *Lock-Free Programming with Modern C++* ([ACCU 2017 slides](https://accu.org/conf-docs/PDFs_2017/Timur_Doumler_Slides.pdf)), *Using Locks in Real-Time Audio Processing, Safely* (ADC 2020), *Thread Synchronisation in Real-Time Audio Processing with RCU*, *Wait-Free Thread Synchronisation with the SeqLock* (ADC 2024). C++, but the patterns map directly onto the engine's config swap and shared-memory parameters.
- [Wait-free programming from scratch](https://jatinchowdhury18.medium.com/wait-free-programming-from-scratch-5ac6a65c23c4). Lock-free communication with the audio thread.

Rust crates for real-time work:

- [`rtrb`](https://docs.rs/crate/rtrb/latest). Wait-free single-producer single-consumer ring buffer: messages to and from the audio thread.
- [`basedrop`](https://docs.rs/crate/rtrb-basedrop/latest) (via `rtrb-basedrop`). Frees memory on another thread instead of the audio thread: matches "the old graph is freed on the background thread".
- [`assert_no_alloc`](https://lib.rs/crates/assert_no_alloc). Debug-build allocator that reports any allocation on the audio thread. Last release seen is from 2021: check it still works.
- [`no_denormals`](https://docs.rs/no_denormals). Sets flush-to-zero on x86/ARM. **Caveat:** Rust's docs say changing these CPU flags is undefined behaviour, because the compiler assumes the default state. Before relying on it, compare with how other Rust audio code does it (e.g. [`truce-core`](https://docs.rs/crate/truce-core/0.49.4/source/src/denormal.rs)) and with avoiding denormals in the filters themselves.

## M4 · Tray service

- [Audio session events](https://learn.microsoft.com/windows/win32/coreaudio/audio-session-events), [`IAudioSessionManager2`](https://learn.microsoft.com/windows/win32/api/audiopolicy/nn-audiopolicy-iaudiosessionmanager2), [`IAudioSessionNotification`](https://learn.microsoft.com/windows/win32/api/audiopolicy/nn-audiopolicy-iaudiosessionnotification) (Microsoft Learn). How the tray service sees which application starts playing audio, for per-application presets. Enumerate existing sessions first, then register for notifications, and use COM in the multithreaded apartment.

## M7 · Effects and headphone profiles

- [AutoEq](https://github.com/jaakkopasanen/AutoEq) ([wiki](https://www.github.com/jaakkopasanen/AutoEq/wiki)). Headphone corrections computed from public measurements, published as parametric EQ in Equalizer APO format. The source for "look up a headphone profile by model". Check the repository's `results` folder for the exact file format and its licence before redistributing data.

## M8 · External plugins

- [CLAP specification](https://github.com/free-audio/clap). MIT; every function documents which thread may call it, which helps keep the engine's real-time rules. Also [clap-validator](https://github.com/free-audio/clap-validator) for testing plugin loading.
- [Clack](https://github.com/prokopyl/clack). Rust wrappers for CLAP, including the host side.
- [VST 3 developer portal and licence](https://steinbergmedia.github.io/vst3_dev_portal).

## Later

- [RNNoise](https://github.com/xiph/rnnoise) and [DeepFilterNet](https://github.com/Rikorose/DeepFilterNet) (M9).
- [Zed on Windows](https://zed.dev/docs/windows), GPUI reference (M6).
