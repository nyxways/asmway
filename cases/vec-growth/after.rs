#[unsafe(no_mangle)]
pub fn kernel(v: &[u32]) -> Vec<u32> {
    v.iter().map(|x| x ^ 1).collect()
}
