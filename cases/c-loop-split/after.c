#include <stddef.h>
#include <stdint.h>

#define ROTL(x, r) (((x) << (r)) | ((x) >> (64 - (r))))

__declspec(dllexport) void kernel(const uint64_t *restrict v, size_t n, uint64_t *restrict s) {
    uint64_t s0 = s[0];
    uint64_t s1 = s[1];
    uint64_t s2 = s[2];
    uint64_t s3 = s[3];
    uint64_t s4 = s[4];
    uint64_t s5 = s[5];
    uint64_t s6 = s[6];
    uint64_t s7 = s[7];
    for (size_t i = 0; i < n; i++) {
        uint64_t x = v[i];
        s0 = ROTL(s0, 1) ^ (x * s0);
        s1 = ROTL(s1, 2) ^ (x * s1);
        s2 = ROTL(s2, 3) ^ (x * s2);
        s3 = ROTL(s3, 4) ^ (x * s3);
        s4 = ROTL(s4, 5) ^ (x * s4);
        s5 = ROTL(s5, 6) ^ (x * s5);
        s6 = ROTL(s6, 7) ^ (x * s6);
        s7 = ROTL(s7, 8) ^ (x * s7);
    }
    s[0] = s0;
    s[1] = s1;
    s[2] = s2;
    s[3] = s3;
    s[4] = s4;
    s[5] = s5;
    s[6] = s6;
    s[7] = s7;
    uint64_t s8 = s[8];
    uint64_t s9 = s[9];
    uint64_t s10 = s[10];
    uint64_t s11 = s[11];
    uint64_t s12 = s[12];
    uint64_t s13 = s[13];
    uint64_t s14 = s[14];
    uint64_t s15 = s[15];
    for (size_t i = 0; i < n; i++) {
        uint64_t x = v[i];
        s8 = ROTL(s8, 9) ^ (x * s8);
        s9 = ROTL(s9, 10) ^ (x * s9);
        s10 = ROTL(s10, 11) ^ (x * s10);
        s11 = ROTL(s11, 12) ^ (x * s11);
        s12 = ROTL(s12, 13) ^ (x * s12);
        s13 = ROTL(s13, 14) ^ (x * s13);
        s14 = ROTL(s14, 15) ^ (x * s14);
        s15 = ROTL(s15, 16) ^ (x * s15);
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
