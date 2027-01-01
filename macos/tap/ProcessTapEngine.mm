// ProcessTapEngine.mm — Native Core Audio Process Tap DSP engine (macOS 14.2+)
//
// Captures system audio with a private Core Audio Process Tap (excluding this
// process), routes it through a private duplex aggregate device, applies RBJ
// biquad room-EQ DSP + a 10 ms dual-bank crossfade, and writes the processed
// stereo stream back to the active output device (zeroing any extra output
// channels).
//
// The tap is created with CATapMutedWhenTapped so the OS automatically
// restores unprocessed system audio if the engine stops or the process crashes.

#import <Foundation/Foundation.h>

#include <CoreAudio/AudioHardware.h>
#include <CoreAudio/AudioHardwareTapping.h>
#include <CoreAudio/CATapDescription.h>
#include <CoreAudio/CoreAudio.h>

#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <dlfcn.h>
#include <dispatch/dispatch.h>
#include <mutex>
#include <string>
#include <unistd.h>
#include <unordered_map>
#include <vector>

#include "ProcessTapEngine.h"

namespace {

constexpr int kMaxBands = 32;
constexpr int kStereoChannels = 2;
constexpr double kPi = 3.14159265358979323846;
constexpr double kDefaultSampleRate = 48000.0;

enum class FilterKind : int {
    LowShelf = 1,
    Peaking = 2,
    HighShelf = 3,
};

struct BandSpec {
    bool enabled = false;
    FilterKind kind = FilterKind::Peaking;
    double freq_hz = 1000.0;
    double gain_db = 0.0;
    double q = 1.0;
};

struct EqConfig {
    bool bypassed = false;
    double preamp_db = 0.0;
    int num_bands = 0;
    BandSpec bands[kMaxBands];
};

struct BiquadCoeffs {
    double b0 = 1.0;
    double b1 = 0.0;
    double b2 = 0.0;
    double a1 = 0.0;
    double a2 = 0.0;
    bool active = false;
};

struct BiquadState {
    double z1 = 0.0;
    double z2 = 0.0;
};

struct CompiledBank {
    double preamp_lin = 1.0;
    int num_bands = 0;
    BiquadCoeffs coeffs[kMaxBands];
};

// Exact RBJ Audio EQ Cookbook coefficients matching src/eq.rs
BiquadCoeffs compute_biquad(const BandSpec& spec, double sample_rate) {
    BiquadCoeffs out;
    if (!spec.enabled || std::abs(spec.gain_db) < 1e-4 || sample_rate <= 0.0) {
        return out;
    }
    double freq = std::clamp(spec.freq_hz, 5.0, sample_rate * 0.49);
    double q = std::max(spec.q, 0.1);
    double a = std::pow(10.0, spec.gain_db / 40.0);
    double w0 = 2.0 * kPi * freq / sample_rate;
    double cos_w0 = std::cos(w0);
    double sin_w0 = std::sin(w0);
    double alpha = sin_w0 / (2.0 * q);

    double b0 = 1.0, b1 = 0.0, b2 = 0.0, a0 = 1.0, a1 = 0.0, a2 = 0.0;
    switch (spec.kind) {
        case FilterKind::Peaking:
            b0 = 1.0 + alpha * a;
            b1 = -2.0 * cos_w0;
            b2 = 1.0 - alpha * a;
            a0 = 1.0 + alpha / a;
            a1 = -2.0 * cos_w0;
            a2 = 1.0 - alpha / a;
            break;
        case FilterKind::LowShelf: {
            double two_sqrt_a_alpha = 2.0 * std::sqrt(a) * alpha;
            b0 = a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha);
            b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0);
            b2 = a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha);
            a0 = (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha;
            a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0);
            a2 = (a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha;
            break;
        }
        case FilterKind::HighShelf: {
            double two_sqrt_a_alpha = 2.0 * std::sqrt(a) * alpha;
            b0 = a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha);
            b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0);
            b2 = a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha);
            a0 = (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha;
            a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cos_w0);
            a2 = (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha;
            break;
        }
    }

    if (std::abs(a0) < 1e-12) {
        return out;
    }
    out.b0 = b0 / a0;
    out.b1 = b1 / a0;
    out.b2 = b2 / a0;
    out.a1 = a1 / a0;
    out.a2 = a2 / a0;
    out.active = true;
    return out;
}

CompiledBank compile_bank(const EqConfig& cfg, double sample_rate) {
    CompiledBank bank;
    if (cfg.bypassed) {
        bank.preamp_lin = 1.0;
        bank.num_bands = 0;
        return bank;
    }
    bank.preamp_lin = std::pow(10.0, std::clamp(cfg.preamp_db, -30.0, 12.0) / 20.0);
    int n = std::clamp(cfg.num_bands, 0, kMaxBands);
    int active_count = 0;
    for (int i = 0; i < n; ++i) {
        BiquadCoeffs c = compute_biquad(cfg.bands[i], sample_rate);
        if (c.active) {
            bank.coeffs[active_count++] = c;
        }
    }
    bank.num_bands = active_count;
    return bank;
}

inline double flush_denormal(double v) {
    return (std::fabs(v) < 1e-24) ? 0.0 : v;
}

inline double process_bank_sample(
    const CompiledBank& bank,
    BiquadState* ch_states,
    double x
) {
    double y = x * bank.preamp_lin;
    for (int b = 0; b < bank.num_bands; ++b) {
        const BiquadCoeffs& c = bank.coeffs[b];
        BiquadState& s = ch_states[b];
        double out = c.b0 * y + s.z1;
        s.z1 = flush_denormal(c.b1 * y - c.a1 * out + s.z2);
        s.z2 = flush_denormal(c.b2 * y - c.a2 * out);
        y = out;
    }
    return y;
}

// ── Helpers ─────────────────────────────────────────────────────────────────

std::string cfstring_to_string(CFStringRef cf) {
    if (!cf) {
        return {};
    }
    CFIndex length = CFStringGetLength(cf);
    if (length <= 0) {
        return {};
    }
    CFIndex max_size = CFStringGetMaximumSizeForEncoding(length, kCFStringEncodingUTF8) + 1;
    if (max_size <= 0) {
        return {};
    }
    std::string out;
    out.resize(static_cast<size_t>(max_size));
    if (!CFStringGetCString(cf, &out[0], max_size, kCFStringEncodingUTF8)) {
        return {};
    }
    out.resize(std::strlen(out.c_str()));
    return out;
}

void copy_cstr_fixed(char* dst, size_t dst_size, const std::string& src) {
    if (!dst || dst_size == 0) {
        return;
    }
    size_t n = std::min(src.size(), dst_size - 1);
    if (n > 0) {
        std::memcpy(dst, src.data(), n);
    }
    dst[n] = '\0';
}

NSString* ns_key(const char* c) {
    return [NSString stringWithUTF8String:c];
}

std::string osstatus_error(const char* what, OSStatus st) {
    char buf[192];
    std::snprintf(buf, sizeof(buf), "%s failed (OSStatus %d)", what, static_cast<int>(st));
    return std::string(buf);
}

AudioObjectID query_default_output_device() {
    AudioObjectPropertyAddress addr = {
        kAudioHardwarePropertyDefaultOutputDevice,
        kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyElementMain,
    };
    AudioObjectID dev = kAudioObjectUnknown;
    UInt32 size = sizeof(dev);
    OSStatus st = AudioObjectGetPropertyData(
        kAudioObjectSystemObject, &addr, 0, nullptr, &size, &dev);
    if (st != noErr) {
        return kAudioObjectUnknown;
    }
    return dev;
}

std::string query_device_string_property(AudioObjectID dev, AudioObjectPropertySelector selector) {
    if (dev == kAudioObjectUnknown) {
        return {};
    }
    AudioObjectPropertyAddress addr = {
        selector,
        kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyElementMain,
    };
    CFStringRef cf = nullptr;
    UInt32 size = sizeof(cf);
    OSStatus st = AudioObjectGetPropertyData(dev, &addr, 0, nullptr, &size, &cf);
    if (st != noErr || cf == nullptr) {
        return {};
    }
    std::string out = cfstring_to_string(cf);
    CFRelease(cf);
    return out;
}

