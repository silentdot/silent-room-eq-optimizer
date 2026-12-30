// SilentRoomEQ.mm — Native zero-dropout AUv2 Audio Unit (aufx / sreq / Slnt)
// Hosted inside SoundSource (or any macOS AU host) for instant (< 10 ms)
// click-free A/B switching, target-curve changes, and Auto-Gain bypass
// without restarting SoundSource.

#include <AudioToolbox/AudioToolbox.h>
#include <CoreFoundation/CoreFoundation.h>
#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <pthread.h>
#include <pwd.h>
#include <string>
#include <sys/stat.h>
#include <unistd.h>
#include <vector>

namespace {

constexpr int kMaxBands = 32;
constexpr int kMaxChannels = 16;
constexpr double kPi = 3.14159265358979323846;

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

std::string default_live_config_path() {
    const char* env_path = std::getenv("SILENT_ROOM_EQ_LIVE_PATH");
    if (env_path && env_path[0] != '\0') {
        return std::string(env_path);
    }
    const char* home = std::getenv("HOME");
    if (!home || home[0] == '\0') {
        if (struct passwd* pw = ::getpwuid(::getuid())) {
            home = pw->pw_dir;
        }
    }
    if (home && home[0] != '\0') {
        return std::string(home) + "/Library/Application Support/SoundSource/silent_room_eq_live.txt";
    }
    return "/tmp/silent_room_eq_live.txt";
}

bool parse_live_config_file(const std::string& path, EqConfig& out) {
    FILE* f = std::fopen(path.c_str(), "rb");
    if (!f) {
        return false;
    }
    EqConfig cfg;
    char line[512];
    while (std::fgets(line, sizeof(line), f)) {
        // Trim newline/whitespace
        size_t len = std::strlen(line);
        while (len > 0 && (line[len - 1] == '\n' || line[len - 1] == '\r' || line[len - 1] == ' ' || line[len - 1] == '\t')) {
            line[--len] = '\0';
        }
        if (len == 0 || line[0] == '#') {
            continue;
        }
        char* eq = std::strchr(line, '=');
        if (!eq) {
            continue;
        }
        *eq = '\0';
        const char* key = line;
        const char* val = eq + 1;

        if (std::strcmp(key, "enabled") == 0) {
            cfg.bypassed = (std::strcmp(val, "0") == 0 || std::strcmp(val, "false") == 0);
        } else if (std::strcmp(key, "preamp_db") == 0) {
            cfg.preamp_db = std::strtod(val, nullptr);
        } else if (std::strcmp(key, "band") == 0 && cfg.num_bands < kMaxBands) {
            // Format: band=<type_int>,<freq_hz>,<gain_db>,<q>,<enabled_0_or_1>
            int type_code = 2;
            double freq = 0.0, gain = 0.0, q = 1.0;
            int en = 1;
            if (std::sscanf(val, "%d,%lf,%lf,%lf,%d", &type_code, &freq, &gain, &q, &en) >= 4) {
                if (freq > 0.0) {
                    BandSpec& b = cfg.bands[cfg.num_bands++];
                    b.enabled = (en != 0);
                    b.kind = (type_code == 1) ? FilterKind::LowShelf
                             : (type_code == 3) ? FilterKind::HighShelf
                                                : FilterKind::Peaking;
                    b.freq_hz = freq;
                    b.gain_db = gain;
                    b.q = q;
                }
            }
        }
    }
    std::fclose(f);
    out = cfg;
    return true;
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

struct PropertyListenerEntry {
    AudioUnitPropertyID prop_id;
    AudioUnitPropertyListenerProc proc;
    void* user_data;
};

struct SilentRoomEQInstance {
    // Must be first member for AudioComponentPlugInInterface casting!
    AudioComponentPlugInInterface iface;
    AudioComponentInstance comp_instance = nullptr;

    // Stream format & host state
    AudioStreamBasicDescription input_format{};
    AudioStreamBasicDescription output_format{};
    UInt32 max_frames_per_slice = 4096;
    bool initialized = false;
    std::atomic<bool> host_bypass{false};
    AURenderCallbackStruct input_callback{};
    AudioUnitConnection input_connection{};
    bool has_input_connection = false;
    std::vector<PropertyListenerEntry> prop_listeners;
    SInt32 preset_number = 0;
    CFStringRef preset_name = nullptr;

    // Triple-buffered lock-free bank handoff (watcher thread -> render thread)
    CompiledBank slots[2];
    std::atomic<int> published_slot{0};
    std::atomic<uint64_t> published_gen{0};
    std::atomic<double> atomic_sample_rate{48000.0};

    // Render-thread-only DSP state (supports smooth 10 ms crossfade between slots)
    uint64_t active_gen = 0;
    CompiledBank cur_bank;
    CompiledBank prev_bank;
    BiquadState cur_states[kMaxChannels][kMaxBands]{};
    BiquadState prev_states[kMaxChannels][kMaxBands]{};
    int xfade_remaining = 0;
    int xfade_total = 0;

    // Scratch buffer for pulling upstream audio
    float* pull_buffers[kMaxChannels]{};
    UInt32 pull_capacity = 0;

    // Background file watcher thread
    std::string config_path;
    std::atomic<bool> watcher_stop{false};
    pthread_t watcher_thread{};
    bool watcher_started = false;
    timespec last_mtime{};
    ino_t last_ino = 0;
    off_t last_size = -1;
    bool had_file = false;
    EqConfig last_cfg{};

    void set_default_format() {
        std::memset(&input_format, 0, sizeof(input_format));
        input_format.mSampleRate = 48000.0;
        input_format.mFormatID = kAudioFormatLinearPCM;
        input_format.mFormatFlags = kAudioFormatFlagsNativeFloatPacked | kAudioFormatFlagIsNonInterleaved;
        input_format.mBytesPerPacket = sizeof(Float32);
        input_format.mFramesPerPacket = 1;
        input_format.mBytesPerFrame = sizeof(Float32);
        input_format.mChannelsPerFrame = 2;
        input_format.mBitsPerChannel = 32;
        output_format = input_format;
        atomic_sample_rate.store(output_format.mSampleRate, std::memory_order_release);
    }

    void notify_property(AudioUnitPropertyID prop_id, AudioUnitScope scope, AudioUnitElement element) {
        auto listeners = prop_listeners;
        for (const auto& l : listeners) {
            if (l.prop_id == prop_id && l.proc) {
                l.proc(l.user_data, comp_instance, prop_id, scope, element);
            }
        }
    }

    void set_preset_name(CFStringRef name) {
        if (preset_name) {
            CFRelease(preset_name);
            preset_name = nullptr;
        }
        if (name) {
            preset_name = static_cast<CFStringRef>(CFRetain(name));
        }
    }

    void ensure_pull_buffers(UInt32 frames, UInt32 channels) {
        UInt32 ch = std::min<UInt32>(channels, kMaxChannels);
        if (frames <= pull_capacity && pull_buffers[0] != nullptr) {
            return;
        }
        UInt32 cap = std::max<UInt32>(frames, max_frames_per_slice);
        for (int c = 0; c < kMaxChannels; ++c) {
            std::free(pull_buffers[c]);
            pull_buffers[c] = nullptr;
        }
        for (UInt32 c = 0; c < ch; ++c) {
            pull_buffers[c] = static_cast<float*>(std::calloc(cap, sizeof(float)));
        }
        pull_capacity = cap;
    }

    void reset_dsp_states() {
        std::memset(cur_states, 0, sizeof(cur_states));
        std::memset(prev_states, 0, sizeof(prev_states));
        xfade_remaining = 0;
        xfade_total = 0;
    }

    void publish_config(const EqConfig& cfg) {
        double sr = atomic_sample_rate.load(std::memory_order_acquire);
        int next_slot = 1 - published_slot.load(std::memory_order_relaxed);
        slots[next_slot] = compile_bank(cfg, sr);
        published_slot.store(next_slot, std::memory_order_release);
        published_gen.fetch_add(1, std::memory_order_acq_rel);
    }

    void poll_config_once(bool force) {
        struct stat st{};
        if (::stat(config_path.c_str(), &st) != 0) {
            if (force || had_file) {
                had_file = false;
                last_size = -1;
                last_cfg = EqConfig{};
                publish_config(last_cfg);
            }
            return;
        }
        bool changed = force || !had_file || st.st_ino != last_ino || st.st_size != last_size
                       || st.st_mtimespec.tv_sec != last_mtime.tv_sec
                       || st.st_mtimespec.tv_nsec != last_mtime.tv_nsec;
        if (!changed) {
            return;
        }
        EqConfig parsed;
        if (parse_live_config_file(config_path, parsed)) {
            had_file = true;
            last_ino = st.st_ino;
            last_size = st.st_size;
            last_mtime = st.st_mtimespec;
            last_cfg = parsed;
            publish_config(last_cfg);
        }
    }

    static void* watcher_entry(void* arg) {
        auto* self = static_cast<SilentRoomEQInstance*>(arg);
        double last_sr = self->atomic_sample_rate.load(std::memory_order_acquire);
        self->poll_config_once(true);
        while (!self->watcher_stop.load(std::memory_order_acquire)) {
            double sr = self->atomic_sample_rate.load(std::memory_order_acquire);
            if (std::abs(sr - last_sr) > 0.5) {
                last_sr = sr;
                self->publish_config(self->last_cfg);
            } else {
                self->poll_config_once(false);
            }
            ::usleep(5000); // 5 ms poll -> < 10 ms perceived A/B latency, ~0.0% CPU
        }
        return nullptr;
    }

    void start_watcher() {
        if (watcher_started) {
            return;
        }
        watcher_stop.store(false, std::memory_order_release);
        if (pthread_create(&watcher_thread, nullptr, &watcher_entry, this) == 0) {
            watcher_started = true;
        }
    }

    void stop_watcher() {
        if (!watcher_started) {
            return;
        }
        watcher_stop.store(true, std::memory_order_release);
        pthread_join(watcher_thread, nullptr);
        watcher_started = false;
    }
};

// ── AudioUnit C Dispatch Methods ────────────────────────────────────────────

OSStatus au_initialize(void* self_ptr) {
    auto* self = static_cast<SilentRoomEQInstance*>(self_ptr);
    if (self->input_format.mChannelsPerFrame != self->output_format.mChannelsPerFrame) {
        return kAudioUnitErr_FormatNotSupported;
    }
    self->atomic_sample_rate.store(self->output_format.mSampleRate, std::memory_order_release);
    self->ensure_pull_buffers(self->max_frames_per_slice, self->output_format.mChannelsPerFrame);
    self->reset_dsp_states();
    self->poll_config_once(true);
    int slot = self->published_slot.load(std::memory_order_acquire);
    self->cur_bank = self->slots[slot];
    self->active_gen = self->published_gen.load(std::memory_order_acquire);
    self->initialized = true;
    self->start_watcher();
    return noErr;
}

OSStatus au_uninitialize(void* self_ptr) {
    auto* self = static_cast<SilentRoomEQInstance*>(self_ptr);
    self->initialized = false;
    self->reset_dsp_states();
    return noErr;
}

OSStatus au_get_property_info(
    void* self_ptr,
    AudioUnitPropertyID prop_id,
    AudioUnitScope scope,
    AudioUnitElement element,
    UInt32* out_data_size,
    Boolean* out_writable
) {
    auto* self = static_cast<SilentRoomEQInstance*>(self_ptr);
    UInt32 size = 0;
    Boolean writable = false;

    switch (prop_id) {
        case kAudioUnitProperty_StreamFormat:
            if (scope != kAudioUnitScope_Input && scope != kAudioUnitScope_Output) {
                return kAudioUnitErr_InvalidScope;
            }
            if (element != 0) {
                return kAudioUnitErr_InvalidElement;
            }
            size = sizeof(AudioStreamBasicDescription);
            writable = true;
            break;
        case kAudioUnitProperty_ElementCount:
            size = sizeof(UInt32);
            writable = false;
            break;
        case kAudioUnitProperty_MaximumFramesPerSlice:
            if (scope != kAudioUnitScope_Global) {
                return kAudioUnitErr_InvalidScope;
            }
            size = sizeof(UInt32);
            writable = true;
            break;
        case kAudioUnitProperty_BypassEffect:
            if (scope != kAudioUnitScope_Global) {
                return kAudioUnitErr_InvalidScope;
            }
            size = sizeof(UInt32);
            writable = true;
            break;
        case kAudioUnitProperty_SetRenderCallback:
            if (scope != kAudioUnitScope_Input && scope != kAudioUnitScope_Global) {
                return kAudioUnitErr_InvalidScope;
            }
            size = sizeof(AURenderCallbackStruct);
            writable = true;
            break;
        case kAudioUnitProperty_MakeConnection:
            if (scope != kAudioUnitScope_Input) {
                return kAudioUnitErr_InvalidScope;
            }
            size = sizeof(AudioUnitConnection);
            writable = true;
            break;
        case kAudioUnitProperty_SupportedNumChannels: {
            if (scope != kAudioUnitScope_Global) {
                return kAudioUnitErr_InvalidScope;
            }
            size = sizeof(AUChannelInfo);
            writable = false;
            break;
        }
        case kAudioUnitProperty_ParameterList:
            size = 0;
            writable = false;
            break;
        case kAudioUnitProperty_Latency:
        case kAudioUnitProperty_TailTime:
            if (scope != kAudioUnitScope_Global) {
                return kAudioUnitErr_InvalidScope;
            }
            size = sizeof(Float64);
            writable = false;
            break;
        case kAudioUnitProperty_SampleRate:
            if (scope != kAudioUnitScope_Input && scope != kAudioUnitScope_Output && scope != kAudioUnitScope_Global) {
                return kAudioUnitErr_InvalidScope;
            }
            size = sizeof(Float64);
            writable = true;
            break;
        case kAudioUnitProperty_InPlaceProcessing:
            if (scope != kAudioUnitScope_Global) {
                return kAudioUnitErr_InvalidScope;
            }
            size = sizeof(UInt32);
            writable = true;
            break;
        case kAudioUnitProperty_ClassInfo:
            if (scope != kAudioUnitScope_Global) {
                return kAudioUnitErr_InvalidScope;
            }
            size = sizeof(CFPropertyListRef);
            writable = true;
            break;
        case kAudioUnitProperty_PresentPreset:
            if (scope != kAudioUnitScope_Global) {
                return kAudioUnitErr_InvalidScope;
            }
            size = sizeof(AUPreset);
            writable = true;
            break;
        case kAudioUnitProperty_FactoryPresets:
            if (scope != kAudioUnitScope_Global) {
                return kAudioUnitErr_InvalidScope;
            }
            return kAudioUnitErr_InvalidProperty;
        default:
            (void)self;
            return kAudioUnitErr_InvalidProperty;
    }

    if (out_data_size) *out_data_size = size;
    if (out_writable) *out_writable = writable;
    return noErr;
}

OSStatus au_get_property(
    void* self_ptr,
    AudioUnitPropertyID prop_id,
    AudioUnitScope scope,
    AudioUnitElement element,
    void* out_data,
    UInt32* io_data_size
) {
    auto* self = static_cast<SilentRoomEQInstance*>(self_ptr);
    if (!out_data || !io_data_size) {
        return kAudio_ParamError;
    }

    switch (prop_id) {
        case kAudioUnitProperty_StreamFormat:
            if (scope != kAudioUnitScope_Input && scope != kAudioUnitScope_Output) {
                return kAudioUnitErr_InvalidScope;
            }
            if (element != 0) {
                return kAudioUnitErr_InvalidElement;
            }
            if (*io_data_size < sizeof(AudioStreamBasicDescription)) {
                return kAudio_ParamError;
            }
            *static_cast<AudioStreamBasicDescription*>(out_data) =
                (scope == kAudioUnitScope_Input) ? self->input_format : self->output_format;
            *io_data_size = sizeof(AudioStreamBasicDescription);
            return noErr;
        case kAudioUnitProperty_ElementCount: {
            UInt32 count = (scope == kAudioUnitScope_Input || scope == kAudioUnitScope_Output || scope == kAudioUnitScope_Global) ? 1 : 0;
            *static_cast<UInt32*>(out_data) = count;
            *io_data_size = sizeof(UInt32);
            return noErr;
        }
        case kAudioUnitProperty_MaximumFramesPerSlice:
            if (scope != kAudioUnitScope_Global) return kAudioUnitErr_InvalidScope;
            *static_cast<UInt32*>(out_data) = self->max_frames_per_slice;
            *io_data_size = sizeof(UInt32);
            return noErr;
        case kAudioUnitProperty_BypassEffect:
            if (scope != kAudioUnitScope_Global) return kAudioUnitErr_InvalidScope;
            *static_cast<UInt32*>(out_data) = self->host_bypass.load(std::memory_order_acquire) ? 1 : 0;
            *io_data_size = sizeof(UInt32);
            return noErr;
        case kAudioUnitProperty_SupportedNumChannels: {
            if (scope != kAudioUnitScope_Global) return kAudioUnitErr_InvalidScope;
            AUChannelInfo info{-1, -1}; // Any N-in -> N-out channel count
            *static_cast<AUChannelInfo*>(out_data) = info;
            *io_data_size = sizeof(AUChannelInfo);
            return noErr;
        }
        case kAudioUnitProperty_ParameterList:
            *io_data_size = 0;
            return noErr;
        case kAudioUnitProperty_Latency:
        case kAudioUnitProperty_TailTime:
            if (scope != kAudioUnitScope_Global) return kAudioUnitErr_InvalidScope;
            *static_cast<Float64*>(out_data) = 0.0;
            *io_data_size = sizeof(Float64);
            return noErr;
        case kAudioUnitProperty_SampleRate:
            *static_cast<Float64*>(out_data) =
                (scope == kAudioUnitScope_Input) ? self->input_format.mSampleRate : self->output_format.mSampleRate;
            *io_data_size = sizeof(Float64);
            return noErr;
        case kAudioUnitProperty_InPlaceProcessing:
            if (scope != kAudioUnitScope_Global) return kAudioUnitErr_InvalidScope;
            *static_cast<UInt32*>(out_data) = 1;
            *io_data_size = sizeof(UInt32);
            return noErr;
        case kAudioUnitProperty_PresentPreset: {
            if (scope != kAudioUnitScope_Global) return kAudioUnitErr_InvalidScope;
            if (*io_data_size < sizeof(AUPreset)) return kAudio_ParamError;
            AUPreset preset{};
            preset.presetNumber = self->preset_number;
            preset.presetName = self->preset_name
                ? static_cast<CFStringRef>(CFRetain(self->preset_name))
                : static_cast<CFStringRef>(CFRetain(CFSTR("Silent Room EQ")));
            *static_cast<AUPreset*>(out_data) = preset;
            *io_data_size = sizeof(AUPreset);
            return noErr;
        }
        case kAudioUnitProperty_ClassInfo: {
            if (scope != kAudioUnitScope_Global) return kAudioUnitErr_InvalidScope;
            CFMutableDictionaryRef dict = CFDictionaryCreateMutable(
                kCFAllocatorDefault, 0, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks
            );
            SInt32 version = 0;
            SInt32 type = 'aufx';
            SInt32 subtype = 'sreq';
            SInt32 mfr = 'Slnt';
            CFNumberRef n_ver = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &version);
            CFNumberRef n_type = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &type);
            CFNumberRef n_sub = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &subtype);
            CFNumberRef n_mfr = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &mfr);
            CFDictionarySetValue(dict, CFSTR(kAUPresetVersionKey), n_ver);
            CFDictionarySetValue(dict, CFSTR(kAUPresetTypeKey), n_type);
            CFDictionarySetValue(dict, CFSTR(kAUPresetSubtypeKey), n_sub);
            CFDictionarySetValue(dict, CFSTR(kAUPresetManufacturerKey), n_mfr);
            CFDictionarySetValue(
                dict,
                CFSTR(kAUPresetNameKey),
                self->preset_name ? self->preset_name : CFSTR("Silent Room EQ")
            );
            CFRelease(n_ver);
            CFRelease(n_type);
            CFRelease(n_sub);
            CFRelease(n_mfr);
            *static_cast<CFPropertyListRef*>(out_data) = dict;
            *io_data_size = sizeof(CFPropertyListRef);
            return noErr;
        }
        default:
            return kAudioUnitErr_InvalidProperty;
    }
}

