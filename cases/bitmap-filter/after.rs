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
    for (chunk, &word) in values.chunks(64).zip(sel.iter()) {
        let mut bits = word;
        while bits != 0 {
            let v = i64::from(chunk[bits.trailing_zeros() as usize]);
            count += 1;
            sum = sum.wrapping_add(v);
            max = max.max(v);
            bits &= bits - 1;
        }
    }
    if let [c, s, m, ..] = out {
        *c = count;
        *s = sum;
        *m = max;
    }
}
