//! Helpers shared by the engine's tests: a counting allocator, building and running one module, and dB maths.
#![allow(dead_code, unsafe_code)]
use wl_dsp::model::{ParamMap, ParamValue, StereoMode};
use wl_dsp::module::{BlockIo, KeyInput, Module, ProcessConfig};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

// Counts allocations and frees only on a thread that is inside an audio call.
struct CountingAlloc;
thread_local! {
    static IN_AUDIO: Cell<bool> = const { Cell::new(false) };
    static AUDIO_HEAP_OPS: Cell<u64> = const { Cell::new(0) };
}
fn note_heap_op() {
    let _ = IN_AUDIO.try_with(|flag| {
        if flag.get() {
            let _ = AUDIO_HEAP_OPS.try_with(|n| n.set(n.get() + 1));
        }
    });
}
// SAFETY: forwards every call unchanged to the system allocator.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note_heap_op();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        note_heap_op();
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note_heap_op();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}
#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

/// Heap operations (allocations, frees and reallocations) this thread made inside `f`.
pub fn heap_ops_during(f: impl FnOnce()) -> u64 {
    AUDIO_HEAP_OPS.with(|n| n.set(0));
    IN_AUDIO.with(|flag| flag.set(true));
    f();
    IN_AUDIO.with(|flag| flag.set(false));
    AUDIO_HEAP_OPS.with(|n| n.get())
}

pub const SR: u32 = 48_000;

/// The key of a test run: own audio, an external signal (the slice covers the whole run), or lost.
#[derive(Clone, Copy)]
pub enum K<'a> {
    Own,
    Ext(&'a [f32]),
    Lost,
}

/// A module prepared at SR with max_block 1024, stereo linked, then loaded with these params.
pub fn prepared<M: Module>(m: M, channels: usize, params: &[(&str, f64)]) -> M {
    prepared_in(m, channels, StereoMode::Linked, params)
}

/// A module prepared at SR with max_block 1024 in this stereo mode, then loaded with these params.
pub fn prepared_in<M: Module>(mut m: M, channels: usize, stereo: StereoMode, params: &[(&str, f64)]) -> M {
    m.prepare(&ProcessConfig { sample_rate: SR, max_block: 1024, channels, stereo }).unwrap();
    load(&mut m, params);
    m
}

pub fn numbers(params: &[(&str, f64)]) -> ParamMap {
    params.iter().map(|(name, value)| (name.to_string(), ParamValue::Number(*value))).collect()
}

pub fn state(entries: &[(&str, ParamValue)]) -> ParamMap {
    entries.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

pub fn load<M: Module + ?Sized>(m: &mut M, params: &[(&str, f64)]) {
    m.load_state(&numbers(params)).unwrap();
}

/// Mono, in blocks of at most 1024 frames.
pub fn run<M: Module + ?Sized>(m: &mut M, audio: &mut [f32], key: K) {
    let mut start = 0;
    while start < audio.len() {
        let end = (start + 1024).min(audio.len());
        let key_block = match key {
            K::Own => KeyInput::Own,
            K::Ext(k) => KeyInput::External(&k[start..end]),
            K::Lost => KeyInput::Lost,
        };
        let mut io = BlockIo { left: &mut audio[start..end], right: None, key: key_block };
        m.process(&mut io);
        start = end;
    }
}

/// Stereo, in blocks of at most 1024 frames. The two channels must be the same length.
pub fn run_stereo<M: Module + ?Sized>(m: &mut M, left: &mut [f32], right: &mut [f32], key: K) {
    assert_eq!(left.len(), right.len(), "run_stereo needs channels of one length");
    let mut start = 0;
    while start < left.len() {
        let end = (start + 1024).min(left.len());
        let key_block = match key {
            K::Own => KeyInput::Own,
            K::Ext(k) => KeyInput::External(&k[start..end]),
            K::Lost => KeyInput::Lost,
        };
        let mut io = BlockIo { left: &mut left[start..end], right: Some(&mut right[start..end]), key: key_block };
        m.process(&mut io);
        start = end;
    }
}

/// Runs a constant level and returns the gain (output over input) of every sample.
pub fn gains<M: Module + ?Sized>(m: &mut M, level: f32, frames: usize, key: K) -> Vec<f32> {
    let mut audio = vec![level; frames];
    run(m, &mut audio, key);
    audio.iter().map(|y| y / level).collect()
}

pub fn db(gain: f32) -> f32 {
    20.0 * gain.log10()
}

pub fn lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// A sine at SR.
pub fn sine(amp: f32, hz: f32, start: usize, frames: usize) -> Vec<f32> {
    (start..start + frames).map(|n| amp * (2.0 * std::f32::consts::PI * hz * n as f32 / SR as f32).sin()).collect()
}

/// The largest jump between neighbouring samples.
pub fn max_step(audio: &[f32]) -> f32 {
    audio.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max)
}
