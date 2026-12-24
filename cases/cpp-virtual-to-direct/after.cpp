#include <stddef.h>
#include <stdint.h>

struct Op {
    virtual uint64_t apply(uint64_t h, uint64_t x) const;
};

struct Mix final : Op {
    uint64_t apply(uint64_t h, uint64_t x) const override {
        return (h ^ x) * 0x9e3779b97f4a7c15u;
    }
};

extern "C" __declspec(dllexport) uint64_t kernel(const Mix &op, const uint64_t *v, size_t n) {
    uint64_t h = 1;
    for (size_t i = 0; i < n; i++) {
        h = op.apply(h, v[i]);
    }
    return h;
}
