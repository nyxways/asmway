#[unsafe(no_mangle)]
pub fn kernel(v: &[u8]) -> bool {
    for x in v {
        if *x >= 0x80 {
            return false;
        }
    }
    true
}