OSStatus au_set_property(
    void* self_ptr,
    AudioUnitPropertyID prop_id,
    AudioUnitScope scope,
    AudioUnitElement element,
    const void* in_data,
    UInt32 in_data_size
) {
    auto* self = static_cast<SilentRoomEQInstance*>(self_ptr);
    switch (prop_id) {
        case kAudioUnitProperty_StreamFormat: {
            if (scope != kAudioUnitScope_Input && scope != kAudioUnitScope_Output) {
                return kAudioUnitErr_InvalidScope;
            }
            if (element != 0) {
                return kAudioUnitErr_InvalidElement;
            }
            if (!in_data || in_data_size < sizeof(AudioStreamBasicDescription)) {
                return kAudio_ParamError;
            }
            if (self->initialized) {
                return kAudioUnitErr_Initialized;
            }
            const auto* asbd = static_cast<const AudioStreamBasicDescription*>(in_data);
            if (asbd->mFormatID != kAudioFormatLinearPCM) {
                return kAudioUnitErr_FormatNotSupported;
            }
            if ((asbd->mFormatFlags & kAudioFormatFlagIsFloat) == 0 || asbd->mBitsPerChannel != 32) {
                return kAudioUnitErr_FormatNotSupported;
            }
            if ((asbd->mFormatFlags & kAudioFormatFlagIsNonInterleaved) == 0 && asbd->mChannelsPerFrame > 1) {
                return kAudioUnitErr_FormatNotSupported;
            }
            if (asbd->mChannelsPerFrame == 0 || asbd->mChannelsPerFrame > kMaxChannels) {
                return kAudioUnitErr_FormatNotSupported;
            }
            if (asbd->mSampleRate <= 0.0) {
                return kAudioUnitErr_FormatNotSupported;
            }
            if (scope == kAudioUnitScope_Input) {
                self->input_format = *asbd;
            } else {
                self->output_format = *asbd;
            }
            self->atomic_sample_rate.store(asbd->mSampleRate, std::memory_order_release);
            self->notify_property(kAudioUnitProperty_StreamFormat, scope, element);
            return noErr;
        }
        case kAudioUnitProperty_MaximumFramesPerSlice:
            if (scope != kAudioUnitScope_Global) return kAudioUnitErr_InvalidScope;
            if (!in_data || in_data_size < sizeof(UInt32)) return kAudio_ParamError;
            if (self->initialized) return kAudioUnitErr_Initialized;
            self->max_frames_per_slice = std::max<UInt32>(64, *static_cast<const UInt32*>(in_data));
            self->notify_property(kAudioUnitProperty_MaximumFramesPerSlice, kAudioUnitScope_Global, 0);
            return noErr;
        case kAudioUnitProperty_BypassEffect:
            if (scope != kAudioUnitScope_Global) return kAudioUnitErr_InvalidScope;
            if (!in_data || in_data_size < sizeof(UInt32)) return kAudio_ParamError;
            self->host_bypass.store(*static_cast<const UInt32*>(in_data) != 0, std::memory_order_release);
            self->notify_property(kAudioUnitProperty_BypassEffect, kAudioUnitScope_Global, 0);
            return noErr;
        case kAudioUnitProperty_SetRenderCallback:
            if (scope != kAudioUnitScope_Input && scope != kAudioUnitScope_Global) {
                return kAudioUnitErr_InvalidScope;
            }
            if (!in_data || in_data_size < sizeof(AURenderCallbackStruct)) {
                return kAudio_ParamError;
            }
            self->input_callback = *static_cast<const AURenderCallbackStruct*>(in_data);
            self->has_input_connection = false;
            return noErr;
        case kAudioUnitProperty_MakeConnection:
            if (scope != kAudioUnitScope_Input) return kAudioUnitErr_InvalidScope;
            if (!in_data || in_data_size < sizeof(AudioUnitConnection)) return kAudio_ParamError;
            self->input_connection = *static_cast<const AudioUnitConnection*>(in_data);
            self->has_input_connection = (self->input_connection.sourceAudioUnit != nullptr);
            return noErr;
        case kAudioUnitProperty_SampleRate:
            if (!in_data || in_data_size < sizeof(Float64)) return kAudio_ParamError;
            if (self->initialized) return kAudioUnitErr_Initialized;
            if (scope == kAudioUnitScope_Input) {
                self->input_format.mSampleRate = *static_cast<const Float64*>(in_data);
            } else if (scope == kAudioUnitScope_Output) {
                self->output_format.mSampleRate = *static_cast<const Float64*>(in_data);
            } else {
                self->input_format.mSampleRate = *static_cast<const Float64*>(in_data);
                self->output_format.mSampleRate = *static_cast<const Float64*>(in_data);
            }
            self->atomic_sample_rate.store(self->output_format.mSampleRate, std::memory_order_release);
            self->notify_property(kAudioUnitProperty_SampleRate, scope, element);
            return noErr;
        case kAudioUnitProperty_InPlaceProcessing:
            return noErr;
        case kAudioUnitProperty_PresentPreset: {
            if (scope != kAudioUnitScope_Global) return kAudioUnitErr_InvalidScope;
            if (!in_data || in_data_size < sizeof(AUPreset)) return kAudio_ParamError;
            const auto* preset = static_cast<const AUPreset*>(in_data);
            self->preset_number = preset->presetNumber;
            if (preset->presetName) {
                self->set_preset_name(preset->presetName);
            }
            self->notify_property(kAudioUnitProperty_PresentPreset, kAudioUnitScope_Global, 0);
            return noErr;
        }
        case kAudioUnitProperty_ClassInfo: {
            if (scope != kAudioUnitScope_Global) return kAudioUnitErr_InvalidScope;
            if (!in_data || in_data_size < sizeof(CFPropertyListRef)) return kAudio_ParamError;
            CFPropertyListRef plist = *static_cast<const CFPropertyListRef*>(in_data);
            if (plist && CFGetTypeID(plist) == CFDictionaryGetTypeID()) {
                auto dict = static_cast<CFDictionaryRef>(plist);
                CFTypeRef name = CFDictionaryGetValue(dict, CFSTR(kAUPresetNameKey));
                if (name && CFGetTypeID(name) == CFStringGetTypeID()) {
                    self->set_preset_name(static_cast<CFStringRef>(name));
                }
            }
            self->notify_property(kAudioUnitProperty_ClassInfo, kAudioUnitScope_Global, 0);
            return noErr;
        }
        default:
            return kAudioUnitErr_InvalidProperty;
    }
}

