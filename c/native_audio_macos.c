/*
 * native_audio_macos.c - macOS CoreAudio AUHAL helper for Silent Room EQ.
 *
 * Implements the same `na_*` C ABI as native_audio_win.c using CoreAudio HAL
 * device enumeration and two independent HALOutput AudioUnits (input unit +
 * output unit) so input and output devices can have different sample rates.
 *
 * Plain C (C17/C23), no Objective-C. Frameworks: AudioToolbox, CoreAudio,
 * CoreFoundation.
 *
 * Real-time callbacks (CoreAudio IO threads) do not allocate and do not take
 * locks: playback uses an atomic pointer/state (old buffers are retired until
 * close), capture uses a lock-free SPSC ring with drop-oldest overflow.
 */
#include <AudioToolbox/AudioToolbox.h>
#include <CoreAudio/CoreAudio.h>
#include <CoreFoundation/CoreFoundation.h>
#include <stdatomic.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "native_audio.h"

#ifndef kAudioObjectPropertyElementMain
#define kAudioObjectPropertyElementMain kAudioObjectPropertyElementMaster
#endif

static void na_sanitize_chars(char *s) {
    if (!s) return;
    for (; *s; ++s) {
        if (*s == '\t' || *s == '\r' || *s == '\n') *s = ' ';
    }
}

static int na_copy_err(const char *src, uint8_t *err, uint64_t err_cap) {
    if (!err || err_cap == 0) return 0;
    size_t n = src ? strlen(src) : 0;
    if (n >= (size_t)err_cap) n = (size_t)err_cap - 1;
    if (n > 0) memcpy(err, src, n);
    err[n] = 0;
    return (int)n;
}

static int na_get_cfstring(AudioDeviceID dev, AudioObjectPropertySelector sel,
                           char *out, size_t cap) {
    if (cap == 0) return 0;
    out[0] = 0;
    AudioObjectPropertyAddress addr = {
        sel, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain
    };
    CFStringRef s = NULL;
    UInt32 size = (UInt32)sizeof(s);
    if (AudioObjectGetPropertyData(dev, &addr, 0, NULL, &size, &s) != noErr || !s) return 0;
    int ok = CFStringGetCString(s, out, (CFIndex)cap, kCFStringEncodingUTF8) ? 1 : 0;
    CFRelease(s);
    if (!ok) out[0] = 0;
    return ok;
}

static Float64 na_device_rate(AudioDeviceID dev) {
    Float64 sr = 0.0;
    AudioObjectPropertyAddress addr = {
        kAudioDevicePropertyNominalSampleRate, kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyElementMain
    };
    UInt32 size = (UInt32)sizeof(sr);
    if (AudioObjectGetPropertyData(dev, &addr, 0, NULL, &size, &sr) != noErr) return 0.0;
    return sr;
}

static uint32_t na_device_channels(AudioDeviceID dev, int is_input) {
    AudioObjectPropertyScope scope = is_input ? kAudioDevicePropertyScopeInput
                                              : kAudioDevicePropertyScopeOutput;
    AudioObjectPropertyAddress addr = {
        kAudioDevicePropertyStreamConfiguration, scope, kAudioObjectPropertyElementMain
    };
    UInt32 size = 0;
    if (AudioObjectGetPropertyDataSize(dev, &addr, 0, NULL, &size) != noErr || size == 0) return 0;
    AudioBufferList *abl = (AudioBufferList *)malloc(size);
    if (!abl) return 0;
    if (AudioObjectGetPropertyData(dev, &addr, 0, NULL, &size, abl) != noErr) {
        free(abl);
        return 0;
    }
    uint32_t ch = 0;
    for (UInt32 i = 0; i < abl->mNumberBuffers; ++i) {
        ch += abl->mBuffers[i].mNumberChannels;
    }
    free(abl);
    return ch;
}

static int na_device_list(AudioDeviceID **out_devs, UInt32 *out_count) {
    *out_devs = NULL;
    *out_count = 0;
    AudioObjectPropertyAddress addr = {
        kAudioHardwarePropertyDevices, kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyElementMain
    };
    UInt32 size = 0;
    if (AudioObjectGetPropertyDataSize(kAudioObjectSystemObject, &addr, 0, NULL, &size) != noErr) {
        return 0;
    }
    if (size == 0) return 0;
    AudioDeviceID *devs = (AudioDeviceID *)malloc(size);
    if (!devs) return 0;
    if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &addr, 0, NULL, &size, devs) != noErr) {
        free(devs);
        return 0;
    }
    *out_devs = devs;
    *out_count = size / (UInt32)sizeof(AudioDeviceID);
    return 1;
}

