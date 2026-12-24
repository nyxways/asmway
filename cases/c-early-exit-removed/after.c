#include <stddef.h>
#include <stdint.h>

__declspec(dllexport) int kernel(const uint32_t *a, const uint32_t *b, size_t n) {
    uint32_t differ = 0;
    for (size_t i = 0; i < n; i++) {
        differ |= a[i] ^ b[i];
    }
    return differ == 0;
}
