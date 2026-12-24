#[unsafe(no_mangle)]
pub fn kernel(out: &mut [u32], a: &[u32], b: &[u32]) {
    let n = out.len();
    let (a, b) = (&a[..n], &b[..n]);
    for i in 0..n {
        out[i] = a[i].wrapping_add(b[i]);
    }
}
