#[unsafe(no_mangle)]
pub fn kernel(values: &[i32], valid: &[u64], lo: i32, hi: i32, sel: &mut [u64], out: &mut [i64]) {
    let words = values.len().div_ceil(64).min(valid.len()).min(sel.len());
    let values = &values[..values.len().min(words * 64)];
    let sel = &mut sel[..words];
    for ((chunk, &present), word) in values.chunks(64).zip(valid).zip(sel.iter_mut()) {
        let mut bits = 0u64;
        for (i, &v) in chunk.iter().enumerate() {
            bits |= u64::from(v >= lo && v < hi) << i;
        }
        *word = bits & present;
    }
    let mut count = 0i64;
    let mut sum = 0i64;
    let mut max = i64::MIN;
    for (i, &v) in values.iter().enumerate() {
        if (sel[i / 64] >> (i % 64)) & 1 != 0 {
            count += 1;
            sum = sum.wrapping_add(i64::from(v));
            max = max.max(i64::from(v));
        }
    }
    if let [c, s, m, ..] = out {
        *c = count;
        *s = sum;
        *m = max;
    }
}
