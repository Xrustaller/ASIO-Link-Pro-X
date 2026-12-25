#include "CDSPResampler.h"

struct Filter {
    virtual ~Filter() = default;
    virtual int delay() const = 0;
    virtual void clear() = 0;
    virtual int process(double*, int, double*&) = 0;
    virtual bool tune(double) = 0;
};

template<int taps, int phases>
struct Lane final : Filter {
    r8b::CDSPResampler<r8b::CDSPFracInterpolator<taps, phases, 9>> src;
    Lane(double from, double to, int frames, double attenuation, bool fixed)
        : src(from, to, frames, 25.0, attenuation, r8b::fprLinearPhase, fixed) {}
    int delay() const override { return src.getInLenBeforeOutStart(); }
    void clear() override { src.clear(); }
    int process(double* data, int n, double*& out) override {
        return src.process(data, n, out);
    }
    bool tune(double rate) override {
        auto* interp = src.getInterpolator();
        if (!interp) return false;
        interp->setDstSampleRate(rate);
        return true;
    }
};

extern "C" Filter* network_new(int bits, double from, double to, int frames, bool fixed) noexcept {
    try {
        switch (bits) {
        case 16: return new Lane<18,137>(from, to, frames, 136.45, fixed);
        case 24: return new Lane<24,673>(from, to, frames, 180.0, fixed);
        case 32: return new Lane<30,2833>(from, to, frames, 206.69, fixed);
        }
    } catch (...) {}
    return nullptr;
}
extern "C" void network_delete(Filter* f) noexcept { delete f; }
extern "C" void network_clear(Filter* f) noexcept { f->clear(); }
extern "C" int network_delay(Filter* f) noexcept { return f->delay(); }
extern "C" bool network_tune(Filter* f, double rate) noexcept { return f->tune(rate); }
extern "C" int network_process(Filter* f, double* data, int n, double** out) noexcept {
    try { return f->process(data, n, *out); }
    catch (...) { return -1; }
}