OSStatus au_add_property_listener(void* self_ptr, AudioUnitPropertyID prop_id, AudioUnitPropertyListenerProc proc, void* user_data) {
    auto* self = static_cast<SilentRoomEQInstance*>(self_ptr);
    if (!proc) return kAudio_ParamError;
    self->prop_listeners.push_back({prop_id, proc, user_data});
    return noErr;
}

OSStatus au_remove_property_listener(void* self_ptr, AudioUnitPropertyID prop_id, AudioUnitPropertyListenerProc proc) {
    auto* self = static_cast<SilentRoomEQInstance*>(self_ptr);
    self->prop_listeners.erase(
        std::remove_if(self->prop_listeners.begin(), self->prop_listeners.end(),
            [&](const PropertyListenerEntry& e) { return e.prop_id == prop_id && e.proc == proc; }),
        self->prop_listeners.end()
    );
    return noErr;
}

OSStatus au_remove_property_listener_with_user_data(void* self_ptr, AudioUnitPropertyID prop_id, AudioUnitPropertyListenerProc proc, void* user_data) {
    auto* self = static_cast<SilentRoomEQInstance*>(self_ptr);
    self->prop_listeners.erase(
        std::remove_if(self->prop_listeners.begin(), self->prop_listeners.end(),
            [&](const PropertyListenerEntry& e) { return e.prop_id == prop_id && e.proc == proc && e.user_data == user_data; }),
        self->prop_listeners.end()
    );
    return noErr;
}

