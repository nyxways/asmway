#[unsafe(no_mangle)]
pub fn kernel(v: &[u64], s: &mut [u64; 16]) {
    let [mut s0, mut s1, mut s2, mut s3, mut s4, mut s5, mut s6, mut s7] = [s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]];
    for x in v {
        s0 = s0.rotate_left(1) ^ x.wrapping_mul(s0);
        s1 = s1.rotate_left(2) ^ x.wrapping_mul(s1);
        s2 = s2.rotate_left(3) ^ x.wrapping_mul(s2);
        s3 = s3.rotate_left(4) ^ x.wrapping_mul(s3);
        s4 = s4.rotate_left(5) ^ x.wrapping_mul(s4);
        s5 = s5.rotate_left(6) ^ x.wrapping_mul(s5);
        s6 = s6.rotate_left(7) ^ x.wrapping_mul(s6);
        s7 = s7.rotate_left(8) ^ x.wrapping_mul(s7);
    }
    s[0] = s0;
    s[1] = s1;
    s[2] = s2;
    s[3] = s3;
    s[4] = s4;
    s[5] = s5;
    s[6] = s6;
    s[7] = s7;
    let [mut s8, mut s9, mut s10, mut s11, mut s12, mut s13, mut s14, mut s15] = [s[8], s[9], s[10], s[11], s[12], s[13], s[14], s[15]];
    for x in v {
        s8 = s8.rotate_left(9) ^ x.wrapping_mul(s8);
        s9 = s9.rotate_left(10) ^ x.wrapping_mul(s9);
        s10 = s10.rotate_left(11) ^ x.wrapping_mul(s10);
        s11 = s11.rotate_left(12) ^ x.wrapping_mul(s11);
        s12 = s12.rotate_left(13) ^ x.wrapping_mul(s12);
        s13 = s13.rotate_left(14) ^ x.wrapping_mul(s13);
        s14 = s14.rotate_left(15) ^ x.wrapping_mul(s14);
        s15 = s15.rotate_left(16) ^ x.wrapping_mul(s15);
    }
    s[8] = s8;
    s[9] = s9;
    s[10] = s10;
    s[11] = s11;
    s[12] = s12;
    s[13] = s13;
    s[14] = s14;
    s[15] = s15;
}