double query_device_nominal_sample_rate(AudioObjectID dev) {
    if (dev == kAudioObjectUnknown) {
        return 0.0;
    }
    AudioObjectPropertyAddress addr = {
        kAudioDevicePropertyNominalSampleRate,
        kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyElementMain,
    };
    Float64 sr = 0.0;
    UInt32 size = sizeof(sr);
    OSStatus st = AudioObjectGetPropertyData(dev, &addr, 0, nullptr, &size, &sr);
    if (st != noErr || sr <= 0.0) {
        return 0.0;
    }
    return sr;
}

UInt32 query_device_channel_count(AudioObjectID dev, AudioObjectPropertyScope scope) {
    if (dev == kAudioObjectUnknown) {
        return 0;
    }
    AudioObjectPropertyAddress addr = {
        kAudioDevicePropertyStreamConfiguration,
        scope,
        kAudioObjectPropertyElementMain,
    };
    UInt32 size = 0;
    if (AudioObjectGetPropertyDataSize(dev, &addr, 0, nullptr, &size) != noErr ||
        size == 0) {
        return 0;
    }
    std::vector<uint8_t> storage(size);
    if (AudioObjectGetPropertyData(dev, &addr, 0, nullptr, &size, storage.data()) != noErr) {
        return 0;
    }
    auto* abl = reinterpret_cast<const AudioBufferList*>(storage.data());
    UInt32 total = 0;
    for (UInt32 b = 0; b < abl->mNumberBuffers; ++b) {
        total += abl->mBuffers[b].mNumberChannels;
    }
    return total;
}

std::vector<AudioObjectID> query_audio_devices() {
    std::vector<AudioObjectID> devices;
    AudioObjectPropertyAddress addr = {
        kAudioHardwarePropertyDevices,
        kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyElementMain,
    };
    UInt32 size = 0;
    if (AudioObjectGetPropertyDataSize(kAudioObjectSystemObject, &addr, 0, nullptr, &size) != noErr ||
        size == 0) {
        return devices;
    }
    UInt32 count = size / sizeof(AudioObjectID);
    devices.resize(count);
    if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &addr, 0, nullptr, &size,
                                   devices.data()) != noErr) {
        devices.clear();
        return devices;
    }
    devices.resize(size / sizeof(AudioObjectID));
    return devices;
}

AudioObjectID query_output_device_by_uid(const std::string& uid) {
    if (uid.empty()) {
        return kAudioObjectUnknown;
    }
    for (AudioObjectID dev : query_audio_devices()) {
        if (query_device_string_property(dev, kAudioDevicePropertyDeviceUID) == uid) {
            return dev;
        }
    }
    return kAudioObjectUnknown;
}

// Returns 0 = granted, 1 = denied, 2 = unknown/unavailable.
int preflight_audio_capture_tcc() {
    using PreflightFn = int (*)(CFStringRef, CFDictionaryRef);
    static std::once_flag once;
    static PreflightFn preflight = nullptr;
    std::call_once(once, []() {
        void* handle = dlopen(
            "/System/Library/PrivateFrameworks/TCC.framework/TCC", RTLD_LAZY | RTLD_LOCAL);
        if (!handle) {
            return;
        }
        preflight = reinterpret_cast<PreflightFn>(dlsym(handle, "TCCAccessPreflight"));
    });
    if (!preflight) {
        return 2;
    }
    return preflight(CFSTR("kTCCServiceAudioCapture"), nullptr);
}

// ── Real-time audio buffer helpers ──────────────────────────────────────────

UInt32 audio_buffer_frames(const AudioBufferList* abl) {
    if (!abl) {
        return 0;
    }
    UInt32 max_frames = 0;
    for (UInt32 b = 0; b < abl->mNumberBuffers; ++b) {
        UInt32 ch = abl->mBuffers[b].mNumberChannels;
        if (ch == 0) {
            continue;
        }
        UInt32 bytes = abl->mBuffers[b].mDataByteSize;
        UInt32 frames = bytes / (static_cast<UInt32>(sizeof(Float32)) * ch);
        if (frames > max_frames) {
            max_frames = frames;
        }
    }
    return max_frames;
}

UInt32 audio_buffer_channel_count(const AudioBufferList* abl) {
    if (!abl) {
        return 0;
    }
    UInt32 total = 0;
    for (UInt32 b = 0; b < abl->mNumberBuffers; ++b) {
        total += abl->mBuffers[b].mNumberChannels;
    }
    return total;
}

// In a duplex aggregate device CoreAudio places the main subdevice's physical
// input channels FIRST in inInputData and appends the Process Tap channels
// LAST. Reading channels 0/1 would capture silent physical inputs (e.g. an
// Audient iD14 with 12 inputs) instead of the tap's stereo mix.
void compute_tap_channel_indices(
    UInt32 total_in_ch,
    int tap_channels,
    UInt32& left_ch,
    UInt32& right_ch
) {
    UInt32 tap_ch = static_cast<UInt32>(std::clamp(tap_channels, 1, kStereoChannels));
    if (total_in_ch == 0) {
        left_ch = 0;
        right_ch = 0;
        return;
    }
    if (total_in_ch >= tap_ch) {
        UInt32 tap_start = total_in_ch - tap_ch;
        left_ch = tap_start;
        right_ch = (tap_ch >= 2) ? (tap_start + 1) : tap_start;
    } else {
        // Fewer channels than the tap format reports; fall back to channel 0
        // (or 0/1 when two channels are available).
        left_ch = 0;
        right_ch = (total_in_ch >= 2) ? 1 : 0;
    }
}

// Reads global channel `gch` at frame `frame` from either interleaved
// (one buffer with N channels) or non-interleaved (N buffers) Float32 data.
bool read_input_channel(
    const AudioBufferList* abl,
    UInt32 frame,
    UInt32 gch,
    Float32& out_value
) {
    if (!abl) {
        return false;
    }
    UInt32 ch_base = 0;
    for (UInt32 b = 0; b < abl->mNumberBuffers; ++b) {
        const AudioBuffer& buf = abl->mBuffers[b];
        UInt32 ch = buf.mNumberChannels;
        if (ch == 0) {
            continue;
        }
        if (gch < ch_base + ch) {
            const Float32* data = static_cast<const Float32*>(buf.mData);
            if (!data) {
                return false;
            }
            size_t frames = static_cast<size_t>(buf.mDataByteSize) /
                            (sizeof(Float32) * static_cast<size_t>(ch));
            if (static_cast<size_t>(frame) >= frames) {
                return false;
            }
            out_value = data[static_cast<size_t>(frame) * ch + (gch - ch_base)];
            return true;
        }
        ch_base += ch;
    }
    return false;
}

void read_input_frame(
    const AudioBufferList* abl,
    UInt32 frame,
    UInt32 total_in_ch,
    int tap_channels,
    Float32& out_l,
    Float32& out_r
) {
    out_l = 0.0f;
    out_r = 0.0f;
    if (!abl || total_in_ch == 0) {
        return;
    }
    UInt32 left_ch = 0;
    UInt32 right_ch = 0;
    compute_tap_channel_indices(total_in_ch, tap_channels, left_ch, right_ch);
    bool has_l = read_input_channel(abl, frame, left_ch, out_l);
    bool has_r = read_input_channel(abl, frame, right_ch, out_r);
    if (!has_l) {
        out_l = 0.0f;
    }
    if (!has_r) {
        out_r = has_l ? out_l : 0.0f;
    }
}

