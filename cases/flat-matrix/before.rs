#[unsafe(no_mangle)]
pub fn kernel(out: &mut [u32], m: &[Vec<u32>]) {
    for row in m {
        for j in 0..out.len() {
            out[j] = out[j].wrapping_add(row[j]);
        }
    }
}