OSStatus au_add_render_notify(void*, AURenderCallback, void*) {
    return noErr;
}

OSStatus au_remove_render_notify(void*, AURenderCallback, void*) {
    return noErr;
}

OSStatus au_get_parameter(void*, AudioUnitParameterID, AudioUnitScope, AudioUnitElement, AudioUnitParameterValue*) {
    return kAudioUnitErr_InvalidParameter;
}

OSStatus au_set_parameter(void*, AudioUnitParameterID, AudioUnitScope, AudioUnitElement, AudioUnitParameterValue, UInt32) {
    return kAudioUnitErr_InvalidParameter;
}

OSStatus au_schedule_parameters(void*, const AudioUnitParameterEvent*, UInt32) {
    return noErr;
}

OSStatus au_reset(void* self_ptr, AudioUnitScope, AudioUnitElement) {
    auto* self = static_cast<SilentRoomEQInstance*>(self_ptr);
    self->reset_dsp_states();
    return noErr;
}

OSStatus au_render(
    void* self_ptr,
    AudioUnitRenderActionFlags* io_action_flags,
    const AudioTimeStamp* in_time_stamp,
    UInt32 in_output_bus_number,
    UInt32 in_number_frames,
    AudioBufferList* io_data
) {
    auto* self = static_cast<SilentRoomEQInstance*>(self_ptr);
    if (!self->initialized) {
        return kAudioUnitErr_Uninitialized;
    }
    if (in_output_bus_number != 0 || !io_data) {
        return kAudioUnitErr_InvalidElement;
    }
    if (in_number_frames > self->max_frames_per_slice) {
        return kAudioUnitErr_TooManyFramesToProcess;
    }

    UInt32 num_channels = std::min<UInt32>(io_data->mNumberBuffers, kMaxChannels);

    // Ensure every output buffer has a valid backing pointer if host passed nullptr
    for (UInt32 ch = 0; ch < num_channels; ++ch) {
        if (io_data->mBuffers[ch].mData == nullptr) {
            if (self->pull_buffers[ch] == nullptr) {
                return kAudio_ParamError;
            }
            io_data->mBuffers[ch].mData = self->pull_buffers[ch];
            io_data->mBuffers[ch].mDataByteSize = in_number_frames * sizeof(Float32);
        }
    }

    // Pull upstream audio into io_data (in-place)
    AudioUnitRenderActionFlags pull_flags = io_action_flags ? *io_action_flags : 0;
    OSStatus err = noErr;
    if (self->has_input_connection && self->input_connection.sourceAudioUnit != nullptr) {
        err = AudioUnitRender(
            self->input_connection.sourceAudioUnit,
            &pull_flags,
            in_time_stamp,
            self->input_connection.sourceOutputNumber,
            in_number_frames,
            io_data
        );
    } else if (self->input_callback.inputProc != nullptr) {
        err = self->input_callback.inputProc(
            self->input_callback.inputProcRefCon,
            &pull_flags,
            in_time_stamp,
            0,
            in_number_frames,
            io_data
        );
    } else {
        return kAudioUnitErr_NoConnection;
    }

    if (err != noErr) {
        return err;
    }

    // Check for lock-free EQ bank update from background watcher
    uint64_t gen = self->published_gen.load(std::memory_order_acquire);
    if (gen != self->active_gen) {
        self->active_gen = gen;
        int slot = self->published_slot.load(std::memory_order_acquire);
        self->prev_bank = self->cur_bank;
        std::memcpy(self->prev_states, self->cur_states, sizeof(self->cur_states));
        self->cur_bank = self->slots[slot];
        std::memset(self->cur_states, 0, sizeof(self->cur_states));
        // 10 ms smooth crossfade -> click-free instant A/B switching
        int xfade = std::max(64, static_cast<int>(self->output_format.mSampleRate * 0.010));
        self->xfade_total = xfade;
        self->xfade_remaining = xfade;
    }

    if (self->host_bypass.load(std::memory_order_acquire)) {
        if (io_action_flags) {
            *io_action_flags = pull_flags;
        }
        return noErr;
    }

    const bool input_is_silent = (pull_flags & kAudioUnitRenderAction_OutputIsSilence) != 0;
    if (input_is_silent && self->cur_bank.num_bands == 0 && self->xfade_remaining == 0) {
        if (io_action_flags) {
            *io_action_flags = pull_flags;
        }
        return noErr;
    }

    // Fast path: pass-through at 0 dB with 0 bands and no active crossfade
    if (self->cur_bank.num_bands == 0 && std::abs(self->cur_bank.preamp_lin - 1.0) < 1e-6 && self->xfade_remaining == 0) {
        if (io_action_flags) {
            *io_action_flags = pull_flags;
        }
        return noErr;
    }

    if (io_action_flags) {
        *io_action_flags = pull_flags & ~kAudioUnitRenderAction_OutputIsSilence;
    }

    const int start_xfade = self->xfade_remaining;
    const int xfade_total = self->xfade_total;

    for (UInt32 ch = 0; ch < num_channels; ++ch) {
        auto* buf = static_cast<Float32*>(io_data->mBuffers[ch].mData);
        if (!buf) continue;
        int xf = start_xfade;
        for (UInt32 i = 0; i < in_number_frames; ++i) {
            double x = static_cast<double>(buf[i]);
            double y_new = process_bank_sample(self->cur_bank, self->cur_states[ch], x);
            if (xf > 0 && xfade_total > 0) {
                double y_old = process_bank_sample(self->prev_bank, self->prev_states[ch], x);
                double t = static_cast<double>(xfade_total - xf + 1) / static_cast<double>(xfade_total);
                y_new = y_old * (1.0 - t) + y_new * t;
                --xf;
            }
            buf[i] = static_cast<Float32>(y_new);
        }
    }

    if (self->xfade_remaining > 0) {
        self->xfade_remaining = std::max(0, self->xfade_remaining - static_cast<int>(in_number_frames));
    }

    return noErr;
}

