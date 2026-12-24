#include <stddef.h>
#include <stdint.h>

__declspec(dllexport) uint32_t kernel(const uint32_t *v, size_t n) {
    uint32_t h = 0;
    for (size_t i = 0; i < n; i++) {
        h = ((h << 7) | (h >> 25)) ^ v[i];
    }
    return h;
}