static AudioDeviceID na_default_device(int flow) {
    AudioDeviceID dev = kAudioObjectUnknown;
    AudioObjectPropertyAddress addr = {
        flow == 0 ? kAudioHardwarePropertyDefaultOutputDevice
                  : kAudioHardwarePropertyDefaultInputDevice,
        kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain
    };
    UInt32 size = (UInt32)sizeof(dev);
    if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &addr, 0, NULL, &size, &dev) != noErr) {
        return kAudioObjectUnknown;
    }
    return dev;
}

static AudioDeviceID na_find_device_by_uid(const char *uid) {
    if (!uid || !uid[0]) return kAudioObjectUnknown;
    AudioDeviceID *devs = NULL;
    UInt32 count = 0;
    if (!na_device_list(&devs, &count)) return kAudioObjectUnknown;
    AudioDeviceID found = kAudioObjectUnknown;
    for (UInt32 i = 0; i < count; ++i) {
        char cur[512];
        if (!na_get_cfstring(devs[i], kAudioDevicePropertyDeviceUID, cur, sizeof(cur))) continue;
        if (strcmp(cur, uid) == 0) {
            found = devs[i];
            break;
        }
    }
    free(devs);
    return found;
}

static AudioDeviceID na_resolve_device(const char *uid, int flow) {
    if (uid && uid[0]) {
        AudioDeviceID found = na_find_device_by_uid(uid);
        if (found != kAudioObjectUnknown) return found;
    }
    return na_default_device(flow);
}

/* ------------------------------------------------------------------------- */
/* Enumeration                                                               */
/* ------------------------------------------------------------------------- */

int64_t na_enumerate(int32_t flow, uint8_t *out, uint64_t cap) {
    AudioDeviceID *devs = NULL;
    UInt32 count = 0;
    if (!na_device_list(&devs, &count)) return -1;

    int is_input = flow != 0;
    AudioDeviceID def = na_default_device(flow);

    int64_t needed = 0;
    int64_t result = -1;
    for (int pass = 0; pass < 2; ++pass) {
        char *dst = NULL;
        uint64_t at = 0;
        if (pass == 1) {
            if (out == NULL || cap < (uint64_t)needed + 1) {
                result = needed + 1;
                goto cleanup;
            }
            dst = (char *)out;
            dst[0] = 0;
        }
        for (UInt32 i = 0; i < count; ++i) {
            AudioDeviceID dev = devs[i];
            uint32_t ch = na_device_channels(dev, is_input);
            if (ch == 0) continue;
            char uid[512];
            char name[512];
            uid[0] = 0;
            name[0] = 0;
            if (!na_get_cfstring(dev, kAudioDevicePropertyDeviceUID, uid, sizeof(uid))) {
                snprintf(uid, sizeof(uid), "mac-device-%u", (unsigned)dev);
            }
            if (!na_get_cfstring(dev, kAudioObjectPropertyName, name, sizeof(name))) {
                if (!na_get_cfstring(dev, kAudioDevicePropertyDeviceNameCFString, name, sizeof(name))) {
                    snprintf(name, sizeof(name), "Audio Device %u", (unsigned)dev);
                }
            }
            na_sanitize_chars(uid);
            na_sanitize_chars(name);
            Float64 sr = na_device_rate(dev);
            uint32_t rate = (uint32_t)(sr > 0.0 ? sr + 0.5 : 0.0);
            int flags = (dev == def) ? 1 : 0;
            char line[1600];
            int n = snprintf(line, sizeof(line),
                             "%s\t%s\t%d\t%u\t%u\t32\t0\t1\t1\n",
                             uid, name, flags, (unsigned)rate, (unsigned)ch);
            if (n > 0) {
                if (pass == 0) {
                    needed += n;
                } else {
                    uint64_t avail = cap - at;
                    uint64_t copy = (uint64_t)n < avail ? (uint64_t)n : avail;
                    if (copy > 0) memcpy(dst + at, line, (size_t)copy);
                    at += copy;
                    if (at < cap) dst[at] = 0;
                    else dst[cap - 1] = 0;
                }
            }
        }
        if (pass == 1) result = (int64_t)at;
    }

cleanup:
    free(devs);
    return result;
}

/* ------------------------------------------------------------------------- */
/* Session                                                                   */
/* ------------------------------------------------------------------------- */

