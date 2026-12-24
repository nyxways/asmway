#include <stddef.h>
#include <stdint.h>

__declspec(dllexport) void kernel(uint8_t *v, size_t n, uint8_t limit) {
    for (size_t i = 0; i < n; i++) {
        uint8_t x = v[i];
        v[i] = x > limit ? limit : x;
    }
}
