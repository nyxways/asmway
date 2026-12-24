#include <stddef.h>
#include <stdint.h>

__declspec(dllexport) uint32_t kernel(const uint32_t *v, size_t n) {
    uint32_t s = 0;
    for (size_t i = 0; i < n; i++) {
        __builtin_prefetch(v + i + 64);
        s += v[i];
    }
    return s;
}
