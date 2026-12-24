#[unsafe(no_mangle)]
pub fn kernel(out: &mut [u32], a: &[u32], b: &[u32]) {
    for i in 0..out.len() {
        out[i] = a[i].wrapping_add(b[i]);
    }
}
