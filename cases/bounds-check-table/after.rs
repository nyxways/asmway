#[unsafe(no_mangle)]
pub fn kernel(table: &[u32; 256], v: &[u8]) -> u32 {
    let mut s = 0u32;
    for x in v {
        s = (s >> 8) ^ table[(s as u8 ^ *x) as usize];
    }
    s
}
