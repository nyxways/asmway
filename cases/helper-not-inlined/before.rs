#[unsafe(no_mangle)]
pub fn kernel(weights: &[u32], values: &[u32], capacity: u32) -> u64 {
    let cap = capacity as usize;
    let mut prev = vec![0u64; cap + 1];
    let mut cur = vec![0u64; cap + 1];
    for (&weight, &value) in weights.iter().zip(values) {
        let w = weight as usize;
        if w > cap {
            continue;
        }
        cur[..w].copy_from_slice(&prev[..w]);
        let gain = u64::from(value);
        let cells = cur[w..].iter_mut().zip(&prev[w..]).zip(&prev);
        for ((out, &skip), &base) in cells {
            *out = skip.max(base + gain);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    let best = prev[cap];
    let tightest = prev.iter().position(|&x| x == best).unwrap_or(cap);
    best.wrapping_mul(65_537) ^ tightest as u64
}
