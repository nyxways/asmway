#[unsafe(no_mangle)]
pub fn kernel(v: &[u64], n: usize) -> u64 {
    let v = &v[..n];
    let mut s = 0u64;
    for i in 0..n {
        s = s.rotate_left(5) ^ v[i];
    }
    s
}