// Writes stereo L/R into global output channels 0/1 and zeros channels >= 2.
// Handles interleaved (one buffer with N channels) and non-interleaved buffers.
void write_output_frame(
    AudioBufferList* abl,
    UInt32 frame,
    Float32 l,
    Float32 r
) {
    if (!abl) {
        return;
    }
    UInt32 gch_base = 0;
    for (UInt32 b = 0; b < abl->mNumberBuffers; ++b) {
        AudioBuffer& buf = abl->mBuffers[b];
        UInt32 ch = buf.mNumberChannels;
        if (ch == 0) {
            continue;
        }
        Float32* data = static_cast<Float32*>(buf.mData);
        if (!data) {
            gch_base += ch;
            continue;
        }
        Float32* frame_ptr = data + static_cast<size_t>(frame) * ch;
        for (UInt32 c = 0; c < ch; ++c) {
            UInt32 gch = gch_base + c;
            if (gch == 0) {
                frame_ptr[c] = l;
            } else if (gch == 1) {
                frame_ptr[c] = r;
            } else {
                frame_ptr[c] = 0.0f;
            }
        }
        gch_base += ch;
    }
}

// ── Engine ──────────────────────────────────────────────────────────────────

struct ProcessTapEngine {
    // Serializes public control operations (which may drain the listener queue
    // outside the lifecycle mutex). Never touched by the audio thread.
    std::mutex api_mutex;

    // Serializes start/stop/rebuild/state. Never held on the audio thread.
    std::mutex lifecycle_mutex;

    // Lock-free double-buffered EQ bank handoff (control -> audio thread)
    CompiledBank slots[2];
    std::atomic<int> published_slot{0};
    std::atomic<uint64_t> published_gen{0};
    std::atomic<double> atomic_sample_rate{kDefaultSampleRate};

    // Persistent EQ config (guarded by lifecycle_mutex)
    EqConfig eq_config;

    // Engine state guarded by lifecycle_mutex
    std::atomic<bool> running{false};
    bool shutting_down = false;
    std::string last_error;
    std::string device_name;

    AudioObjectID tap_id = kAudioObjectUnknown;
    AudioObjectID agg_id = kAudioObjectUnknown;
    AudioObjectID output_device_id = kAudioObjectUnknown;
    double output_nominal_sample_rate = 0.0;
    AudioDeviceIOProcID io_proc_id = nullptr;
    // Empty = follow the system default output device; otherwise pin to this UID.
    std::string target_device_uid;
    // Number of tap channels (1..2) queried from kAudioTapPropertyFormat.
    int tap_channels = kStereoChannels;

    // Property listeners
    dispatch_queue_t listener_queue = nullptr;
    std::atomic<bool> listener_enabled{false};
    AudioObjectPropertyListenerBlock system_default_listener = nil;
    AudioObjectPropertyListenerBlock output_rate_listener = nil;
    AudioObjectPropertyListenerBlock agg_rate_listener = nil;
    AudioObjectID listener_output_device_id = kAudioObjectUnknown;
    AudioObjectID listener_agg_id = kAudioObjectUnknown;
    bool system_listener_active = false;
    bool output_listener_active = false;
    bool agg_listener_active = false;

    // Audio-thread-only DSP state (reset while the IOProc is stopped)
    uint64_t active_gen = 0;
    CompiledBank cur_bank;
    CompiledBank prev_bank;
    BiquadState cur_states[kStereoChannels][kMaxBands]{};
    BiquadState prev_states[kStereoChannels][kMaxBands]{};
    int xfade_remaining = 0;
    int xfade_total = 0;

    // Lock-free telemetry
    std::atomic<uint64_t> frames_processed{0};
    std::atomic<uint64_t> callbacks_count{0};
    std::atomic<float> peak_in{0.0f};
    std::atomic<float> peak_out{0.0f};

    ProcessTapEngine() {
        listener_queue = dispatch_queue_create(
            "com.silentdot.silent-room-eq.processtap.listeners",
            DISPATCH_QUEUE_SERIAL
        );
    }

    ~ProcessTapEngine() {
        shutdown();
    }

    // ── DSP bank publishing ─────────────────────────────────────────────────

    void publish_eq_locked() {
        double sr = atomic_sample_rate.load(std::memory_order_acquire);
        if (sr <= 0.0) {
            sr = kDefaultSampleRate;
        }
        int next_slot = 1 - published_slot.load(std::memory_order_relaxed);
        slots[next_slot] = compile_bank(eq_config, sr);
        published_slot.store(next_slot, std::memory_order_release);
        published_gen.fetch_add(1, std::memory_order_acq_rel);
    }

    void reset_dsp_state_locked() {
        int slot = published_slot.load(std::memory_order_acquire);
        cur_bank = slots[slot];
        prev_bank = cur_bank;
        active_gen = published_gen.load(std::memory_order_acquire);
        std::memset(cur_states, 0, sizeof(cur_states));
        std::memset(prev_states, 0, sizeof(prev_states));
        xfade_remaining = 0;
        xfade_total = 0;
    }

    // ── Property listeners ──────────────────────────────────────────────────

    void drain_listener_queue() {
        if (!listener_queue) {
            return;
        }
        dispatch_sync(listener_queue, ^{
            // Barrier: wait for any queued property notifications to finish.
        });
    }

    void detach_listeners() {
        AudioObjectPropertyAddress rate_addr = {
            kAudioDevicePropertyNominalSampleRate,
            kAudioObjectPropertyScopeGlobal,
            kAudioObjectPropertyElementMain,
        };
        AudioObjectPropertyAddress default_out_addr = {
            kAudioHardwarePropertyDefaultOutputDevice,
            kAudioObjectPropertyScopeGlobal,
            kAudioObjectPropertyElementMain,
        };

        if (listener_queue) {
            if (system_listener_active) {
                AudioObjectRemovePropertyListenerBlock(
                    kAudioObjectSystemObject, &default_out_addr, listener_queue,
                    system_default_listener);
                system_listener_active = false;
            }
            if (output_listener_active) {
                AudioObjectRemovePropertyListenerBlock(
                    listener_output_device_id, &rate_addr, listener_queue,
                    output_rate_listener);
                output_listener_active = false;
            }
            if (agg_listener_active) {
                AudioObjectRemovePropertyListenerBlock(
                    listener_agg_id, &rate_addr, listener_queue, agg_rate_listener);
                agg_listener_active = false;
            }
        }

        system_default_listener = nil;
        output_rate_listener = nil;
        agg_rate_listener = nil;
        listener_output_device_id = kAudioObjectUnknown;
        listener_agg_id = kAudioObjectUnknown;
    }

    void attach_listeners() {
        if (!listener_queue) {
            return;
        }

        ProcessTapEngine* self = this;

        if (!system_listener_active) {
            system_default_listener =
                ^(UInt32 in_number_addresses, const AudioObjectPropertyAddress* in_addresses) {
                    (void)in_number_addresses;
                    (void)in_addresses;
                    self->on_property_listener();
                };
            AudioObjectPropertyAddress addr = {
                kAudioHardwarePropertyDefaultOutputDevice,
                kAudioObjectPropertyScopeGlobal,
                kAudioObjectPropertyElementMain,
            };
            OSStatus st = AudioObjectAddPropertyListenerBlock(
                kAudioObjectSystemObject, &addr, listener_queue, system_default_listener);
            system_listener_active = (st == noErr);
        }

        if (output_device_id != kAudioObjectUnknown && !output_listener_active) {
            output_rate_listener =
                ^(UInt32 in_number_addresses, const AudioObjectPropertyAddress* in_addresses) {
                    (void)in_number_addresses;
                    (void)in_addresses;
                    self->on_property_listener();
                };
            AudioObjectPropertyAddress addr = {
                kAudioDevicePropertyNominalSampleRate,
                kAudioObjectPropertyScopeGlobal,
                kAudioObjectPropertyElementMain,
            };
            OSStatus st = AudioObjectAddPropertyListenerBlock(
                output_device_id, &addr, listener_queue, output_rate_listener);
            if (st == noErr) {
                output_listener_active = true;
                listener_output_device_id = output_device_id;
            } else {
                output_rate_listener = nil;
            }
        }

        if (agg_id != kAudioObjectUnknown && !agg_listener_active) {
            agg_rate_listener =
                ^(UInt32 in_number_addresses, const AudioObjectPropertyAddress* in_addresses) {
                    (void)in_number_addresses;
                    (void)in_addresses;
                    self->on_property_listener();
                };
            AudioObjectPropertyAddress addr = {
                kAudioDevicePropertyNominalSampleRate,
                kAudioObjectPropertyScopeGlobal,
                kAudioObjectPropertyElementMain,
            };
            OSStatus st = AudioObjectAddPropertyListenerBlock(
                agg_id, &addr, listener_queue, agg_rate_listener);
            if (st == noErr) {
                agg_listener_active = true;
                listener_agg_id = agg_id;
            } else {
                agg_rate_listener = nil;
            }
        }
    }

