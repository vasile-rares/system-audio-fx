//! How much CPU the effects need. One block is 480 frames of stereo at 48 kHz: 10 ms of
//! audio, the usual period of the Windows audio engine. The block takes `t` to process, so
//! it uses `t / 10 ms` of one core; the goal is 1-2 %, which is 100-200 microseconds.
//!
//! Run with `cargo bench -p sfx-engine`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::hint::black_box;
use std::time::Duration;

use criterion::measurement::WallTime;
use criterion::{
    BatchSize, BenchmarkGroup, Criterion, Throughput, criterion_group, criterion_main,
};
use sfx_engine::{
    AudioBuffer, Balance, Effect, EqBand, Graph, ParametricEq, Preamp, Runner, StreamConfig,
};

const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: usize = 2;
const FRAMES: usize = 480;

fn ten_bands() -> Vec<EqBand> {
    let mut bands = vec![EqBand::low_shelf(60.0, 4.0)];
    for (freq, gain_db, q) in [
        (120.0, -3.0, 1.0),
        (250.0, 2.0, 1.2),
        (500.0, -2.5, 1.0),
        (1_000.0, 3.0, 1.4),
        (2_000.0, -2.0, 1.0),
        (4_000.0, 3.5, 1.5),
        (8_000.0, -3.0, 1.0),
    ] {
        bands.push(EqBand::peaking(freq, gain_db, q));
    }
    bands.push(EqBand::peaking(12_000.0, 2.0, 1.0));
    bands.push(EqBand::high_shelf(16_000.0, 3.0));
    bands
}

/// Reproducible noise in -0.5..0.5 (a xorshift generator), so the filters see a real signal.
fn noise(samples: usize) -> Vec<f32> {
    let mut state = 0x1234_5678_u32;
    (0..samples)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as f32 / u32::MAX as f32 - 0.5
        })
        .collect()
}

fn prepared(mut effect: impl Effect + 'static) -> Box<dyn Effect> {
    effect.prepare(StreamConfig::new(SAMPLE_RATE, CHANNELS));
    Box::new(effect)
}

fn process_block(effect: &mut dyn Effect, data: &mut [f32]) {
    let mut buf = AudioBuffer::new(data, CHANNELS).unwrap();
    effect.process(black_box(&mut buf));
}

/// Times `effect.process` on a fresh copy of `input` each time (the copy is not timed).
fn bench_block(
    group: &mut BenchmarkGroup<'_, WallTime>,
    name: &str,
    mut effect: Box<dyn Effect>,
    input: &[f32],
) {
    group.bench_function(name, |b| {
        b.iter_batched_ref(
            || input.to_vec(),
            |data| process_block(effect.as_mut(), data),
            BatchSize::SmallInput,
        );
    });
}

fn process_benches(c: &mut Criterion) {
    let signal = noise(FRAMES * CHANNELS);
    let silence = vec![0.0_f32; FRAMES * CHANNELS];

    let mut group = c.benchmark_group("process one 10 ms block (480 frames, stereo, 48 kHz)");
    group.throughput(Throughput::Elements(FRAMES as u64));

    bench_block(
        &mut group,
        "no effect (empty EQ)",
        prepared(ParametricEq::new(Vec::new())),
        &signal,
    );
    bench_block(
        &mut group,
        "EQ, 1 band",
        prepared(ParametricEq::new(vec![EqBand::peaking(1_000.0, 6.0, 1.0)])),
        &signal,
    );
    bench_block(
        &mut group,
        "EQ, 10 bands",
        prepared(ParametricEq::new(ten_bands())),
        &signal,
    );
    bench_block(
        &mut group,
        "EQ, 10 bands, silence in",
        prepared(ParametricEq::new(ten_bands())),
        &silence,
    );
    bench_block(&mut group, "preamp", prepared(Preamp::new(-6.0)), &signal);
    bench_block(&mut group, "balance", prepared(Balance::new(0.3)), &signal);

    // A parameter change in every band, so the whole block is spent gliding. The effect is
    // built in the untimed setup step; only `process` is timed.
    group.bench_function("EQ, 10 bands, every band gliding", |b| {
        b.iter_batched_ref(
            || {
                let mut eq = ParametricEq::new(ten_bands());
                eq.prepare(StreamConfig::new(SAMPLE_RATE, CHANNELS));
                for band in 0..10 {
                    eq.set_param(band * 3 + 1, 5.0);
                }
                (eq, signal.clone())
            },
            |(eq, data)| process_block(eq, data),
            BatchSize::SmallInput,
        );
    });
    group.finish();
}

