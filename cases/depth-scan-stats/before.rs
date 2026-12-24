#[unsafe(no_mangle)]
pub fn kernel(src: &[u8], stats: &mut [u32]) -> u32 {
    if stats.len() < 4 {
        return 0;
    }
    let mut deepest = 0u32;
    let mut strings = 0u32;
    let mut commas = 0u32;
    let mut longest = 0u32;
    let mut depth = 0u32;
    let mut i = 0;
    while i < src.len() {
        match src[i] {
            b'{' | b'[' => {
                depth = depth.wrapping_add(1);
                deepest = deepest.max(depth);
            }
            b'}' | b']' => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            b',' => {
                commas = commas.wrapping_add(1);
            }
            b'"' => {
                i += 1;
                let start = i;
                while i < src.len() && src[i] != b'"' {
                    if src[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                let len = (i - start) as u32;
                strings = strings.wrapping_add(1);
                longest = longest.max(len);
            }
            _ => {}
        }
        i += 1;
    }
    stats[0] = deepest;
    stats[1] = strings;
    stats[2] = commas;
    stats[3] = longest;
    depth
}
