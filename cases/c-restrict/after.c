#include <stddef.h>
#include <stdint.h>

__declspec(dllexport) void kernel(uint32_t *restrict x, uint32_t *restrict y, uint32_t *restrict z, const uint32_t *restrict a,
    const uint32_t *restrict b, const uint32_t *restrict c, size_t n) {
    for (size_t i = 0; i < n; i++) {
        x[i] = a[i] + b[i];
        y[i] = b[i] + c[i];
        z[i] = c[i] + a[i];
    }
}
