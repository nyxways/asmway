#include <stddef.h>
#include <stdint.h>

__declspec(dllexport) void kernel(uint64_t *total, const uint64_t *v, size_t n) {
    for (size_t i = 0; i < n; i++) {
        *total = ((*total << 3) | (*total >> 61)) ^ v[i];
    }
}
