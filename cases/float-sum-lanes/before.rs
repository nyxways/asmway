#[unsafe(no_mangle)]
pub fn kernel(v: &[f32]) -> f32 {
    let mut s = 0.0;
    for x in v {
        s += *x;
    }
    s
}