typedef struct NaRing {
    _Atomic uint64_t head;
    _Atomic uint64_t tail;
    _Atomic uint64_t dropped;
    float *buf;
    size_t cap; /* power of two */
} NaRing;

typedef struct NaSession {
    char *in_uid;
    char *out_uid;
    int want_in, want_out;
    int start_attempted;
    int started;

    _Atomic int32_t status;
    char err[512];
    pthread_mutex_t err_lock;

    uint32_t in_rate, in_ch, out_rate, out_ch;
    AudioDeviceID in_dev, out_dev;
    AudioUnit in_unit, out_unit;

    NaRing ring;
    float *in_convert_buf;
    AudioBufferList *in_abl;
    uint32_t in_max_frames;

    _Atomic(float *) play_buf;
    _Atomic size_t play_len;
    _Atomic int play_loop;
    _Atomic int play_mode;
    _Atomic int playing;
    _Atomic uint32_t restart_gen;
    float **retired;
    size_t retired_len;
    size_t retired_cap;

    /* Render callback thread only */
    uint64_t play_pos;
    uint32_t seen_gen;

    _Atomic uint64_t frames_captured;
    _Atomic uint64_t frames_played;
} NaSession;

static void na_set_error_msg(NaSession *s, const char *msg, int32_t code) {
    if (!s) return;
    pthread_mutex_lock(&s->err_lock);
    if (s->err[0] == 0 && msg) {
        snprintf(s->err, sizeof(s->err), "%s", msg);
    }
    pthread_mutex_unlock(&s->err_lock);
    int32_t zero = 0;
    int32_t want = code < 0 ? code : -1;
    atomic_compare_exchange_strong(&s->status, &zero, want);
}

static void na_set_os_error(NaSession *s, const char *where, OSStatus st) {
    char buf[512];
    snprintf(buf, sizeof(buf), "%s failed (osstatus=%d)", where, (int)st);
    na_set_error_msg(s, buf, st != 0 ? st : -1);
}

static inline void na_ring_push_one(NaRing *r, float v) {
    if (!r->buf || r->cap == 0) return;
    uint64_t cap = (uint64_t)r->cap;
    uint64_t mask = cap - 1u;
    uint64_t head = atomic_load_explicit(&r->head, memory_order_relaxed);
    uint64_t tail = atomic_load_explicit(&r->tail, memory_order_acquire);
    if (head - tail >= cap) {
        uint64_t new_tail = head - cap + 1u;
        if (atomic_compare_exchange_strong_explicit(&r->tail, &tail, new_tail,
                                                    memory_order_acq_rel,
                                                    memory_order_relaxed)) {
            atomic_fetch_add_explicit(&r->dropped, new_tail - tail, memory_order_relaxed);
        }
    }
    r->buf[head & mask] = v;
    atomic_store_explicit(&r->head, head + 1u, memory_order_release);
}

static void na_make_asbd(AudioStreamBasicDescription *asbd, double rate, uint32_t channels) {
    memset(asbd, 0, sizeof(*asbd));
    asbd->mSampleRate = rate;
    asbd->mFormatID = kAudioFormatLinearPCM;
    asbd->mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked;
    asbd->mBitsPerChannel = 32;
    asbd->mChannelsPerFrame = channels;
    asbd->mFramesPerPacket = 1;
    asbd->mBytesPerFrame = channels * 4u;
    asbd->mBytesPerPacket = channels * 4u;
}

static OSStatus na_input_cb(void *inRefCon, AudioUnitRenderActionFlags *ioActionFlags,
                            const AudioTimeStamp *inTimeStamp, UInt32 inBusNumber,
                            UInt32 inNumberFrames, AudioBufferList *ioData) {
    (void)inBusNumber;
    (void)ioData;
    NaSession *s = (NaSession *)inRefCon;
    if (!s || !s->in_unit || !s->in_abl || !s->in_convert_buf) return noErr;
    UInt32 frames = inNumberFrames;
    if (frames > s->in_max_frames) frames = s->in_max_frames;
    if (frames == 0) return noErr;
    AudioBufferList *abl = s->in_abl;
    abl->mNumberBuffers = 1;
    abl->mBuffers[0].mNumberChannels = s->in_ch;
    abl->mBuffers[0].mDataByteSize = frames * s->in_ch * 4u;
    abl->mBuffers[0].mData = s->in_convert_buf;
    OSStatus st = AudioUnitRender(s->in_unit, ioActionFlags, inTimeStamp, 1, frames, abl);
    if (st != noErr) return st;
    const float *inter = (const float *)s->in_convert_buf;
    uint32_t ch = s->in_ch > 0 ? s->in_ch : 1u;
    for (UInt32 i = 0; i < frames; ++i) {
        na_ring_push_one(&s->ring, inter[(size_t)i * ch]);
    }
    atomic_fetch_add_explicit(&s->frames_captured, (uint64_t)frames, memory_order_relaxed);
    return noErr;
}

