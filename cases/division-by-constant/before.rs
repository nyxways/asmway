#[unsafe(no_mangle)]
pub fn kernel(v: &mut [u32], d: u32) {
    assert!(d != 0);
    for x in v {
        *x /= d;
    }
}
