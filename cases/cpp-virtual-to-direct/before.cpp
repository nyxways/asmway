#include <stddef.h>
#include <stdint.h>

struct Op {
    virtual uint64_t apply(uint64_t h, uint64_t x) const;
};

extern "C" __declspec(dllexport) uint64_t kernel(const Op &op, const uint64_t *v, size_t n) {
    uint64_t h = 1;
    for (size_t i = 0; i < n; i++) {
        h = op.apply(h, v[i]);
    }
    return h;
}
