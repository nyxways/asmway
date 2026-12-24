#[unsafe(no_mangle)]
pub fn kernel(v: &[u32]) -> Option<u32> {
    let mut s = 0u64;
    for x in v {
        s += u64::from(*x);
    }
    u32::try_from(s).ok()
}
