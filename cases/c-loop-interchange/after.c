#include <stddef.h>
#include <stdint.h>

__declspec(dllexport) void kernel(uint32_t *restrict sum, const uint32_t *restrict m, size_t rows, size_t cols) {
    for (size_t c = 0; c < cols; c++) {
        sum[c] = 0;
    }
    for (size_t r = 0; r < rows; r++) {
        for (size_t c = 0; c < cols; c++) {
            sum[c] += m[r * cols + c];
        }
    }
}
