#[unsafe(no_mangle)]
pub fn kernel(v: &[u32]) -> Vec<u32> {
    let mut out = Vec::new();
    for x in v {
        out.push(x ^ 1);
    }
    out
}
