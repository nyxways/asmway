#[unsafe(no_mangle)]
pub fn kernel(out: &mut [u8], v: &[f32]) {
    for (o, x) in out.iter_mut().zip(v) {
        *o = (*x * 255.0) as u8;
    }
}
