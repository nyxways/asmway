#[unsafe(no_mangle)]
pub fn kernel(v: &[u32]) -> u32 {
    let mut m = 0u32;
    for &x in v {
        m = m.max(x);
    }
    m
}
