#include <stddef.h>
#include <stdint.h>

struct Particles {
    const uint32_t *x, *y, *z, *vx, *vy, *vz, *mass, *id;
};

extern "C" __declspec(dllexport) uint32_t kernel(const Particles &p, size_t n) {
    uint32_t sum = 0;
    for (size_t i = 0; i < n; i++) {
        sum += p.x[i] * p.mass[i];
    }
    return sum;
}
