//! Wedgeless DSP: the effect chain and the effects the strips, phone buses and effect returns use.
//! Native DSP code, kept to the effects Wedgeless uses.
#![deny(unsafe_code)]

pub mod chain;
pub mod error;
pub mod model;
pub mod module;

pub mod carry;
pub mod delay;
pub mod fade;
pub mod fastmath;
pub mod filters;
pub mod gain_reduction;
pub mod graph;
pub mod interp;
pub mod keyfilter;
pub mod matrix;
pub mod modules;
pub mod rt;
pub mod settle;
pub mod smooth;
pub mod stereo;
pub mod validate;
pub mod window;
