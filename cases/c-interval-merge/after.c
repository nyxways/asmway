#include <stdint.h>
#include <stddef.h>

struct span {
    int32_t lo;
    int32_t hi;
};

static inline int32_t later(int32_t a, int32_t b)
{
    return a > b ? a : b;
}

static inline uint32_t emit(struct span *dst, struct span s)
{
    *dst = s;
    return (uint32_t)s.hi - (uint32_t)s.lo;
}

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
    struct span cur = in[0];
    const struct span *end = in + n;

    for (const struct span *p = in + 1; p != end; p++) {
        struct span s = *p;
        if (s.lo <= cur.hi) {
            cur.hi = later(cur.hi, s.hi);
        } else {
            covered += emit(&out[m], cur);
            m++;
            if (m == cap) {
                return covered ^ ((uint32_t)m << 24);
            }
            cur = s;
        }
    }

    covered += emit(&out[m], cur);
    m++;

    return covered ^ ((uint32_t)m << 24);
}
