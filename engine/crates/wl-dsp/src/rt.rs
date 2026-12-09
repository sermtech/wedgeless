//! Real-time helpers. The only module allowed unsafe code (CPU denormal flags).
#![allow(unsafe_code)]

/// FTZ and DAZ on this thread (x86_64); does nothing elsewhere.
pub fn enable_flush_to_zero() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: reads and writes only the MXCSR register of this thread; the memory operand is a local.
    unsafe {
        let mut csr: u32 = 0;
        std::arch::asm!("stmxcsr [{}]", in(reg) &mut csr, options(nostack, preserves_flags));
        csr |= 0x8040;
        std::arch::asm!("ldmxcsr [{}]", in(reg) &csr, options(nostack, readonly, preserves_flags));
    }
}

/// Non-finite samples become 0.0. Returns how many were replaced.
pub fn sanitize(audio: &mut [f32]) -> usize {
    let mut count = 0;
    for sample in audio.iter_mut() {
        if !sample.is_finite() {
            *sample = 0.0;
            count += 1;
        }
    }
    count
}
