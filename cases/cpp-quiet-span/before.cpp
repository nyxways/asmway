#include <stddef.h>
#include <stdint.h>

extern "C" __declspec(dllexport) uint64_t kernel(const uint32_t *v, size_t n) {
    uint64_t h = 1;
    for (size_t i = 0; i < n; i++) {
        h = (h ^ v[i]) * 0x100000001b3u;
    }
    return h;
}
