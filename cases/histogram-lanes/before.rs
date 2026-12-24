#[unsafe(no_mangle)]
pub fn kernel(img: &mut [u8]) -> u32 {
    if img.is_empty() || img.len() > 1 << 24 {
        return 0;
    }
    let mut hist = [0u32; 256];
    for &p in img.iter() {
        hist[usize::from(p)] += 1;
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
