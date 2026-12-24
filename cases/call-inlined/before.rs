#[inline(never)]
fn mix(h: u64, x: u64) -> u64 {
    (h ^ x).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29)
}

#[unsafe(no_mangle)]
pub fn kernel(v: &[u64]) -> u64 {
    let mut h = 1;
    for x in v {
        h = mix(h, *x);
    }
    h
}
