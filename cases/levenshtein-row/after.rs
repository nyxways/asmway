#[unsafe(no_mangle)]
pub fn kernel(a: &[u8], b: &[u8], row: &mut [u32]) -> u32 {
    let n = b.len();
    if row.len() <= n {
        return u32::MAX;
    }
    let row = &mut row[..=n];
    for (j, cell) in row.iter_mut().enumerate() {
        *cell = j as u32;
    }
    for (i, &ca) in a.iter().enumerate() {
        let mut diag = row[0];
        row[0] = i as u32 + 1;
        let mut left = row[0];
        for (cell, &cb) in row[1..].iter_mut().zip(b) {
            let up = *cell;
            let cost = u32::from(ca != cb);
            left = (diag + cost).min(up + 1).min(left + 1);
            *cell = left;
            diag = up;
        }
    }
    row[n]
}
