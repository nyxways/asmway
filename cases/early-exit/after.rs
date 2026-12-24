#[unsafe(no_mangle)]
pub fn kernel(v: &[u8]) -> bool {
    let mut all = 0u8;
    for x in v {
        all |= *x;
    }
    all < 0x80
}
