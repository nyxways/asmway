#[unsafe(no_mangle)]
pub fn kernel(v: &[Option<u32>]) -> u32 {
    let mut s = 0u32;
    for x in v {
        s = s.rotate_left(7) ^ x.unwrap_or(0);
    }
    s
}
