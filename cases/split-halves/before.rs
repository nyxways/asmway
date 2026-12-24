#[unsafe(no_mangle)]
pub fn kernel(v: &mut [u32]) {
    let half = v.len() / 2;
    for i in 0..half {
        v[i] = v[i].wrapping_add(v[i + half]);
    }
}
