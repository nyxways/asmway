#[unsafe(no_mangle)]
pub fn kernel(out: &mut [u8], v: &[f32]) {
    for (o, x) in out.iter_mut().zip(v) {
        // SAFETY: the caller gives values in 0.0..=1.0.
        *o = unsafe { (*x * 255.0).to_int_unchecked::<u8>() };
    }
}
