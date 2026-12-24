#include <stddef.h>
#include <stdint.h>

struct Span {
    const uint32_t *data;
    size_t size;

    const uint32_t *begin() const { return data; }
    const uint32_t *end() const { return data + size; }
};

extern "C" __declspec(dllexport) uint64_t kernel(const Span &v) {
    uint64_t h = 1;
    for (uint32_t x : v) {
        h = (h ^ x) * 0x100000001b3u;
    }
    return h;
}