/// The whole chain the tool uses: preamp, EQ, balance.
fn chain_bench(c: &mut Criterion) {
    let signal = noise(FRAMES * CHANNELS);
    let mut chain: Vec<Box<dyn Effect>> = vec![
        prepared(Preamp::new(-6.0)),
        prepared(ParametricEq::new(ten_bands())),
        prepared(Balance::new(0.3)),
    ];

    let mut group = c.benchmark_group("chain");
    group.throughput(Throughput::Elements(FRAMES as u64));
    group.bench_function("preamp + EQ 10 bands + balance", |b| {
        b.iter_batched_ref(
            || signal.clone(),
            |data| {
                let mut buf = AudioBuffer::new(data, CHANNELS).unwrap();
                for effect in &mut chain {
                    effect.process(black_box(&mut buf));
                }
            },
            BatchSize::SmallInput,
        );
    });
    group.finish();
}

/// The same chain behind the `Runner`: what the APO really runs. The difference to
/// `chain_bench` is the cost of the safety nets (input copy, scans of the input and output).
fn runner_bench(c: &mut Criterion) {
    let signal = noise(FRAMES * CHANNELS);
    let silence = vec![0.0_f32; FRAMES * CHANNELS];
    let stream = StreamConfig::new(SAMPLE_RATE, CHANNELS);
    let graph = || {
        let effects: Vec<Box<dyn Effect>> = vec![
            Box::new(Preamp::new(-6.0)),
            Box::new(ParametricEq::new(ten_bands())),
            Box::new(Balance::new(0.3)),
        ];
        Graph::from_effects(effects, stream)
    };

    let mut group = c.benchmark_group("runner");
    group.throughput(Throughput::Elements(FRAMES as u64));
    for (name, input) in [
        ("preamp + EQ 10 bands + balance", &signal),
        ("same, silence in (skipped after 2 blocks)", &silence),
    ] {
        let (mut runner, _sender) = Runner::new(stream, FRAMES, Some(graph()));
        group.bench_function(name, |b| {
            b.iter_batched_ref(
                || input.clone(),
                |data| {
                    let mut buf = AudioBuffer::new(data, CHANNELS).unwrap();
                    runner.process(black_box(&mut buf));
                },
                BatchSize::SmallInput,
            );
        });
    }
    group.finish();
}

/// Work done outside the audio thread, to see what it costs there if called by mistake.
fn control_benches(c: &mut Criterion) {
    let mut group = c.benchmark_group("control side (not for the audio thread)");

    let mut eq = ParametricEq::new(ten_bands());
    eq.prepare(StreamConfig::new(SAMPLE_RATE, CHANNELS));
    let mut gain = 0.0_f32;
    group.bench_function("EQ set_param, one band", |b| {
        b.iter(|| {
            gain = if gain > 5.0 { -5.0 } else { gain + 1.0 };
            eq.set_param(black_box(4), black_box(gain));
        });
    });

    let eq = ParametricEq::new(ten_bands());
    group.bench_function("EQ headroom_db, 10 bands", |b| {
        b.iter(|| black_box(eq.headroom_db(black_box(48_000.0))));
    });
    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3));
    targets = process_benches, chain_bench, runner_bench, control_benches
}
criterion_main!(benches);
