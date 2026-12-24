#[unsafe(no_mangle)]
pub fn kernel(v: &[f32]) -> f32 {
    let mut lanes = [0.0f32; 8];
    let (chunks, rest) = v.as_chunks::<8>();
    for c in chunks {
        for i in 0..8 {
            lanes[i] += c[i];
        }
    }
    let mut s = 0.0;
    for x in lanes.iter().chain(rest) {
        s += *x;
    }
    s
}