    // Called by HAL listener blocks on listener_queue. Defers the actual
    // rebuild to another block on the same serial queue so Core Audio calls
    // are not made re-entrantly inside a property notification.
    void on_property_listener() {
        if (!listener_enabled.load(std::memory_order_acquire) || !listener_queue) {
            return;
        }
        ProcessTapEngine* self = this;
        dispatch_async(listener_queue, ^{
            self->handle_property_change();
        });
    }

    void handle_property_change() {
        if (!listener_enabled.load(std::memory_order_acquire)) {
            return;
        }
        std::lock_guard<std::mutex> lock(lifecycle_mutex);
        if (!listener_enabled.load(std::memory_order_acquire) || shutting_down ||
            !running.load(std::memory_order_acquire)) {
            return;
        }

        AudioObjectID current_out = !target_device_uid.empty()
            ? query_output_device_by_uid(target_device_uid)
            : query_default_output_device();
        double active_sr = atomic_sample_rate.load(std::memory_order_acquire);
        bool changed = false;

        if (current_out == kAudioObjectUnknown || current_out != output_device_id) {
            changed = true;
        } else {
            double output_sr = query_device_nominal_sample_rate(current_out);
            if (output_sr > 0.0 && output_nominal_sample_rate > 0.0 &&
                std::abs(output_sr - output_nominal_sample_rate) > 0.5) {
                changed = true;
            }
            double aggregate_sr = query_device_nominal_sample_rate(agg_id);
            if (aggregate_sr > 0.0 && std::abs(aggregate_sr - active_sr) > 0.5) {
                changed = true;
            }
        }

        if (!changed) {
            return;
        }

        std::string err;
        if (!rebuild_locked(err)) {
            // last_error is set by rebuild_locked; engine stays stopped and the
            // caller can retry via sreq_tap_start().
        }
    }

    // ── Tap / aggregate creation & teardown ────────────────────────────────

    void teardown_device_locked() {
        // Teardown order: Stop -> DestroyIOProcID -> DestroyAggregateDevice ->
        // DestroyProcessTap.
        if (agg_id != kAudioObjectUnknown) {
            if (io_proc_id != nullptr) {
                AudioDeviceStop(agg_id, io_proc_id);
                AudioDeviceDestroyIOProcID(agg_id, io_proc_id);
                io_proc_id = nullptr;
            }
            AudioHardwareDestroyAggregateDevice(agg_id);
            agg_id = kAudioObjectUnknown;
        }
        if (tap_id != kAudioObjectUnknown) {
            if (@available(macOS 14.2, *)) {
                AudioHardwareDestroyProcessTap(tap_id);
            }
            tap_id = kAudioObjectUnknown;
        }
        tap_channels = kStereoChannels;
    }

    int query_tap_channel_count(AudioObjectID tap) {
        AudioObjectPropertyAddress addr = {
            kAudioTapPropertyFormat,
            kAudioObjectPropertyScopeGlobal,
            kAudioObjectPropertyElementMain,
        };
        AudioStreamBasicDescription asbd{};
        UInt32 size = sizeof(asbd);
        OSStatus st = AudioObjectGetPropertyData(tap, &addr, 0, nullptr, &size, &asbd);
        if (st == noErr && asbd.mChannelsPerFrame > 0) {
            return static_cast<int>(
                std::clamp<UInt32>(asbd.mChannelsPerFrame, 1, kStereoChannels));
        }
        return kStereoChannels;
    }

    bool create_tap_and_aggregate_locked(std::string& err) {
        if (@available(macOS 14.2, *)) {
            // Safety net: when TCC AudioCapture is explicitly denied, CoreAudio
            // still returns noErr but silently mutes all system audio and feeds
            // zeros. Refuse to create a muting tap in that case.
            int tcc_state = preflight_audio_capture_tcc();
            if (tcc_state == 1) {
                err = "Systemaudio-Aufnahme wurde in macOS verweigert. Bitte unter "
                      "Systemeinstellungen → Datenschutz & Sicherheit → Bildschirm- & "
                      "Systemaudioaufnahme erlauben.";
                return false;
            }

            AudioObjectID out_dev = kAudioObjectUnknown;
            if (!target_device_uid.empty()) {
                out_dev = query_output_device_by_uid(target_device_uid);
                if (out_dev == kAudioObjectUnknown) {
                    err = "Output device not found: " + target_device_uid;
                    return false;
                }
                if (query_device_channel_count(out_dev, kAudioObjectPropertyScopeOutput) == 0) {
                    err = "Output device has no output channels: " + target_device_uid;
                    return false;
                }
            } else {
                out_dev = query_default_output_device();
                if (out_dev == kAudioObjectUnknown) {
                    err = "No default output device available";
                    return false;
                }
            }

            std::string output_uid =
                query_device_string_property(out_dev, kAudioDevicePropertyDeviceUID);
            if (output_uid.empty()) {
                err = "Failed to query output device UID";
                return false;
            }
            std::string output_name =
                query_device_string_property(out_dev, kAudioDevicePropertyDeviceNameCFString);

            AudioObjectID self_proc_id = kAudioObjectUnknown;
            {
                AudioObjectPropertyAddress pid_addr = {
                    kAudioHardwarePropertyTranslatePIDToProcessObject,
                    kAudioObjectPropertyScopeGlobal,
                    kAudioObjectPropertyElementMain,
                };
                pid_t pid = getpid();
                UInt32 pid_size = sizeof(self_proc_id);
                OSStatus pid_st = AudioObjectGetPropertyData(
                    kAudioObjectSystemObject, &pid_addr, sizeof(pid), &pid,
                    &pid_size, &self_proc_id);
                if (pid_st != noErr) {
                    self_proc_id = kAudioObjectUnknown;
                }
            }

            bool ok = false;
            @autoreleasepool {
                NSArray<NSNumber*>* excluded = (self_proc_id != kAudioObjectUnknown)
                    ? @[ @(self_proc_id) ]
                    : @[];
                CATapDescription* desc =
                    [[CATapDescription alloc] initStereoGlobalTapButExcludeProcesses:excluded];
                if (!desc) {
                    err = "Failed to create CATapDescription";
                } else {
                    NSUUID* tap_uuid = [NSUUID UUID];
                    desc.UUID = tap_uuid;
                    desc.name = @"Silent Room EQ Tap";
                    desc.privateTap = YES;
                    desc.muteBehavior = CATapMutedWhenTapped;

                    AudioObjectID new_tap = kAudioObjectUnknown;
                    OSStatus tap_st = AudioHardwareCreateProcessTap(desc, &new_tap);
                    if (tap_st != noErr || new_tap == kAudioObjectUnknown) {
                        err = osstatus_error("AudioHardwareCreateProcessTap", tap_st);
                    } else {
                        tap_id = new_tap;
                        tap_channels = query_tap_channel_count(tap_id);

                        NSString* output_uid_ns =
                            [NSString stringWithUTF8String:output_uid.c_str()];
                        NSString* tap_uuid_str = [tap_uuid UUIDString];
                        NSString* agg_uid_str = [NSString stringWithFormat:
                            @"com.silentdot.silent-room-eq.agg.%@",
                            [[NSUUID UUID] UUIDString]];

                        if (!output_uid_ns || !tap_uuid_str || !agg_uid_str) {
                            err = "Failed to encode aggregate device identifiers";
                        } else {
                            NSDictionary* sub_device = @{
                                ns_key(kAudioSubDeviceUIDKey) : output_uid_ns,
                            };
                            NSDictionary* sub_tap = @{
                                ns_key(kAudioSubTapUIDKey) : tap_uuid_str,
                                ns_key(kAudioSubTapDriftCompensationKey) : @1,
                            };
                            NSDictionary* agg_desc = @{
                                ns_key(kAudioAggregateDeviceUIDKey) : agg_uid_str,
                                ns_key(kAudioAggregateDeviceNameKey) : @"Silent Room EQ Engine",
                                ns_key(kAudioAggregateDeviceMainSubDeviceKey) : output_uid_ns,
                                ns_key(kAudioAggregateDeviceSubDeviceListKey) : @[ sub_device ],
                                ns_key(kAudioAggregateDeviceTapListKey) : @[ sub_tap ],
                                ns_key(kAudioAggregateDeviceIsPrivateKey) : @1,
                                ns_key(kAudioAggregateDeviceTapAutoStartKey) : @1,
                            };

                            AudioObjectID new_agg = kAudioObjectUnknown;
                            OSStatus agg_st = AudioHardwareCreateAggregateDevice(
                                (__bridge CFDictionaryRef)agg_desc, &new_agg);
                            if (agg_st != noErr || new_agg == kAudioObjectUnknown) {
                                err = osstatus_error(
                                    "AudioHardwareCreateAggregateDevice", agg_st);
                            } else {
                                agg_id = new_agg;
                                output_device_id = out_dev;
                                device_name = output_name;
                                ok = true;
                            }
                        }
                    }
                }
            }

            if (!ok) {
                teardown_device_locked();
                return false;
            }

            double output_sr = query_device_nominal_sample_rate(output_device_id);
            double sr = query_device_nominal_sample_rate(agg_id);
            if (sr <= 0.0) {
                sr = output_sr;
            }
            if (sr <= 0.0) {
                sr = kDefaultSampleRate;
            }
            if (output_sr <= 0.0) {
                output_sr = sr;
            }
            output_nominal_sample_rate = output_sr;
            atomic_sample_rate.store(sr, std::memory_order_release);
            return true;
        }

        err = "Core Audio Process Taps require macOS 14.2 or newer";
        return false;
    }

