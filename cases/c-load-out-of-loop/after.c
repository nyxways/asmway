#include <stddef.h>
#include <stdint.h>

struct config {
    uint32_t count;
    uint32_t gain;
};

__declspec(dllexport) void kernel(uint32_t *out, const uint32_t *in, const struct config *cfg) {
    uint32_t count = cfg->count;
    uint32_t gain = cfg->gain;
    for (uint32_t i = 0; i < count; i++) {
        out[i] = in[i] * gain;
    }
}
