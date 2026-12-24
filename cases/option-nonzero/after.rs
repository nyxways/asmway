use std::num::NonZeroU32;

#[unsafe(no_mangle)]
pub fn kernel(v: &[Option<NonZeroU32>]) -> u32 {
    let mut s = 0u32;
    for x in v {
        s = s.wrapping_add(x.map_or(0, NonZeroU32::get));
    }
    s
}
