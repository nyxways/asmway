#[unsafe(no_mangle)]
pub fn kernel(v: &[u32]) -> Option<u32> {
    let mut s = 0u32;
    for x in v {
        s = s.checked_add(*x)?;
    }
    Some(s)
}
