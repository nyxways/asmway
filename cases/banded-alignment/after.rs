const OUTSIDE: i16 = -16000;
const GAP: i16 = -2;
const LIMIT: usize = 4000;

#[unsafe(no_mangle)]
pub fn kernel(a: &[u8], b: &[u8], prev: &mut [i16], cur: &mut [i16], band: usize) -> i32 {
    let m = a.len();
    let n = b.len();
    if m > LIMIT || n > LIMIT || m.abs_diff(n) > band || prev.len() <= n || cur.len() <= n {
        return i32::MIN;
    }
    let mut prev = &mut prev[..=n];
    let mut cur = &mut cur[..=n];
    for (j, cell) in prev.iter_mut().enumerate() {
        *cell = if j <= band { GAP * j as i16 } else { OUTSIDE };
    }
    cur.fill(OUTSIDE);
    for i in 1..=m {
        let ca = a[i - 1];
        let mut left = if i <= band {
            GAP * i as i16
        } else {
            OUTSIDE
        };
        cur[0] = left;
        for j in 1..=n {
            if i.abs_diff(j) > band {
                left = OUTSIDE;
                cur[j] = left;
                continue;
            }
            let score = if ca == b[j - 1] { 2 } else { -1 };
            let diag = prev[j - 1].saturating_add(score);
            let up = prev[j].saturating_add(GAP);
            left = diag.max(up).max(left.saturating_add(GAP));
            cur[j] = left;
        }
        core::mem::swap(&mut prev, &mut cur);
    }
    i32::from(prev[n])
}