static OSStatus na_render_cb(void *inRefCon, AudioUnitRenderActionFlags *ioActionFlags,
                             const AudioTimeStamp *inTimeStamp, UInt32 inBusNumber,
                             UInt32 inNumberFrames, AudioBufferList *ioData) {
    (void)ioActionFlags;
    (void)inTimeStamp;
    (void)inBusNumber;
    NaSession *s = (NaSession *)inRefCon;
    if (!s || !ioData) return noErr;
    uint32_t ch = s->out_ch > 0 ? s->out_ch : 1u;

    uint32_t gen = atomic_load_explicit(&s->restart_gen, memory_order_acquire);
    if (gen != s->seen_gen) {
        s->play_pos = 0;
        s->seen_gen = gen;
    }
    int playing = atomic_load_explicit(&s->playing, memory_order_acquire) != 0;
    float *pbuf = NULL;
    size_t plen = 0;
    int ploop = 0;
    int pmode = 0;
    if (playing) {
        pbuf = atomic_load_explicit(&s->play_buf, memory_order_acquire);
        plen = atomic_load_explicit(&s->play_len, memory_order_acquire);
        ploop = atomic_load_explicit(&s->play_loop, memory_order_relaxed);
        pmode = atomic_load_explicit(&s->play_mode, memory_order_relaxed);
    }
    uint64_t pos = s->play_pos;

    for (UInt32 b = 0; b < ioData->mNumberBuffers; ++b) {
        float *dst = (float *)ioData->mBuffers[b].mData;
        if (!dst) continue;
        for (UInt32 f = 0; f < inNumberFrames; ++f) {
            float mono = 0.0f;
            if (playing && pbuf && plen > 0) {
                if (pos < plen) {
                    mono = pbuf[pos];
                    pos += 1u;
                } else if (ploop) {
                    pos = 0;
                    mono = pbuf[0];
                    pos = 1;
                } else {
                    playing = 0;
                    mono = 0.0f;
                }
            }
            size_t base = (size_t)f * ch;
            for (uint32_t c = 0; c < ch; ++c) {
                float v = 0.0f;
                if (c == 0 && (pmode == 0 || pmode == 1)) v = mono;
                else if (c == 1 && (pmode == 0 || pmode == 2)) v = mono;
                dst[base + c] = v;
            }
        }
    }
    s->play_pos = pos;
    atomic_fetch_add_explicit(&s->frames_played, (uint64_t)inNumberFrames, memory_order_relaxed);
    return noErr;
}

static void na_dispose_units(NaSession *s) {
    if (s->in_unit) {
        AudioOutputUnitStop(s->in_unit);
        AudioUnitUninitialize(s->in_unit);
        AudioComponentInstanceDispose(s->in_unit);
        s->in_unit = NULL;
    }
    if (s->out_unit) {
        AudioOutputUnitStop(s->out_unit);
        AudioUnitUninitialize(s->out_unit);
        AudioComponentInstanceDispose(s->out_unit);
        s->out_unit = NULL;
    }
}

