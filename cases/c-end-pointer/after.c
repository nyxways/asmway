#include <stddef.h>
#include <stdint.h>

__declspec(dllexport) uint32_t kernel(const uint32_t *v, const uint32_t *end) {
    uint32_t h = 0;
    while (v != end) {
        h = ((h << 7) | (h >> 25)) ^ *v++;
    }
    return h;
}