    // ── Start / stop / rebuild ──────────────────────────────────────────────

    void reset_telemetry() {
        frames_processed.store(0, std::memory_order_relaxed);
        callbacks_count.store(0, std::memory_order_relaxed);
        peak_in.store(0.0f, std::memory_order_relaxed);
        peak_out.store(0.0f, std::memory_order_relaxed);
    }

    bool rebuild_locked(std::string& err) {
        listener_enabled.store(false, std::memory_order_release);
        detach_listeners();
        teardown_device_locked();
        running.store(false, std::memory_order_release);
        tap_channels = kStereoChannels;
        reset_telemetry();

        if (shutting_down) {
            err = "Process Tap engine is shutting down";
            last_error = err;
            return false;
        }

        if (!create_tap_and_aggregate_locked(err)) {
            last_error = err;
            return false;
        }

        // Recompile the active EQ bank for the exact aggregate sample rate.
        publish_eq_locked();
        reset_dsp_state_locked();

        OSStatus st = AudioDeviceCreateIOProcID(
            agg_id, &ProcessTapEngine::io_proc, this, &io_proc_id);
        if (st != noErr) {
            err = osstatus_error("AudioDeviceCreateIOProcID", st);
            last_error = err;
            teardown_device_locked();
            return false;
        }

        st = AudioDeviceStart(agg_id, io_proc_id);
        if (st != noErr) {
            err = osstatus_error("AudioDeviceStart", st);
            last_error = err;
            teardown_device_locked();
            return false;
        }

        running.store(true, std::memory_order_release);
        attach_listeners();
        listener_enabled.store(true, std::memory_order_release);
        last_error.clear();
        return true;
    }

    bool start(std::string& err) {
        return start_on_device(nullptr, err);
    }

    bool start_on_device(const char* device_uid, std::string& err) {
        std::lock_guard<std::mutex> api_lock(api_mutex);
        std::string requested =
            (device_uid && device_uid[0] != '\0') ? std::string(device_uid) : std::string();
        bool was_running = false;
        {
            std::lock_guard<std::mutex> lock(lifecycle_mutex);
            if (shutting_down) {
                err = "Process Tap engine is shutting down";
                return false;
            }
            was_running = running.load(std::memory_order_acquire);
            if (was_running && requested == target_device_uid) {
                return true;
            }
            target_device_uid = requested;
        }
        if (was_running) {
            stop_locked_api();
        }
        std::lock_guard<std::mutex> lock(lifecycle_mutex);
        if (shutting_down) {
            err = "Process Tap engine is shutting down";
            return false;
        }
        return rebuild_locked(err);
    }

    void stop() {
        std::lock_guard<std::mutex> api_lock(api_mutex);
        stop_locked_api();
    }

    void stop_locked_api() {
        {
            std::lock_guard<std::mutex> lock(lifecycle_mutex);
            listener_enabled.store(false, std::memory_order_release);
            running.store(false, std::memory_order_release);
        }
        drain_listener_queue();
        detach_listeners();
        drain_listener_queue();
        {
            std::lock_guard<std::mutex> lock(lifecycle_mutex);
            teardown_device_locked();
        }
    }

    void shutdown_locked_api() {
        {
            std::lock_guard<std::mutex> lock(lifecycle_mutex);
            shutting_down = true;
            listener_enabled.store(false, std::memory_order_release);
            running.store(false, std::memory_order_release);
        }
        drain_listener_queue();
        detach_listeners();
        drain_listener_queue();
        {
            std::lock_guard<std::mutex> lock(lifecycle_mutex);
            teardown_device_locked();
        }
    }

    void shutdown() {
        std::lock_guard<std::mutex> api_lock(api_mutex);
        shutdown_locked_api();
    }

    void set_eq(const EqConfig& cfg) {
        std::lock_guard<std::mutex> api_lock(api_mutex);
        std::lock_guard<std::mutex> lock(lifecycle_mutex);
        eq_config = cfg;
        publish_eq_locked();
    }

    std::string last_error_copy() {
        std::lock_guard<std::mutex> api_lock(api_mutex);
        std::lock_guard<std::mutex> lock(lifecycle_mutex);
        return last_error;
    }

    void fill_status(SreqTapStatus* out) {
        std::lock_guard<std::mutex> api_lock(api_mutex);
        std::lock_guard<std::mutex> lock(lifecycle_mutex);
        out->supported = 1;
        out->running = running.load(std::memory_order_acquire) ? 1 : 0;
        out->sample_rate = atomic_sample_rate.load(std::memory_order_acquire);
        out->frames_processed = frames_processed.load(std::memory_order_relaxed);
        out->peak_in = peak_in.load(std::memory_order_relaxed);
        out->peak_out = peak_out.load(std::memory_order_relaxed);
        copy_cstr_fixed(out->device_name, sizeof(out->device_name), device_name);
        copy_cstr_fixed(out->last_error, sizeof(out->last_error), last_error);
    }

    // ── Real-time duplex processing (shared by IOProc and test harness) ────