static int na_setup_input_unit(NaSession *s, AudioDeviceID dev) {
    AudioComponentDescription desc;
    memset(&desc, 0, sizeof(desc));
    desc.componentType = kAudioUnitType_Output;
    desc.componentSubType = kAudioUnitSubType_HALOutput;
    desc.componentManufacturer = kAudioUnitManufacturer_Apple;
    AudioComponent comp = AudioComponentFindNext(NULL, &desc);
    if (!comp) {
        na_set_error_msg(s, "open input device: HALOutput component not found", -1);
        return 0;
    }
    AudioUnit unit = NULL;
    OSStatus st = AudioComponentInstanceNew(comp, &unit);
    if (st != noErr || !unit) {
        na_set_error_msg(s, "open input device: AudioComponentInstanceNew failed", st);
        return 0;
    }
    s->in_unit = unit;

    UInt32 enable = 1;
    UInt32 disable = 0;
    st = AudioUnitSetProperty(unit, kAudioOutputUnitProperty_EnableIO,
                              kAudioUnitScope_Input, 1, &enable, sizeof(enable));
    if (st == noErr) {
        st = AudioUnitSetProperty(unit, kAudioOutputUnitProperty_EnableIO,
                                  kAudioUnitScope_Output, 0, &disable, sizeof(disable));
    }
    if (st == noErr) {
        st = AudioUnitSetProperty(unit, kAudioOutputUnitProperty_CurrentDevice,
                                  kAudioUnitScope_Global, 0, &dev, sizeof(dev));
    }
    if (st != noErr) {
        na_set_os_error(s, "open input device: configure AUHAL", st);
        return 0;
    }

    Float64 rate = na_device_rate(dev);
    uint32_t ch = na_device_channels(dev, 1);
    if (rate <= 0.0 || ch == 0) {
        na_set_error_msg(s, "open input device: invalid device format", -1);
        return 0;
    }
    AudioStreamBasicDescription asbd;
    na_make_asbd(&asbd, rate, ch);
    st = AudioUnitSetProperty(unit, kAudioUnitProperty_StreamFormat,
                              kAudioUnitScope_Output, 1, &asbd, sizeof(asbd));
    if (st != noErr) {
        na_set_os_error(s, "open input device: set stream format", st);
        return 0;
    }

    s->in_max_frames = 4096;
    s->in_convert_buf = (float *)malloc((size_t)s->in_max_frames * ch * sizeof(float));
    s->in_abl = (AudioBufferList *)malloc(sizeof(AudioBufferList));
    if (!s->in_convert_buf || !s->in_abl) {
        na_set_error_msg(s, "open input device: out of memory", -1);
        return 0;
    }
    s->in_abl->mNumberBuffers = 1;
    s->in_abl->mBuffers[0].mNumberChannels = ch;
    s->in_abl->mBuffers[0].mDataByteSize = s->in_max_frames * ch * 4u;
    s->in_abl->mBuffers[0].mData = s->in_convert_buf;

    AURenderCallbackStruct cb;
    cb.inputProc = na_input_cb;
    cb.inputProcRefCon = s;
    st = AudioUnitSetProperty(unit, kAudioOutputUnitProperty_SetInputCallback,
                              kAudioUnitScope_Global, 0, &cb, sizeof(cb));
    if (st != noErr) {
        na_set_os_error(s, "open input device: set input callback", st);
        return 0;
    }
    st = AudioUnitInitialize(unit);
    if (st != noErr) {
        na_set_os_error(s, "open input device: AudioUnitInitialize", st);
        return 0;
    }

    size_t cap = 1;
    size_t want = (size_t)rate * 4u + 64u;
    while (cap < want) cap <<= 1;
    if (!s->ring.buf) {
        s->ring.buf = (float *)malloc(cap * sizeof(float));
        if (!s->ring.buf) {
            na_set_error_msg(s, "open input device: out of memory (ring)", -1);
            return 0;
        }
        s->ring.cap = cap;
        atomic_store(&s->ring.head, 0u);
        atomic_store(&s->ring.tail, 0u);
        atomic_store(&s->ring.dropped, 0u);
    }

    s->in_dev = dev;
    s->in_rate = (uint32_t)(rate + 0.5);
    s->in_ch = ch;
    return 1;
}

