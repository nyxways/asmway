#[unsafe(no_mangle)]
pub fn kernel(src: &[u8], stats: &mut [u32]) -> u32 {
    if stats.len() < 4 {
        return 0;
    }
    stats[..4].fill(0);
    let mut depth = 0u32;
    let mut i = 0;
    while i < src.len() {
        match src[i] {
            b'{' | b'[' => {
                depth = depth.wrapping_add(1);
                stats[0] = stats[0].max(depth);
            }
            b'}' | b']' => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            b',' => {
                stats[2] = stats[2].wrapping_add(1);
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
                stats[1] = stats[1].wrapping_add(1);
                stats[3] = stats[3].max(len);
            }
            _ => {}
        }
        i += 1;
    }
    depth
}
