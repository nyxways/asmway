#include <stddef.h>
#include <stdint.h>

__declspec(dllexport) void kernel(uint32_t *x, uint32_t *y, uint32_t *z, const uint32_t *a,
    const uint32_t *b, const uint32_t *c, size_t n) {
    for (size_t i = 0; i < n; i++) {
        x[i] = a[i] + b[i];
        y[i] = b[i] + c[i];
        z[i] = c[i] + a[i];
    }
}