static int na_setup_output_unit(NaSession *s, AudioDeviceID dev) {
    AudioComponentDescription desc;
    memset(&desc, 0, sizeof(desc));
    desc.componentType = kAudioUnitType_Output;
    desc.componentSubType = kAudioUnitSubType_HALOutput;
    desc.componentManufacturer = kAudioUnitManufacturer_Apple;
    AudioComponent comp = AudioComponentFindNext(NULL, &desc);
    if (!comp) {
        na_set_error_msg(s, "open output device: HALOutput component not found", -1);
        return 0;
    }
    AudioUnit unit = NULL;
    OSStatus st = AudioComponentInstanceNew(comp, &unit);
    if (st != noErr || !unit) {
        na_set_error_msg(s, "open output device: AudioComponentInstanceNew failed", st);
        return 0;
    }
    s->out_unit = unit;

    UInt32 enable = 1;
    UInt32 disable = 0;
    st = AudioUnitSetProperty(unit, kAudioOutputUnitProperty_EnableIO,
                              kAudioUnitScope_Input, 1, &disable, sizeof(disable));
    if (st == noErr) {
        st = AudioUnitSetProperty(unit, kAudioOutputUnitProperty_EnableIO,
                                  kAudioUnitScope_Output, 0, &enable, sizeof(enable));
    }
    if (st == noErr) {
        st = AudioUnitSetProperty(unit, kAudioOutputUnitProperty_CurrentDevice,
                                  kAudioUnitScope_Global, 0, &dev, sizeof(dev));
    }
    if (st != noErr) {
        na_set_os_error(s, "open output device: configure AUHAL", st);
        return 0;
    }

    Float64 rate = na_device_rate(dev);
    uint32_t ch = na_device_channels(dev, 0);
    if (rate <= 0.0 || ch == 0) {
        na_set_error_msg(s, "open output device: invalid device format", -1);
        return 0;
    }
    AudioStreamBasicDescription asbd;
    na_make_asbd(&asbd, rate, ch);
    st = AudioUnitSetProperty(unit, kAudioUnitProperty_StreamFormat,
                              kAudioUnitScope_Input, 0, &asbd, sizeof(asbd));
    if (st != noErr) {
        na_set_os_error(s, "open output device: set stream format", st);
        return 0;
    }

    AURenderCallbackStruct cb;
    cb.inputProc = na_render_cb;
    cb.inputProcRefCon = s;
    st = AudioUnitSetProperty(unit, kAudioUnitProperty_SetRenderCallback,
                              kAudioUnitScope_Input, 0, &cb, sizeof(cb));
    if (st != noErr) {
        na_set_os_error(s, "open output device: set render callback", st);
        return 0;
    }
    st = AudioUnitInitialize(unit);
    if (st != noErr) {
        na_set_os_error(s, "open output device: AudioUnitInitialize", st);
        return 0;
    }

    s->out_dev = dev;
    s->out_rate = (uint32_t)(rate + 0.5);
    s->out_ch = ch;
    return 1;
}

/* ------------------------------------------------------------------------- */
/* Public session API                                                        */
/* ------------------------------------------------------------------------- */

static char *na_strdup_utf8(const uint8_t *src, uint64_t len) {
    if (!src || len == 0) return NULL;
    char *s = (char *)malloc((size_t)len + 1);
    if (!s) return NULL;
    memcpy(s, src, (size_t)len);
    s[len] = 0;
    if (s[0] == 0) {
        free(s);
        return NULL;
    }
    return s;
}

uint64_t na_session_open(const uint8_t *input_id, uint64_t input_len, int32_t have_input,
                         const uint8_t *output_id, uint64_t output_len, int32_t have_output,
                         uint8_t *err, uint64_t err_cap) {
    if (err && err_cap > 0) err[0] = 0;
    NaSession *s = (NaSession *)calloc(1, sizeof(NaSession));
    if (!s) {
        na_copy_err("failed to allocate audio session", err, err_cap);
        return 0;
    }
    atomic_init(&s->status, 0);
    atomic_init(&s->playing, 0);
    atomic_init(&s->restart_gen, 0u);
    atomic_init(&s->play_buf, (float *)NULL);
    atomic_init(&s->play_len, (size_t)0);
    atomic_init(&s->play_loop, 0);
    atomic_init(&s->play_mode, 0);
    atomic_init(&s->frames_captured, (uint64_t)0);
    atomic_init(&s->frames_played, (uint64_t)0);
    pthread_mutex_init(&s->err_lock, NULL);
    s->want_in = have_input != 0;
    s->want_out = have_output != 0;
    if (s->want_in) s->in_uid = na_strdup_utf8(input_id, input_len);
    if (s->want_out) s->out_uid = na_strdup_utf8(output_id, output_len);
    return (uint64_t)(uintptr_t)s;
}

int32_t na_session_set_playback(uint64_t h, const float *samples, uint64_t n,
                                int32_t loop, int32_t mode) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (!s) return -1;
    if (atomic_load_explicit(&s->playing, memory_order_acquire) != 0) return -2;
    float *fresh = NULL;
    if (n > 0 && samples) {
        fresh = (float *)malloc((size_t)n * sizeof(float));
        if (!fresh) return -3;
        memcpy(fresh, samples, (size_t)n * sizeof(float));
    }
    if (atomic_load_explicit(&s->playing, memory_order_acquire) != 0) {
        free(fresh);
        return -2;
    }
    float *old = atomic_load_explicit(&s->play_buf, memory_order_relaxed);
    if (old) {
        if (s->retired_len == s->retired_cap) {
            size_t ncap = s->retired_cap ? s->retired_cap * 2u : 8u;
            float **grown = (float **)realloc(s->retired, ncap * sizeof(float *));
            if (grown) {
                s->retired = grown;
                s->retired_cap = ncap;
            }
        }
        if (s->retired_len < s->retired_cap) {
            s->retired[s->retired_len++] = old;
        }
        /* If the retired list could not grow we intentionally leak `old`
         * rather than free memory a callback might still be reading. */
    }
    atomic_store_explicit(&s->play_len, fresh ? (size_t)n : (size_t)0, memory_order_release);
    atomic_store_explicit(&s->play_loop, loop != 0 ? 1 : 0, memory_order_relaxed);
    atomic_store_explicit(&s->play_mode, mode, memory_order_relaxed);
    atomic_store_explicit(&s->play_buf, fresh, memory_order_release);
    atomic_fetch_add_explicit(&s->restart_gen, 1u, memory_order_release);
    return 0;
}