    static void process_audio_block(
        ProcessTapEngine* engine,
        const AudioBufferList* in_input_data,
        AudioBufferList* out_output_data,
        UInt32 frames
    ) {
        if (!engine || !out_output_data || frames == 0) {
            return;
        }

        // Lock-free EQ bank handoff with 10 ms dual-bank smooth crossfade.
        uint64_t gen = engine->published_gen.load(std::memory_order_acquire);
        if (gen != engine->active_gen) {
            engine->active_gen = gen;
            int slot = engine->published_slot.load(std::memory_order_acquire);
            engine->prev_bank = engine->cur_bank;
            std::memcpy(engine->prev_states, engine->cur_states, sizeof(engine->cur_states));
            engine->cur_bank = engine->slots[slot];
            std::memset(engine->cur_states, 0, sizeof(engine->cur_states));
            double sr = engine->atomic_sample_rate.load(std::memory_order_acquire);
            if (sr <= 0.0) {
                sr = kDefaultSampleRate;
            }
            int xfade = std::max(64, static_cast<int>(sr * 0.010));
            engine->xfade_total = xfade;
            engine->xfade_remaining = xfade;
        }

        const UInt32 total_in_ch = audio_buffer_channel_count(in_input_data);
        const int tap_channels = engine->tap_channels;
        const int start_xfade = engine->xfade_remaining;
        const int xfade_total = engine->xfade_total;
        int xf = start_xfade;
        float block_peak_in = 0.0f;
        float block_peak_out = 0.0f;

        for (UInt32 frame = 0; frame < frames; ++frame) {
            Float32 in_l = 0.0f;
            Float32 in_r = 0.0f;
            read_input_frame(
                in_input_data, frame, total_in_ch, tap_channels, in_l, in_r);

            float abs_l = std::fabs(in_l);
            float abs_r = std::fabs(in_r);
            if (abs_l > block_peak_in) block_peak_in = abs_l;
            if (abs_r > block_peak_in) block_peak_in = abs_r;

            double xl = static_cast<double>(in_l);
            double xr = static_cast<double>(in_r);

            double yl = process_bank_sample(
                engine->cur_bank, engine->cur_states[0], xl);
            double yr = process_bank_sample(
                engine->cur_bank, engine->cur_states[1], xr);

            if (xf > 0 && xfade_total > 0) {
                double yl_old = process_bank_sample(
                    engine->prev_bank, engine->prev_states[0], xl);
                double yr_old = process_bank_sample(
                    engine->prev_bank, engine->prev_states[1], xr);
                double t = static_cast<double>(xfade_total - xf + 1) /
                           static_cast<double>(xfade_total);
                yl = yl_old * (1.0 - t) + yl * t;
                yr = yr_old * (1.0 - t) + yr * t;
                --xf;
            }

            float out_l = static_cast<float>(yl);
            float out_r = static_cast<float>(yr);

            float abs_out_l = std::fabs(out_l);
            float abs_out_r = std::fabs(out_r);
            if (abs_out_l > block_peak_out) block_peak_out = abs_out_l;
            if (abs_out_r > block_peak_out) block_peak_out = abs_out_r;

            write_output_frame(out_output_data, frame, out_l, out_r);
        }

        engine->xfade_remaining = xf;

        // Decaying peak envelope (~120 ms time constant) so a brief tone is
        // not immediately overwritten with 0 by the next silent block.
        double sr = engine->atomic_sample_rate.load(std::memory_order_acquire);
        if (sr <= 0.0) {
            sr = kDefaultSampleRate;
        }
        const float decay = static_cast<float>(
            std::exp(-static_cast<double>(frames) / (sr * 0.12)));
        auto update_peak = [&](std::atomic<float>& slot, float block_peak) {
            float prev = slot.load(std::memory_order_relaxed);
            float next = std::max(block_peak, prev * decay);
            if (next < 1e-6f) {
                next = 0.0f;
            }
            slot.store(next, std::memory_order_relaxed);
        };
        update_peak(engine->peak_in, block_peak_in);
        update_peak(engine->peak_out, block_peak_out);

        engine->frames_processed.fetch_add(frames, std::memory_order_relaxed);
        engine->callbacks_count.fetch_add(1, std::memory_order_relaxed);
    }

    static OSStatus io_proc(
        AudioObjectID in_device,
        const AudioTimeStamp* in_now,
        const AudioBufferList* in_input_data,
        const AudioTimeStamp* in_input_time,
        AudioBufferList* out_output_data,
        const AudioTimeStamp* in_output_time,
        void* in_client_data
    ) {
        (void)in_device;
        (void)in_now;
        (void)in_input_time;
        (void)in_output_time;

        if (!in_client_data || !out_output_data) {
            return noErr;
        }
        auto* engine = static_cast<ProcessTapEngine*>(in_client_data);

        UInt32 frames = audio_buffer_frames(out_output_data);
        if (frames == 0) {
            frames = audio_buffer_frames(in_input_data);
        }
        if (frames == 0) {
            return noErr;
        }
        process_audio_block(engine, in_input_data, out_output_data, frames);
        return noErr;
    }
};

// ── Global live-engine registry (atexit fail-safe cleanup) ──────────────────

std::mutex g_registry_mutex;
std::vector<ProcessTapEngine*> g_live_engines;
std::once_flag g_atexit_once;

void cleanup_live_engines_at_exit() {
    std::vector<ProcessTapEngine*> copy;
    {
        std::lock_guard<std::mutex> lock(g_registry_mutex);
        copy = g_live_engines;
    }
    for (ProcessTapEngine* engine : copy) {
        if (engine) {
            engine->shutdown();
        }
    }
}

void register_live_engine(ProcessTapEngine* engine) {
    std::call_once(g_atexit_once, []() {
        std::atexit(cleanup_live_engines_at_exit);
    });
    std::lock_guard<std::mutex> lock(g_registry_mutex);
    g_live_engines.push_back(engine);
}

void unregister_live_engine(ProcessTapEngine* engine) {
    std::lock_guard<std::mutex> lock(g_registry_mutex);
    g_live_engines.erase(
        std::remove(g_live_engines.begin(), g_live_engines.end(), engine),
        g_live_engines.end()
    );
}

void clear_err_buf(char* err_buf, size_t err_buf_len) {
    if (err_buf && err_buf_len > 0) {
        err_buf[0] = '\0';
    }
}

void write_err_buf(char* err_buf, size_t err_buf_len, const std::string& msg) {
    copy_cstr_fixed(err_buf, err_buf_len, msg);
}

// ── Blood-friendly uint64 handle registry + process-wide live engine ───────

std::mutex g_handle_registry_mutex;
std::unordered_map<uint64_t, ProcessTapEngine*> g_handle_registry;
uint64_t g_next_handle = 1;

uint64_t register_handle(ProcessTapEngine* engine) {
    if (!engine) {
        return 0;
    }
    std::lock_guard<std::mutex> lock(g_handle_registry_mutex);
    uint64_t id = g_next_handle++;
    if (id == 0) {
        id = g_next_handle++;
    }
    g_handle_registry[id] = engine;
    return id;
}

ProcessTapEngine* lookup_handle(uint64_t h) {
    if (h == 0) {
        return nullptr;
    }
    std::lock_guard<std::mutex> lock(g_handle_registry_mutex);
    auto it = g_handle_registry.find(h);
    if (it == g_handle_registry.end()) {
        return nullptr;
    }
    return it->second;
}

ProcessTapEngine* unregister_handle(uint64_t h) {
    if (h == 0) {
        return nullptr;
    }
    std::lock_guard<std::mutex> lock(g_handle_registry_mutex);
    auto it = g_handle_registry.find(h);
    if (it == g_handle_registry.end()) {
        return nullptr;
    }
    ProcessTapEngine* engine = it->second;
    g_handle_registry.erase(it);
    return engine;
}

std::mutex g_live_handle_mutex;
uint64_t g_live_handle = 0;

int64_t copy_status_text(const char* text, uint8_t* out, uint64_t cap) {
    if (!out || cap == 0) {
        return 0;
    }
    size_t n = text ? std::strlen(text) : 0;
    if (n > static_cast<size_t>(cap - 1)) {
        n = static_cast<size_t>(cap - 1);
    }
    if (n > 0) {
        std::memcpy(out, text, n);
    }
    out[n] = '\0';
    return static_cast<int64_t>(n);
}

