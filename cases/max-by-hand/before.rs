#[unsafe(no_mangle)]
pub fn kernel(v: &[u32]) -> u32 {
    let mut m = 0u32;
    for &x in v {
        if x > m {
            m = x;
        }
    }
    m
}
