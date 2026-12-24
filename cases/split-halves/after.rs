#[unsafe(no_mangle)]
pub fn kernel(v: &mut [u32]) {
    let half = v.len() / 2;
    let (low, high) = v.split_at_mut(half);
    for (x, y) in low.iter_mut().zip(high.iter()) {
        *x = x.wrapping_add(*y);
    }
}
