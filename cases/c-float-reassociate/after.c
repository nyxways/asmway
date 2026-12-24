#include <stddef.h>
#include <stdint.h>

int _fltused = 0;

__declspec(dllexport) float kernel(const float *a, const float *b, size_t n) {
#pragma clang fp reassociate(on)
    float s = 0.0f;
    for (size_t i = 0; i < n; i++) {
        s += a[i] * b[i];
    }
    return s;
}
