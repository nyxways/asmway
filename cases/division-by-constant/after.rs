#[unsafe(no_mangle)]
pub fn kernel(v: &mut [u32], _d: u32) {
    for x in v {
        *x /= 10;
    }
}
