#include <stddef.h>
#include <stdint.h>

__declspec(dllexport) int kernel(const uint32_t *a, const uint32_t *b, size_t n) {
    for (size_t i = 0; i < n; i++) {
        if (a[i] != b[i]) {
            return 0;
        }
    }
    return 1;
}
