#[unsafe(no_mangle)]
pub fn kernel(v: &[Option<u32>]) -> u32 {
    let mut s = 0u32;
    for x in v {
        s = s.wrapping_add(x.unwrap_or(0));
    }
    s
}