AudioComponentMethod au_lookup(SInt16 selector) {
    switch (selector) {
        case kAudioUnitInitializeSelect: return reinterpret_cast<AudioComponentMethod>(au_initialize);
        case kAudioUnitUninitializeSelect: return reinterpret_cast<AudioComponentMethod>(au_uninitialize);
        case kAudioUnitGetPropertyInfoSelect: return reinterpret_cast<AudioComponentMethod>(au_get_property_info);
        case kAudioUnitGetPropertySelect: return reinterpret_cast<AudioComponentMethod>(au_get_property);
        case kAudioUnitSetPropertySelect: return reinterpret_cast<AudioComponentMethod>(au_set_property);
        case kAudioUnitAddPropertyListenerSelect: return reinterpret_cast<AudioComponentMethod>(au_add_property_listener);
        case kAudioUnitRemovePropertyListenerSelect: return reinterpret_cast<AudioComponentMethod>(au_remove_property_listener);
        case kAudioUnitRemovePropertyListenerWithUserDataSelect: return reinterpret_cast<AudioComponentMethod>(au_remove_property_listener_with_user_data);
        case kAudioUnitAddRenderNotifySelect: return reinterpret_cast<AudioComponentMethod>(au_add_render_notify);
        case kAudioUnitRemoveRenderNotifySelect: return reinterpret_cast<AudioComponentMethod>(au_remove_render_notify);
        case kAudioUnitGetParameterSelect: return reinterpret_cast<AudioComponentMethod>(au_get_parameter);
        case kAudioUnitSetParameterSelect: return reinterpret_cast<AudioComponentMethod>(au_set_parameter);
        case kAudioUnitScheduleParametersSelect: return reinterpret_cast<AudioComponentMethod>(au_schedule_parameters);
        case kAudioUnitRenderSelect: return reinterpret_cast<AudioComponentMethod>(au_render);
        case kAudioUnitResetSelect: return reinterpret_cast<AudioComponentMethod>(au_reset);
        default: return nullptr;
    }
}

OSStatus au_open(void* self_ptr, AudioComponentInstance instance) {
    auto* self = static_cast<SilentRoomEQInstance*>(self_ptr);
    self->comp_instance = instance;
    self->config_path = default_live_config_path();
    self->set_default_format();
    return noErr;
}

OSStatus au_close(void* self_ptr) {
    auto* self = static_cast<SilentRoomEQInstance*>(self_ptr);
    self->stop_watcher();
    self->set_preset_name(nullptr);
    for (int c = 0; c < kMaxChannels; ++c) {
        std::free(self->pull_buffers[c]);
        self->pull_buffers[c] = nullptr;
    }
    delete self;
    return noErr;
}

} // namespace

extern "C" __attribute__((visibility("default")))
void* SilentRoomEQFactory(const AudioComponentDescription*) {
    auto* inst = new SilentRoomEQInstance();
    inst->iface.Open = au_open;
    inst->iface.Close = au_close;
    inst->iface.Lookup = au_lookup;
    inst->iface.reserved = nullptr;
    return &inst->iface;
}