int32_t na_session_start(uint64_t h, uint8_t *err, uint64_t err_cap) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (err && err_cap > 0) err[0] = 0;
    if (!s) {
        na_copy_err("invalid audio session", err, err_cap);
        return -1;
    }
    if (s->start_attempted) {
        na_copy_err("audio session already started", err, err_cap);
        return -1;
    }
    s->start_attempted = 1;
    if (!s->want_in && !s->want_out) {
        na_set_error_msg(s, "audio session has no enabled streams", -1);
        goto fail;
    }
    if (s->want_in) {
        AudioDeviceID dev = na_resolve_device(s->in_uid, 1);
        if (dev == kAudioObjectUnknown) {
            na_set_error_msg(s, "open input device failed (no input device)", -1);
            goto fail;
        }
        if (!na_setup_input_unit(s, dev)) goto fail;
    }
    if (s->want_out) {
        AudioDeviceID dev = na_resolve_device(s->out_uid, 0);
        if (dev == kAudioObjectUnknown) {
            na_set_error_msg(s, "open output device failed (no output device)", -1);
            goto fail;
        }
        if (!na_setup_output_unit(s, dev)) goto fail;
    }
    if (s->in_unit) {
        OSStatus st = AudioOutputUnitStart(s->in_unit);
        if (st != noErr) {
            na_set_os_error(s, "IAudioClient::Start(capture)", st);
            goto fail;
        }
    }
    if (s->out_unit) {
        OSStatus st = AudioOutputUnitStart(s->out_unit);
        if (st != noErr) {
            na_set_os_error(s, "IAudioClient::Start(render)", st);
            goto fail;
        }
    }
    s->started = 1;
    return 0;

fail:
    {
        int32_t code = atomic_load(&s->status);
        if (code == 0) code = -1;
        char msg[512];
        pthread_mutex_lock(&s->err_lock);
        if (s->err[0] == 0) snprintf(s->err, sizeof(s->err), "audio session start failed");
        snprintf(msg, sizeof(msg), "%s", s->err);
        pthread_mutex_unlock(&s->err_lock);
        na_dispose_units(s);
        na_copy_err(msg, err, err_cap);
        return code;
    }
}

int32_t na_session_set_playing(uint64_t h, int32_t on) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (!s) return -1;
    if (on) {
        int32_t zero = 0;
        if (atomic_compare_exchange_strong(&s->playing, &zero, 1)) {
            atomic_fetch_add_explicit(&s->restart_gen, 1u, memory_order_release);
        }
    } else {
        atomic_store_explicit(&s->playing, 0, memory_order_release);
    }
    return 0;
}

int64_t na_session_read(uint64_t h, float *out, uint64_t out_len) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (!s) return -1;
    if (!s->want_in || !out || out_len == 0) return 0;
    int64_t status = (int64_t)atomic_load_explicit(&s->status, memory_order_acquire);
    NaRing *r = &s->ring;
    if (!r->buf || r->cap == 0) return status < 0 ? status : 0;
    uint64_t cap = (uint64_t)r->cap;
    uint64_t mask = cap - 1u;
    uint64_t total = 0;
    while (total < out_len) {
        uint64_t tail = atomic_load_explicit(&r->tail, memory_order_relaxed);
        uint64_t head = atomic_load_explicit(&r->head, memory_order_acquire);
        if (head <= tail) break;
        uint64_t avail = head - tail;
        uint64_t want = out_len - total;
        if (want > avail) want = avail;
        for (uint64_t i = 0; i < want; ++i) {
            out[total + i] = r->buf[(tail + i) & mask];
        }
        if (atomic_compare_exchange_strong_explicit(&r->tail, &tail, tail + want,
                                                    memory_order_acq_rel,
                                                    memory_order_relaxed)) {
            total += want;
        }
    }
    if (status < 0) return status;
    return (int64_t)total;
}

int32_t na_session_status(uint64_t h) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (!s) return -1;
    return (int32_t)atomic_load_explicit(&s->status, memory_order_acquire);
}

