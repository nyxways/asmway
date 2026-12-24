#[unsafe(no_mangle)]
pub fn kernel(out: &mut [u32], m: &[u32]) {
    for row in m.chunks_exact(out.len()) {
        for (o, x) in out.iter_mut().zip(row) {
            *o = o.wrapping_add(*x);
        }
    }
}