int32_t run_dsp_self_test_case(bool with_eq, double* out_db) {
    if (!out_db) {
        return -1;
    }
    uint64_t handle = sreq_tap_create_handle();
    if (handle == 0) {
        return -1;
    }

    if (with_eq) {
        SreqTapBand band{};
        band.kind = 2;
        band.freq_hz = 1000.0;
        band.gain_db = -12.0;
        band.q = 1.0;
        band.enabled = 1;
        sreq_tap_set_eq(static_cast<void*>(lookup_handle(handle)), 0, 0.0, &band, 1);
    } else {
        sreq_tap_set_eq(static_cast<void*>(lookup_handle(handle)), 1, 0.0, nullptr, 0);
    }

    constexpr uint32_t kFrames = 49152;
    constexpr uint32_t kSkip = 4800;
    constexpr double kTestFreq = 1000.0;
    constexpr double kTestSr = 48000.0;
    constexpr double kAmp = 0.25;

    std::vector<float> input(static_cast<size_t>(kFrames) * 2);
    std::vector<float> output(static_cast<size_t>(kFrames) * 2, 0.0f);
    for (uint32_t n = 0; n < kFrames; ++n) {
        double s = kAmp * std::sin(2.0 * kPi * kTestFreq * static_cast<double>(n) / kTestSr);
        float v = static_cast<float>(s);
        input[static_cast<size_t>(n) * 2] = v;
        input[static_cast<size_t>(n) * 2 + 1] = v;
    }

    AudioBufferList in_list;
    std::memset(&in_list, 0, sizeof(in_list));
    in_list.mNumberBuffers = 1;
    in_list.mBuffers[0].mNumberChannels = 2;
    in_list.mBuffers[0].mDataByteSize =
        static_cast<UInt32>(input.size() * sizeof(float));
    in_list.mBuffers[0].mData = input.data();

    AudioBufferList out_list;
    std::memset(&out_list, 0, sizeof(out_list));
    out_list.mNumberBuffers = 1;
    out_list.mBuffers[0].mNumberChannels = 2;
    out_list.mBuffers[0].mDataByteSize =
        static_cast<UInt32>(output.size() * sizeof(float));
    out_list.mBuffers[0].mData = output.data();

    int rc = sreq_tap_process_buffers_for_test(
        static_cast<void*>(lookup_handle(handle)), &in_list, &out_list, kFrames);
    sreq_tap_destroy_handle(handle);
    if (rc != 0) {
        return -1;
    }

    double sum_in = 0.0;
    double sum_out = 0.0;
    const uint32_t count = kFrames - kSkip;
    for (uint32_t n = kSkip; n < kFrames; ++n) {
        double x = input[static_cast<size_t>(n) * 2];
        double y = output[static_cast<size_t>(n) * 2];
        sum_in += x * x;
        sum_out += y * y;
    }
    double rms_in = std::sqrt(sum_in / static_cast<double>(count));
    double rms_out = std::sqrt(sum_out / static_cast<double>(count));
    if (rms_in <= 1e-12) {
        return -1;
    }
    *out_db = 20.0 * std::log10(rms_out / rms_in);
    return 0;
}

} // namespace

// ── C FFI ───────────────────────────────────────────────────────────────────

extern "C" int32_t sreq_tap_is_supported(void) {
    if (@available(macOS 14.2, *)) {
        return 1;
    }
    return 0;
}

extern "C" void* sreq_tap_create(void) {
    if (!sreq_tap_is_supported()) {
        return nullptr;
    }
    ProcessTapEngine* engine = nullptr;
    if (@available(macOS 14.2, *)) {
        engine = new ProcessTapEngine();
    }
    if (!engine) {
        return nullptr;
    }
    register_live_engine(engine);
    return engine;
}

extern "C" void sreq_tap_destroy(void* handle) {
    if (!handle) {
        return;
    }
    auto* engine = static_cast<ProcessTapEngine*>(handle);
    unregister_live_engine(engine);
    delete engine;
}

extern "C" int sreq_tap_start_on_device(
    void* handle,
    const char* device_uid_or_null,
    char* err_buf,
    size_t err_buf_len
) {
    clear_err_buf(err_buf, err_buf_len);
    if (!handle) {
        write_err_buf(err_buf, err_buf_len, "Invalid Process Tap handle");
        return -1;
    }
    auto* engine = static_cast<ProcessTapEngine*>(handle);
    std::string err;
    if (!engine->start_on_device(device_uid_or_null, err)) {
        if (err.empty()) {
            err = engine->last_error_copy();
        }
        if (err.empty()) {
            err = "Failed to start Process Tap engine";
        }
        write_err_buf(err_buf, err_buf_len, err);
        return -1;
    }
    return 0;
}

extern "C" int sreq_tap_start(void* handle, char* err_buf, size_t err_buf_len) {
    return sreq_tap_start_on_device(handle, nullptr, err_buf, err_buf_len);
}

extern "C" void sreq_tap_stop(void* handle) {
    if (!handle) {
        return;
    }
    static_cast<ProcessTapEngine*>(handle)->stop();
}

extern "C" void sreq_tap_set_eq(
    void* handle,
    int32_t bypassed,
    double preamp_db,
    const SreqTapBand* bands,
    size_t num_bands
) {
    if (!handle) {
        return;
    }
    EqConfig cfg;
    cfg.bypassed = (bypassed != 0);
    cfg.preamp_db = preamp_db;
    size_t count = (bands != nullptr) ? std::min<size_t>(num_bands, kMaxBands) : 0;
    cfg.num_bands = static_cast<int>(count);
    for (size_t i = 0; i < count; ++i) {
        const SreqTapBand& in = bands[i];
        BandSpec& b = cfg.bands[i];
        b.enabled = (in.enabled != 0);
        switch (in.kind) {
            case 1:
                b.kind = FilterKind::LowShelf;
                break;
            case 3:
                b.kind = FilterKind::HighShelf;
                break;
            case 2:
            default:
                b.kind = FilterKind::Peaking;
                break;
        }
        b.freq_hz = in.freq_hz;
        b.gain_db = in.gain_db;
        b.q = in.q;
    }
    static_cast<ProcessTapEngine*>(handle)->set_eq(cfg);
}

extern "C" void sreq_tap_get_status(void* handle, SreqTapStatus* out_status) {
    if (!out_status) {
        return;
    }
    std::memset(out_status, 0, sizeof(*out_status));
    out_status->supported = sreq_tap_is_supported();
    if (!handle) {
        write_err_buf(out_status->last_error, sizeof(out_status->last_error),
                      "Invalid Process Tap handle");
        return;
    }
    static_cast<ProcessTapEngine*>(handle)->fill_status(out_status);
}

extern "C" int sreq_tap_process_buffers_for_test(
    void* handle,
    const void* in_input_data,
    void* out_output_data,
    uint32_t frames
) {
    if (!handle || !out_output_data || frames == 0) {
        return -1;
    }
    auto* engine = static_cast<ProcessTapEngine*>(handle);
    ProcessTapEngine::process_audio_block(
        engine,
        static_cast<const AudioBufferList*>(in_input_data),
        static_cast<AudioBufferList*>(out_output_data),
        frames);
    return 0;
}

