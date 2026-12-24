#[unsafe(no_mangle)]
pub fn kernel(
    offsets: &[u32],
    targets: &[u32],
    source: u32,
    dist: &mut [u32],
    queue: &mut [u32],
    seen: &mut [u64],
) -> u64 {
    let n = offsets.len().saturating_sub(1);
    let s = source as usize;
    if s >= n {
        return 0;
    }
    dist[..n].fill(u32::MAX);
    seen[..n.div_ceil(64)].fill(0);
    dist[s] = 0;
    seen[s / 64] |= 1u64 << (s % 64);
    queue[0] = source;
    let mut head = 0;
    let mut tail = 1;
    let mut total = 0u64;
    while head < tail {
        let u = queue[head] as usize;
        head += 1;
        let next = dist[u].wrapping_add(1);
        let first = offsets[u] as usize;
        let last = offsets[u + 1] as usize;
        for &w in &targets[first..last] {
            let v = w as usize;
            let bit = 1u64 << (v % 64);
            let word = seen[v / 64];
            if word & bit == 0 {
                seen[v / 64] = word | bit;
                dist[v] = next;
                queue[tail] = w;
                tail += 1;
                total = total.wrapping_add(u64::from(next));
            }
        }
    }
    total.wrapping_add((tail as u64) << 32)
}
