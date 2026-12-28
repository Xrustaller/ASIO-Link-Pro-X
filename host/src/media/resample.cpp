#include "CDSPResampler.h"

namespace {
constexpr int bufferLengthBits = 9; // 2^9 entries in the interpolator ring.
constexpr double transitionBandPercent = 25.0;
}

struct Filter {
    virtual ~Filter() = default;
    virtual int delay() const = 0;
    virtual void clear() = 0;
    virtual int process(double*, int, double*&) = 0;
    virtual bool tune(double) = 0;
};

template<int taps, int phases>
struct Lane final : Filter {
    r8b::CDSPResampler<r8b::CDSPFracInterpolator<taps, phases, bufferLengthBits>> resampler;
    Lane(double inputHz, double outputHz, int frames, double attenuationDb, bool fixed)
        : resampler(inputHz, outputHz, frames, transitionBandPercent, attenuationDb, r8b::fprLinearPhase, fixed) {}
    int delay() const override { return resampler.getInLenBeforeOutStart(); }
    void clear() override { resampler.clear(); }
    int process(double* data, int frames, double*& out) override {
        return resampler.process(data, frames, out);
    }
    bool tune(double rateHz) override {
        auto* interpolator = resampler.getInterpolator();
        if (!interpolator) return false;
        interpolator->setDstSampleRate(rateHz);
        return true;
    }
};

extern "C" Filter* network_new(int bits, double inputHz, double outputHz, int frames, bool fixed) noexcept {
    try {
        // Match the existing tap count, fractional phases and stop-band attenuation
        // for each PCM precision. They also determine filter startup latency.
        switch (bits) {
        case 16: return new Lane<18, 137>(inputHz, outputHz, frames, 136.45, fixed);
        case 24: return new Lane<24, 673>(inputHz, outputHz, frames, 180.0, fixed);
        case 32: return new Lane<30, 2833>(inputHz, outputHz, frames, 206.69, fixed);
        }
    } catch (...) {}
    return nullptr;
}
extern "C" void network_delete(Filter* filter) noexcept { delete filter; }
extern "C" void network_clear(Filter* filter) noexcept { filter->clear(); }
extern "C" int network_delay(Filter* filter) noexcept { return filter->delay(); }
extern "C" bool network_tune(Filter* filter, double rateHz) noexcept { return filter->tune(rateHz); }
extern "C" int network_process(Filter* filter, double* data, int frames, double** out) noexcept {
    // The returned samples may alias data or live in the filter. Rust copies them
    // before the next process call. Never propagate a C++ exception through the ABI.
    try { return filter->process(data, frames, *out); }
    catch (...) { return -1; }
}
