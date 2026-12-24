#[unsafe(no_mangle)]
pub fn kernel(img: &mut [u8]) -> u32 {
    if img.is_empty() || img.len() > 1 << 24 {
        return 0;
    }
    let mut hist = [0u32; 256];
    let mut lanes = [[0u32; 256]; 4];
    let mut quads = img.chunks_exact(4);
    for quad in &mut quads {
        lanes[0][usize::from(quad[0])] += 1;
        lanes[1][usize::from(quad[1])] += 1;
        lanes[2][usize::from(quad[2])] += 1;
        lanes[3][usize::from(quad[3])] += 1;
    }
    for &p in quads.remainder() {
        lanes[0][usize::from(p)] += 1;
    }
    for (i, bin) in hist.iter_mut().enumerate() {
        *bin = lanes[0][i] + lanes[1][i] + lanes[2][i] + lanes[3][i];
    }
    let first = hist.iter().copied().find(|&c| c != 0).unwrap_or(0);
    let span = img.len() as u32 - first;
    if span == 0 {
        return 0;
    }
    let mut lut = [0u8; 256];
    let mut cdf = 0u32;
    for (entry, &count) in lut.iter_mut().zip(hist.iter()) {
        cdf += count;
        *entry = ((cdf.saturating_sub(first) * 255 + span / 2) / span) as u8;
    }
    let mut changed = 0u32;
    for p in img.iter_mut() {
        let mapped = lut[usize::from(*p)];
        changed += u32::from(mapped != *p);
        *p = mapped;
    }
    changed
}
