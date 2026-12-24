#include <stddef.h>
#include <stdint.h>

__declspec(dllexport) void kernel(uint64_t *total, const uint64_t *v, size_t n) {
    uint64_t t = *total;
    for (size_t i = 0; i < n; i++) {
        t = ((t << 3) | (t >> 61)) ^ v[i];
    }
    *total = t;
}
