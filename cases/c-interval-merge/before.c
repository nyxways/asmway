#include <stdint.h>
#include <stddef.h>

struct span {
    int32_t lo;
    int32_t hi;
};

__declspec(dllexport) uint32_t kernel(struct span *in, int32_t n, struct span *out, int32_t cap)
{
    for (int32_t i = 1; i < n; i++) {
        struct span key = in[i];
        int32_t j = i;
        while (j > 0 && in[j - 1].lo > key.lo) {
            in[j] = in[j - 1];
            j--;
        }
        in[j] = key;
    }

    if (n <= 0 || cap <= 0) {
        return 0;
    }

    int32_t m = 0;
    uint32_t covered = 0;
    int32_t lo = in[0].lo;
    int32_t hi = in[0].hi;

    for (int32_t i = 1; i < n; i++) {
        if (in[i].lo <= hi) {
            if (in[i].hi > hi) {
                hi = in[i].hi;
            }
            continue;
        }
        out[m].lo = lo;
        out[m].hi = hi;
        covered += (uint32_t)hi - (uint32_t)lo;
        m++;
        if (m == cap) {
            return covered ^ ((uint32_t)m << 24);
        }
        lo = in[i].lo;
        hi = in[i].hi;
    }

    out[m].lo = lo;
    out[m].hi = hi;
    covered += (uint32_t)hi - (uint32_t)lo;
    m++;

    return covered ^ ((uint32_t)m << 24);
}