extern "C" int sreq_tap_find_duplex_device(
    char* uid_buf,
    size_t uid_buf_len,
    char* name_buf,
    size_t name_buf_len,
    int* out_in_channels,
    int* out_out_channels
) {
    if (uid_buf && uid_buf_len > 0) {
        uid_buf[0] = '\0';
    }
    if (name_buf && name_buf_len > 0) {
        name_buf[0] = '\0';
    }
    if (out_in_channels) {
        *out_in_channels = 0;
    }
    if (out_out_channels) {
        *out_out_channels = 0;
    }

    bool found = false;
    int best_score = 0;
    std::string best_uid;
    std::string best_name;
    UInt32 best_in = 0;
    UInt32 best_out = 0;

    for (AudioObjectID dev : query_audio_devices()) {
        UInt32 in_ch = query_device_channel_count(dev, kAudioObjectPropertyScopeInput);
        UInt32 out_ch = query_device_channel_count(dev, kAudioObjectPropertyScopeOutput);
        if (in_ch == 0 || out_ch == 0) {
            continue;
        }
        std::string uid = query_device_string_property(dev, kAudioDevicePropertyDeviceUID);
        std::string name =
            query_device_string_property(dev, kAudioDevicePropertyDeviceNameCFString);
        int score = 1;
        if (name.find("Audient") != std::string::npos ||
            name.find("iD14") != std::string::npos) {
            score = 3;
        } else if (name.find("Discord Audio Share") != std::string::npos) {
            score = 2;
        }
        if (!found || score > best_score) {
            found = true;
            best_score = score;
            best_uid = uid;
            best_name = name;
            best_in = in_ch;
            best_out = out_ch;
        }
    }

    if (!found) {
        return 0;
    }
    copy_cstr_fixed(uid_buf, uid_buf_len, best_uid);
    copy_cstr_fixed(name_buf, name_buf_len, best_name);
    if (out_in_channels) {
        *out_in_channels = static_cast<int>(best_in);
    }
    if (out_out_channels) {
        *out_out_channels = static_cast<int>(best_out);
    }
    return 1;
}

// ── Blood-friendly C FFI (handle / slice wrappers) ──────────────────────────

extern "C" uint64_t sreq_tap_create_handle(void) {
    ProcessTapEngine* engine = static_cast<ProcessTapEngine*>(sreq_tap_create());
    return register_handle(engine);
}

extern "C" void sreq_tap_destroy_handle(uint64_t h) {
    ProcessTapEngine* engine = unregister_handle(h);
    if (engine) {
        sreq_tap_destroy(static_cast<void*>(engine));
    }
}

extern "C" int32_t sreq_tap_start_handle(uint64_t h, const uint8_t* uid, uint64_t uid_len,
                                         uint8_t* err, uint64_t err_cap) {
    ProcessTapEngine* engine = lookup_handle(h);
    std::string uid_str;
    const char* uid_cstr = nullptr;
    if (uid != nullptr && uid_len > 0) {
        uid_str.assign(reinterpret_cast<const char*>(uid), static_cast<size_t>(uid_len));
        uid_cstr = uid_str.c_str();
    }
    int rc = sreq_tap_start_on_device(
        static_cast<void*>(engine), uid_cstr, reinterpret_cast<char*>(err),
        static_cast<size_t>(err_cap));
    return static_cast<int32_t>(rc);
}

extern "C" void sreq_tap_stop_handle(uint64_t h) {
    ProcessTapEngine* engine = lookup_handle(h);
    if (engine) {
        sreq_tap_stop(static_cast<void*>(engine));
    }
}

extern "C" void sreq_tap_set_eq_slices(uint64_t h, int32_t bypassed, double preamp_db,
                                       const int32_t* kinds, uint64_t n_kinds,
                                       const double* freqs, uint64_t n_freqs,
                                       const double* gains, uint64_t n_gains,
                                       const double* qs, uint64_t n_qs,
                                       const int32_t* enableds, uint64_t n_enableds) {
    ProcessTapEngine* engine = lookup_handle(h);
    if (!engine) {
        return;
    }
    size_t count = 0;
    if (kinds && freqs && gains && qs && enableds) {
        uint64_t min_count = n_kinds;
        min_count = std::min(min_count, n_freqs);
        min_count = std::min(min_count, n_gains);
        min_count = std::min(min_count, n_qs);
        min_count = std::min(min_count, n_enableds);
        count = static_cast<size_t>(std::min<uint64_t>(min_count, kMaxBands));
    }
    std::vector<SreqTapBand> bands;
    bands.reserve(count);
    for (size_t i = 0; i < count; ++i) {
        SreqTapBand band{};
        band.kind = kinds[i];
        band.freq_hz = freqs[i];
        band.gain_db = gains[i];
        band.q = qs[i];
        band.enabled = enableds[i];
        bands.push_back(band);
    }
    sreq_tap_set_eq(
        static_cast<void*>(engine), bypassed, preamp_db,
        bands.empty() ? nullptr : bands.data(), bands.size());
}

extern "C" int32_t sreq_tap_status_running(uint64_t h) {
    ProcessTapEngine* engine = lookup_handle(h);
    if (!engine) {
        return 0;
    }
    SreqTapStatus st;
    std::memset(&st, 0, sizeof(st));
    sreq_tap_get_status(static_cast<void*>(engine), &st);
    return st.running != 0 ? 1 : 0;
}

extern "C" double sreq_tap_status_sample_rate(uint64_t h) {
    ProcessTapEngine* engine = lookup_handle(h);
    if (!engine) {
        return 0.0;
    }
    SreqTapStatus st;
    std::memset(&st, 0, sizeof(st));
    sreq_tap_get_status(static_cast<void*>(engine), &st);
    return st.sample_rate;
}

extern "C" uint64_t sreq_tap_status_frames(uint64_t h) {
    ProcessTapEngine* engine = lookup_handle(h);
    if (!engine) {
        return 0;
    }
    SreqTapStatus st;
    std::memset(&st, 0, sizeof(st));
    sreq_tap_get_status(static_cast<void*>(engine), &st);
    return st.frames_processed;
}

extern "C" float sreq_tap_status_peak_in(uint64_t h) {
    ProcessTapEngine* engine = lookup_handle(h);
    if (!engine) {
        return 0.0f;
    }
    SreqTapStatus st;
    std::memset(&st, 0, sizeof(st));
    sreq_tap_get_status(static_cast<void*>(engine), &st);
    return st.peak_in;
}

extern "C" float sreq_tap_status_peak_out(uint64_t h) {
    ProcessTapEngine* engine = lookup_handle(h);
    if (!engine) {
        return 0.0f;
    }
    SreqTapStatus st;
    std::memset(&st, 0, sizeof(st));
    sreq_tap_get_status(static_cast<void*>(engine), &st);
    return st.peak_out;
}

extern "C" int64_t sreq_tap_status_device(uint64_t h, uint8_t* out, uint64_t cap) {
    if (!out || cap == 0) {
        return 0;
    }
    out[0] = '\0';
    ProcessTapEngine* engine = lookup_handle(h);
    if (!engine) {
        return 0;
    }
    SreqTapStatus st;
    std::memset(&st, 0, sizeof(st));
    sreq_tap_get_status(static_cast<void*>(engine), &st);
    return copy_status_text(st.device_name, out, cap);
}

extern "C" int64_t sreq_tap_status_error(uint64_t h, uint8_t* out, uint64_t cap) {
    if (!out || cap == 0) {
        return 0;
    }
    out[0] = '\0';
    ProcessTapEngine* engine = lookup_handle(h);
    if (!engine) {
        return 0;
    }
    SreqTapStatus st;
    std::memset(&st, 0, sizeof(st));
    sreq_tap_get_status(static_cast<void*>(engine), &st);
    return copy_status_text(st.last_error, out, cap);
}

extern "C" uint64_t sreq_tap_live_handle(void) {
    std::lock_guard<std::mutex> lock(g_live_handle_mutex);
    if (g_live_handle == 0) {
        g_live_handle = sreq_tap_create_handle();
    }
    return g_live_handle;
}

extern "C" uint64_t sreq_tap_live_handle_existing(void) {
    std::lock_guard<std::mutex> lock(g_live_handle_mutex);
    return g_live_handle;
}

extern "C" int32_t sreq_tap_dsp_self_test(double* out_bypass_db, double* out_eq_db) {
    double bypass_db = 0.0;
    double eq_db = 0.0;
    if (run_dsp_self_test_case(false, &bypass_db) != 0) {
        return -1;
    }
    if (run_dsp_self_test_case(true, &eq_db) != 0) {
        return -1;
    }
    if (out_bypass_db) {
        *out_bypass_db = bypass_db;
    }
    if (out_eq_db) {
        *out_eq_db = eq_db;
    }
    return 0;
}
