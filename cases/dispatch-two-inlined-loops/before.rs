#[inline(always)]
fn sum_bytes(v: &[u8]) -> u64 {
    let mut s = 0u64;
    for x in v {
        s += u64::from(*x);
    }
    s
}

#[inline(always)]
fn count_above(v: &[u8], t: u8) -> u64 {
    let mut n = 0u64;
    for x in v {
        if *x > t {
            n += 1;
        }
    }
    n
}

#[rustfmt::skip]
#[unsafe(no_mangle)]
pub fn kernel(v: &[u8], t: u8, wide: bool) -> u64 {
    if wide { sum_bytes(v) } else { count_above(v, t) }
}
