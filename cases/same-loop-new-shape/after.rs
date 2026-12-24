#[unsafe(no_mangle)]
pub fn kernel(values: &[u32]) -> u32 {
    values.iter().fold(0u32, |sum, value| {
        let turned = sum.rotate_left(7);
        turned ^ *value
    })
}
