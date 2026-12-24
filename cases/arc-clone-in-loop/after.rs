use std::sync::Arc;

#[unsafe(no_mangle)]
pub fn kernel(v: &[u32], key: &Arc<u32>) -> u32 {
    let key: &u32 = key;
    let mut s = 0u32;
    for x in v {
        s = s.wrapping_add(x ^ *key);
    }
    s
}
