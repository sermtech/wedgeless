//! Built-in processors.
use crate::module::Registry;

pub mod compressor;
pub mod cut;
pub mod delay;
pub mod eq;
pub mod gain;
pub mod gate;
pub mod limiter;
pub mod reverb;
pub mod trim;

/// Registers every built-in type.
pub fn register_builtin(registry: &mut Registry) {
    registry.register("gain", || Box::new(gain::Gain::new()));
    registry.register("trim", || Box::new(trim::Trim::new()));
    registry.register("cut", || Box::new(cut::Cut::new()));
    registry.register("eq", || Box::new(eq::Eq::new()));
    registry.register("gate", || Box::new(gate::Gate::new()));
    registry.register("compressor", || Box::new(compressor::Compressor::new()));
    registry.register("limiter", || Box::new(limiter::Limiter::new()));
    registry.register("reverb", || Box::new(reverb::Reverb::new()));
    registry.register("delay", || Box::new(delay::Delay::new()));
}