int64_t na_session_error(uint64_t h, uint8_t *out, uint64_t cap) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (!s || !out || cap == 0) return 0;
    pthread_mutex_lock(&s->err_lock);
    size_t n = strlen(s->err);
    if (n >= (size_t)cap) n = (size_t)cap - 1;
    if (n > 0) memcpy(out, s->err, n);
    out[n] = 0;
    pthread_mutex_unlock(&s->err_lock);
    return (int64_t)n;
}

uint32_t na_session_input_rate(uint64_t h) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    return s ? s->in_rate : 0;
}
uint32_t na_session_input_channels(uint64_t h) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    return s ? s->in_ch : 0;
}
uint32_t na_session_output_rate(uint64_t h) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    return s ? s->out_rate : 0;
}
uint32_t na_session_output_channels(uint64_t h) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    return s ? s->out_ch : 0;
}
uint64_t na_session_frames_captured(uint64_t h) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    return s ? atomic_load_explicit(&s->frames_captured, memory_order_relaxed) : 0;
}
uint64_t na_session_frames_played(uint64_t h) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    return s ? atomic_load_explicit(&s->frames_played, memory_order_relaxed) : 0;
}
uint64_t na_session_dropped(uint64_t h) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (!s) return 0;
    return atomic_load_explicit(&s->ring.dropped, memory_order_relaxed);
}

void na_session_stop(uint64_t h) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (!s) return;
    atomic_store_explicit(&s->playing, 0, memory_order_release);
    na_dispose_units(s);
    s->started = 0;
    if (s->ring.buf) {
        free(s->ring.buf);
        s->ring.buf = NULL;
        s->ring.cap = 0;
    }
    free(s->in_convert_buf);
    s->in_convert_buf = NULL;
    free(s->in_abl);
    s->in_abl = NULL;
}

void na_session_close(uint64_t h) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (!s) return;
    na_session_stop(h);
    float *pb = atomic_load(&s->play_buf);
    free(pb);
    for (size_t i = 0; i < s->retired_len; ++i) free(s->retired[i]);
    free(s->retired);
    free(s->in_uid);
    free(s->out_uid);
    pthread_mutex_destroy(&s->err_lock);
    free(s);
}

static int64_t na_run_osascript_path(const char *cmd, uint8_t *out, uint64_t cap) {
    if (!out || cap == 0) return -1;
    out[0] = 0;
    FILE *fp = popen(cmd, "r");
    if (!fp) return -1;
    size_t n = fread(out, 1, (size_t)cap - 1, fp);
    int rc = pclose(fp);
    if (rc != 0 || n == 0) {
        out[0] = 0;
        return 0;
    }
    while (n > 0 && (out[n - 1] == '\n' || out[n - 1] == '\r')) {
        n--;
    }
    out[n] = 0;
    return (int64_t)n;
}

int64_t na_dialog_open_csv(uint8_t *out, uint64_t cap) {
    return na_run_osascript_path(
        "osascript -e 'POSIX path of (choose file of type {\"csv\"} with prompt \"Messung importieren\")' 2>/dev/null",
        out, cap);
}

int64_t na_dialog_save_csv(const uint8_t *default_name, uint64_t default_name_len,
                           uint8_t *out, uint64_t cap) {
    char safe[256];
    size_t j = 0;
    if (default_name && default_name_len > 0) {
        for (uint64_t i = 0; i < default_name_len && j + 1 < sizeof(safe); i++) {
            char c = (char)default_name[i];
            if ((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
                (c >= '0' && c <= '9') || c == '_' || c == '-' || c == '.') {
                safe[j++] = c;
            }
        }
    }
    if (j == 0) {
        memcpy(safe, "measurement.csv", 16);
    } else {
        safe[j] = 0;
    }
    char cmd[512];
    snprintf(cmd, sizeof(cmd),
             "osascript -e 'POSIX path of (choose file name with prompt \"Messung exportieren\" default name \"%s\")' 2>/dev/null",
             safe);
    return na_run_osascript_path(cmd, out, cap);
}

/* No-op stubs for Windows-only titlebar symbols referenced by main.blood. */
uint64_t blood_win_hwnd_for_host(uint64_t host) {
    (void)host;
    return 0;
}

uint32_t blood_win_set_titlebar(uint64_t hwnd, float height_pt, uint32_t flags,
                                const float *rects, uint32_t rect_count) {
    (void)hwnd;
    (void)height_pt;
    (void)flags;
    (void)rects;
    (void)rect_count;
    return 0;
}
