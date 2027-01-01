/*
 * native_audio_win.c - Production WASAPI shared-mode helper for Silent Room EQ.
 *
 * Plain C (C17/C23), no C++, no ATL, no dependencies beyond the Windows SDK.
 * Implements the `na_*` C ABI declared in native_audio.h:
 *   - endpoint enumeration with real names / endpoint IDs / mix formats
 *   - full-duplex (or capture-only / render-only) event-driven shared-mode
 *     sessions at each device's mix format (f32 / i16 / i24 / i32 / u16)
 *   - mono f32 capture ring buffer (4 s, drops oldest on overflow)
 *   - mono f32 playback buffer with Both/Left/Right channel routing,
 *     loop or one-shot playback, and an atomic `playing` flag for instant
 *     stop (renders silence within one WASAPI period).
 *
 * Hardening notes:
 *   - playback position / restart generation are owned by the render thread;
 *     the caller only flips atomics (`playing`, `restart_gen`).
 *   - playback buffer replacement is serialized with the render fill through
 *     a CRITICAL_SECTION so a buffer can never be freed while being read.
 *   - capture ring access is serialized through a CRITICAL_SECTION.
 *   - worker thread errors are reported under a lock and surfaced through
 *     na_session_status / na_session_read / na_session_start.
 *   - if a worker thread refuses to join within 3 s, the session is marked
 *     leaked and `na_session_close` refuses to free memory still in use.
 */
#define COBJMACROS
#define INITGUID
#define WIN32_LEAN_AND_MEAN
#define UNICODE
#define _UNICODE
#include <windows.h>
#include <commdlg.h>
#include <objbase.h>
#include <mmdeviceapi.h>
#include <audioclient.h>
#include <functiondiscoverykeys_devpkey.h>
#include <mmreg.h>
#include <avrt.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>

#include "native_audio.h"

/* CLSIDs / IIDs are only declared (not defined) for plain C by the SDK
 * headers, and uuid.lib does not export them. Define them here. */
DEFINE_GUID(NA_CLSID_MMDeviceEnumerator, 0xbcde0395, 0xe52f, 0x467c, 0x8e, 0x3d, 0xc4, 0x57, 0x92, 0x91, 0x69, 0x2e);
DEFINE_GUID(NA_IID_IMMDeviceEnumerator, 0xa95664d2, 0x9614, 0x4f35, 0xa7, 0x46, 0xde, 0x8d, 0xb6, 0x36, 0x17, 0xe6);
DEFINE_GUID(NA_IID_IAudioClient, 0x1cb9ad4c, 0xdbfa, 0x4c32, 0xb1, 0x78, 0xc2, 0xf5, 0x68, 0xa7, 0x03, 0xb2);
DEFINE_GUID(NA_IID_IAudioRenderClient, 0xf294acfc, 0x3146, 0x4483, 0xa7, 0xbf, 0xad, 0xdc, 0xa7, 0xc2, 0x60, 0xe2);
DEFINE_GUID(NA_IID_IAudioCaptureClient, 0xc8adbd64, 0xe71e, 0x48a0, 0xa4, 0xde, 0x18, 0x5c, 0x39, 0x5c, 0xd3, 0x17);

#define CLSID_MMDeviceEnumerator NA_CLSID_MMDeviceEnumerator
#define IID_IMMDeviceEnumerator NA_IID_IMMDeviceEnumerator
#define IID_IAudioClient NA_IID_IAudioClient
#define IID_IAudioRenderClient NA_IID_IAudioRenderClient
#define IID_IAudioCaptureClient NA_IID_IAudioCaptureClient

/* ------------------------------------------------------------------------- */
/* Small helpers                                                             */
/* ------------------------------------------------------------------------- */

static void na_utf8_from_wide(const wchar_t *w, char *out, int out_cap) {
    if (!out || out_cap <= 0) return;
    out[0] = 0;
    if (!w) return;
    WideCharToMultiByte(CP_UTF8, 0, w, -1, out, out_cap, NULL, NULL);
    out[out_cap - 1] = 0;
}

static void na_sanitize(char *s) {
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

static int na_prop_name(IMMDevice *dev, char *out, int out_cap) {
    IPropertyStore *store = NULL;
    out[0] = 0;
    HRESULT hr = IMMDevice_OpenPropertyStore(dev, STGM_READ, &store);
    if (FAILED(hr) || !store) return 0;
    PROPVARIANT pv;
    PropVariantInit(&pv);
    hr = IPropertyStore_GetValue(store, &PKEY_Device_FriendlyName, &pv);
    int ok = 0;
    if (SUCCEEDED(hr) && pv.vt == VT_LPWSTR && pv.pwszVal) {
        na_utf8_from_wide(pv.pwszVal, out, out_cap);
        ok = 1;
    }
    PropVariantClear(&pv);
    if (!ok) {
        PropVariantInit(&pv);
        hr = IPropertyStore_GetValue(store, &PKEY_Device_DeviceDesc, &pv);
        if (SUCCEEDED(hr) && pv.vt == VT_LPWSTR && pv.pwszVal) {
            na_utf8_from_wide(pv.pwszVal, out, out_cap);
            ok = 1;
        }
        PropVariantClear(&pv);
    }
    IPropertyStore_Release(store);
    return ok;
}

/* Sample kinds used by the WASAPI mix format conversion. */
enum {
    NA_FMT_F32 = 0,
    NA_FMT_I16 = 1,
    NA_FMT_I24 = 2,
    NA_FMT_I32 = 3,
    NA_FMT_U16 = 4
};

typedef struct NaFormat {
    int kind;
    uint16_t channels;
    uint32_t rate;
    uint16_t block_align;
    uint16_t bits;
} NaFormat;

static int na_classify_format(const WAVEFORMATEX *fmt, NaFormat *out) {
    memset(out, 0, sizeof(*out));
    if (!fmt) return 0;
    out->channels = fmt->nChannels;
    out->rate = fmt->nSamplesPerSec;
    out->block_align = fmt->nBlockAlign;
    out->bits = fmt->wBitsPerSample;
    if (out->channels == 0 || out->rate == 0) return 0;

    int is_float = (fmt->wFormatTag == WAVE_FORMAT_IEEE_FLOAT);
    int is_pcm = (fmt->wFormatTag == WAVE_FORMAT_PCM);
    if (fmt->wFormatTag == WAVE_FORMAT_EXTENSIBLE && fmt->cbSize >= 22) {
        const WAVEFORMATEXTENSIBLE *ext = (const WAVEFORMATEXTENSIBLE *)fmt;
        is_float = (ext->SubFormat.Data1 == 3);
        is_pcm = (ext->SubFormat.Data1 == 1);
    }
    if (is_float && fmt->wBitsPerSample == 32) out->kind = NA_FMT_F32;
    else if (is_pcm && fmt->wBitsPerSample == 16) out->kind = NA_FMT_I16;
    else if (is_pcm && fmt->wBitsPerSample == 24) out->kind = NA_FMT_I24;
    else if (is_pcm && fmt->wBitsPerSample == 32) out->kind = NA_FMT_I32;
    else if (is_pcm && fmt->wBitsPerSample == 8) return 0; /* not a mix format */
    else return 0;
    if (out->block_align == 0) {
        out->block_align = (uint16_t)(out->channels * (out->bits / 8u));
    }
    if (out->block_align == 0) return 0;
    return 1;
}

static inline float na_clamp1(float v) {
    /* NaN -> 0, clamp to [-1, 1]. */
    if (!(v == v)) return 0.0f;
    if (v > 1.0f) return 1.0f;
    if (v < -1.0f) return -1.0f;
    return v;
}

static inline void na_store_frame_sample(uint8_t *base, const NaFormat *wf,
                                         size_t idx, float v) {
    v = na_clamp1(v);
    switch (wf->kind) {
        case NA_FMT_F32:
            ((float *)base)[idx] = v;
            break;
        case NA_FMT_I16:
            ((int16_t *)base)[idx] = (int16_t)(v * 32767.0f);
            break;
        case NA_FMT_I24: {
            int32_t x = (int32_t)(v * 8388607.0f);
            uint8_t *p = base + idx * 3u;
            p[0] = (uint8_t)(x & 0xFF);
            p[1] = (uint8_t)((x >> 8) & 0xFF);
            p[2] = (uint8_t)((x >> 16) & 0xFF);
            break;
        }
        case NA_FMT_I32:
            ((int32_t *)base)[idx] = (int32_t)((double)v * 2147483647.0);
            break;
        case NA_FMT_U16:
            ((uint16_t *)base)[idx] = (uint16_t)(v * 32767.0f + 32768.0f);
            break;
        default:
            break;
    }
}

/* ------------------------------------------------------------------------- */
/* Enumeration                                                               */
/* ------------------------------------------------------------------------- */

static void na_mix_format(IMMDevice *dev, UINT32 *sr, UINT16 *ch, UINT16 *bits,
                          UINT16 *tag, int *is_float) {
    *sr = 0; *ch = 0; *bits = 0; *tag = 0; *is_float = 0;
    IAudioClient *ac = NULL;
    HRESULT hr = IMMDevice_Activate(dev, &IID_IAudioClient, CLSCTX_ALL, NULL, (void **)&ac);
    if (FAILED(hr) || !ac) return;
    WAVEFORMATEX *fmt = NULL;
    hr = IAudioClient_GetMixFormat(ac, &fmt);
    if (SUCCEEDED(hr) && fmt) {
        *sr = fmt->nSamplesPerSec;
        *ch = fmt->nChannels;
        *bits = fmt->wBitsPerSample;
        *tag = fmt->wFormatTag;
        *is_float = (fmt->wFormatTag == WAVE_FORMAT_IEEE_FLOAT);
        if (fmt->wFormatTag == WAVE_FORMAT_EXTENSIBLE && fmt->cbSize >= 22) {
            WAVEFORMATEXTENSIBLE *ext = (WAVEFORMATEXTENSIBLE *)fmt;
            *is_float = (ext->SubFormat.Data1 == 3);
        }
        CoTaskMemFree(fmt);
    }
    IAudioClient_Release(ac);
}

int64_t na_enumerate(int32_t flow, uint8_t *out, uint64_t cap) {
    int64_t result = -1;
    HRESULT hr = CoInitializeEx(NULL, COINIT_MULTITHREADED);
    int did_init = SUCCEEDED(hr);

    IMMDeviceEnumerator *en = NULL;
    IMMDeviceCollection *coll = NULL;
    IMMDevice *def_console = NULL, *def_mm = NULL, *def_comm = NULL;
    LPWSTR id_console = NULL, id_mm = NULL, id_comm = NULL;

    hr = CoCreateInstance(&CLSID_MMDeviceEnumerator, NULL, CLSCTX_ALL,
                          &IID_IMMDeviceEnumerator, (void **)&en);
    if (FAILED(hr) || !en) goto cleanup;

    EDataFlow df = flow == 0 ? eRender : eCapture;
    hr = IMMDeviceEnumerator_EnumAudioEndpoints(en, df, DEVICE_STATE_ACTIVE, &coll);
    if (FAILED(hr) || !coll) goto cleanup;

    if (SUCCEEDED(IMMDeviceEnumerator_GetDefaultAudioEndpoint(en, df, eConsole, &def_console)) && def_console)
        IMMDevice_GetId(def_console, &id_console);
    if (SUCCEEDED(IMMDeviceEnumerator_GetDefaultAudioEndpoint(en, df, eMultimedia, &def_mm)) && def_mm)
        IMMDevice_GetId(def_mm, &id_mm);
    if (SUCCEEDED(IMMDeviceEnumerator_GetDefaultAudioEndpoint(en, df, eCommunications, &def_comm)) && def_comm)
        IMMDevice_GetId(def_comm, &id_comm);

    UINT32 count = 0;
    IMMDeviceCollection_GetCount(coll, &count);

    int64_t needed = 0;
    for (UINT32 pass = 0; pass < 2; ++pass) {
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
        for (UINT32 i = 0; i < count; ++i) {
            IMMDevice *dev = NULL;
            if (FAILED(IMMDeviceCollection_Item(coll, i, &dev)) || !dev) continue;
            DWORD state = 0;
            IMMDevice_GetState(dev, &state);
            LPWSTR id = NULL;
            IMMDevice_GetId(dev, &id);
            char id_utf8[1024];
            char name[1024];
            id_utf8[0] = 0;
            name[0] = 0;
            if (id) na_utf8_from_wide(id, id_utf8, (int)sizeof(id_utf8));
            na_sanitize(id_utf8);
            na_prop_name(dev, name, (int)sizeof(name));
            na_sanitize(name);
            int flags = 0;
            if (id && id_console && wcscmp(id, id_console) == 0) flags |= 1;
            if (id && id_mm && wcscmp(id, id_mm) == 0) flags |= 2;
            if (id && id_comm && wcscmp(id, id_comm) == 0) flags |= 4;
            UINT32 sr = 0;
            UINT16 ch = 0, bits = 0, tag = 0;
            int is_float = 0;
            na_mix_format(dev, &sr, &ch, &bits, &tag, &is_float);
            char line[2400];
            int n = snprintf(line, sizeof(line), "%s\t%s\t%d\t%u\t%u\t%u\t%u\t%d\t%lu\n",
                             id_utf8, name, flags, (unsigned)sr, (unsigned)ch,
                             (unsigned)bits, (unsigned)tag, is_float, (unsigned long)state);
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
            if (id) CoTaskMemFree(id);
            IMMDevice_Release(dev);
        }
        if (pass == 1) result = (int64_t)at;
    }

cleanup:
    if (id_console) CoTaskMemFree(id_console);
    if (id_mm) CoTaskMemFree(id_mm);
    if (id_comm) CoTaskMemFree(id_comm);
    if (def_console) IMMDevice_Release(def_console);
    if (def_mm) IMMDevice_Release(def_mm);
    if (def_comm) IMMDevice_Release(def_comm);
    if (coll) IMMDeviceCollection_Release(coll);
    if (en) IMMDeviceEnumerator_Release(en);
    if (did_init) CoUninitialize();
    return result;
}

/* ------------------------------------------------------------------------- */
/* Session                                                                   */
/* ------------------------------------------------------------------------- */

typedef struct NaRing {
    CRITICAL_SECTION lock;
    float *buf;
    size_t cap;
    size_t head;
    size_t count;
    uint64_t dropped;
} NaRing;

typedef struct NaSession {
    wchar_t *in_id;
    wchar_t *out_id;
    int want_in, want_out;
    int start_attempted;
    int leaked;

    float *play_buf;
    size_t play_len;
    int play_loop;
    int play_mode;
    CRITICAL_SECTION play_lock;

    volatile LONG stop;
    volatile LONG playing;
    volatile LONG status;
    volatile LONG restart_gen;

    HANDLE in_thread, out_thread;
    HANDLE in_ready, out_ready;
    volatile LONG in_ok, out_ok;

    char err[512];
    CRITICAL_SECTION err_lock;

    uint32_t in_rate, in_ch, out_rate, out_ch;
    NaRing ring;
    volatile LONG64 frames_captured;
    volatile LONG64 frames_played;
} NaSession;

static void na_session_set_error_msg(NaSession *s, const char *msg, int32_t code) {
    EnterCriticalSection(&s->err_lock);
    if (s->err[0] == 0) {
        if (msg) snprintf(s->err, sizeof(s->err), "%s", msg);
    }
    LeaveCriticalSection(&s->err_lock);
    LONG want = code < 0 ? (LONG)code : -1L;
    InterlockedCompareExchange(&s->status, want, 0);
}

static void na_session_set_error(NaSession *s, const char *where, HRESULT hr) {
    char buf[512];
    if (hr < 0) {
        snprintf(buf, sizeof(buf), "%s failed (hr=0x%08lx)", where, (unsigned long)hr);
    } else {
        snprintf(buf, sizeof(buf), "%s failed", where);
    }
    na_session_set_error_msg(s, buf, hr < 0 ? (int32_t)hr : -1);
}

static void na_ring_push(NaSession *s, const float *xs, size_t n) {
    if (!xs || n == 0) return;
    NaRing *r = &s->ring;
    EnterCriticalSection(&r->lock);
    if (r->buf && r->cap > 0) {
        if (n >= r->cap) {
            r->dropped += r->count + (n - r->cap);
            memcpy(r->buf, xs + (n - r->cap), r->cap * sizeof(float));
            r->head = 0;
            r->count = r->cap;
        } else {
            if (r->count + n > r->cap) {
                size_t overflow = r->count + n - r->cap;
                r->head = (r->head + overflow) % r->cap;
                r->count -= overflow;
                r->dropped += overflow;
            }
            size_t tail = (r->head + r->count) % r->cap;
            size_t first = r->cap - tail;
            if (first > n) first = n;
            memcpy(r->buf + tail, xs, first * sizeof(float));
            if (n > first) memcpy(r->buf, xs + first, (n - first) * sizeof(float));
            r->count += n;
        }
    }
    LeaveCriticalSection(&r->lock);
}

/* Convert a UTF-8 endpoint id (not NUL-terminated) into a freshly allocated
 * UTF-16 string. Returns NULL for empty input (=> system default). Sets
 * *oom = 1 if allocation failed. */
static wchar_t *na_utf8_to_wide_dup(const uint8_t *u8, uint64_t len, int *oom) {
    *oom = 0;
    if (!u8 || len == 0 || u8[0] == 0) return NULL;
    char *tmp = (char *)malloc((size_t)len + 1);
    if (!tmp) { *oom = 1; return NULL; }
    memcpy(tmp, u8, (size_t)len);
    tmp[len] = 0;
    int wlen = MultiByteToWideChar(CP_UTF8, 0, tmp, -1, NULL, 0);
    if (wlen <= 0) { free(tmp); return NULL; }
    wchar_t *w = (wchar_t *)malloc((size_t)wlen * sizeof(wchar_t));
    if (!w) { free(tmp); *oom = 1; return NULL; }
    MultiByteToWideChar(CP_UTF8, 0, tmp, -1, w, wlen);
    free(tmp);
    if (w[0] == 0) { free(w); return NULL; }
    return w;
}

static void na_open_endpoint(IMMDeviceEnumerator *en, EDataFlow flow, const wchar_t *id,
                             IAudioClient **out_ac, WAVEFORMATEX **out_fmt,
                             IMMDevice **out_dev, HRESULT *out_hr) {
    *out_ac = NULL; *out_fmt = NULL; *out_dev = NULL;
    IMMDevice *dev = NULL;
    HRESULT hr;
    if (id && id[0]) {
        hr = IMMDeviceEnumerator_GetDevice(en, id, &dev);
    } else {
        hr = IMMDeviceEnumerator_GetDefaultAudioEndpoint(en, flow, eConsole, &dev);
    }
    if (FAILED(hr) || !dev) { *out_hr = hr; return; }
    IAudioClient *ac = NULL;
    hr = IMMDevice_Activate(dev, &IID_IAudioClient, CLSCTX_ALL, NULL, (void **)&ac);
    if (FAILED(hr) || !ac) {
        IMMDevice_Release(dev);
        *out_hr = hr;
        return;
    }
    WAVEFORMATEX *fmt = NULL;
    hr = IAudioClient_GetMixFormat(ac, &fmt);
    if (FAILED(hr) || !fmt) {
        IAudioClient_Release(ac);
        IMMDevice_Release(dev);
        *out_hr = hr;
        return;
    }
    *out_ac = ac;
    *out_fmt = fmt;
    *out_dev = dev;
    *out_hr = S_OK;
}

static DWORD WINAPI na_capture_thread(LPVOID arg) {
    NaSession *s = (NaSession *)arg;
    HRESULT hr = CoInitializeEx(NULL, COINIT_MULTITHREADED);
    int did_init = SUCCEEDED(hr);

    IAudioClient *ac = NULL;
    IAudioCaptureClient *cap = NULL;
    WAVEFORMATEX *fmt = NULL;
    IMMDevice *dev = NULL;
    IMMDeviceEnumerator *en = NULL;
    HANDLE ev = NULL;
    DWORD task_idx = 0;
    HANDLE mmcss = NULL;
    float *tmp = NULL;
    int started = 0;
    int ok = 0;

    hr = CoCreateInstance(&CLSID_MMDeviceEnumerator, NULL, CLSCTX_ALL,
                          &IID_IMMDeviceEnumerator, (void **)&en);
    if (FAILED(hr) || !en) { na_session_set_error(s, "capture CoCreateInstance", hr); goto done; }

    na_open_endpoint(en, eCapture, s->in_id, &ac, &fmt, &dev, &hr);
    if (FAILED(hr) || !ac) { na_session_set_error(s, "open input device", hr); goto done; }

    NaFormat wf;
    if (!na_classify_format(fmt, &wf)) {
        na_session_set_error_msg(s, "unsupported input mix format", -2);
        goto done;
    }
    s->in_rate = wf.rate;
    s->in_ch = wf.channels;

    ev = CreateEventW(NULL, FALSE, FALSE, NULL);
    if (!ev) { na_session_set_error(s, "CreateEvent(capture)", E_OUTOFMEMORY); goto done; }

    hr = IAudioClient_Initialize(ac, AUDCLNT_SHAREMODE_SHARED,
                                 AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                                 1000000, 0, fmt, NULL);
    if (FAILED(hr)) { na_session_set_error(s, "IAudioClient::Initialize(capture)", hr); goto done; }
    hr = IAudioClient_SetEventHandle(ac, ev);
    if (FAILED(hr)) { na_session_set_error(s, "SetEventHandle(capture)", hr); goto done; }
    hr = IAudioClient_GetService(ac, &IID_IAudioCaptureClient, (void **)&cap);
    if (FAILED(hr) || !cap) { na_session_set_error(s, "GetService(capture)", hr); goto done; }

    UINT32 buf_frames = 0;
    hr = IAudioClient_GetBufferSize(ac, &buf_frames);
    if (FAILED(hr) || buf_frames == 0) {
        na_session_set_error(s, "GetBufferSize(capture)", hr);
        goto done;
    }

    size_t ring_cap = (size_t)wf.rate * 4u + 64u;
    s->ring.buf = (float *)malloc(ring_cap * sizeof(float));
    if (!s->ring.buf) { na_session_set_error(s, "malloc(ring)", E_OUTOFMEMORY); goto done; }
    s->ring.cap = ring_cap;
    s->ring.head = 0;
    s->ring.count = 0;
    s->ring.dropped = 0;

    tmp = (float *)malloc((size_t)buf_frames * sizeof(float));
    if (!tmp) { na_session_set_error(s, "malloc(capture tmp)", E_OUTOFMEMORY); goto done; }

    hr = IAudioClient_Start(ac);
    if (FAILED(hr)) { na_session_set_error(s, "IAudioClient::Start(capture)", hr); goto done; }
    started = 1;

    mmcss = AvSetMmThreadCharacteristicsW(L"Pro Audio", &task_idx);
    ok = 1;
    InterlockedExchange(&s->in_ok, 1);
    if (s->in_ready) SetEvent(s->in_ready);

    while (InterlockedCompareExchange(&s->stop, 0, 0) == 0) {
        DWORD w = WaitForSingleObject(ev, 100);
        if (w != WAIT_OBJECT_0) continue;
        int failed = 0;
        for (;;) {
            UINT32 packet = 0;
            hr = IAudioCaptureClient_GetNextPacketSize(cap, &packet);
            if (FAILED(hr)) { na_session_set_error(s, "GetNextPacketSize(capture)", hr); failed = 1; break; }
            if (packet == 0) break;
            BYTE *data = NULL;
            UINT32 frames = 0;
            DWORD flags = 0;
            hr = IAudioCaptureClient_GetBuffer(cap, &data, &frames, &flags, NULL, NULL);
            if (FAILED(hr)) { na_session_set_error(s, "IAudioCaptureClient::GetBuffer", hr); failed = 1; break; }
            size_t done = 0;
            while (done < frames) {
                size_t chunk = (size_t)frames - done;
                if (chunk > (size_t)buf_frames) chunk = (size_t)buf_frames;
                for (size_t i = 0; i < chunk; ++i) {
                    size_t fi = done + i;
                    float v = 0.0f;
                    if (flags & AUDCLNT_BUFFERFLAGS_SILENT) {
                        v = 0.0f;
                    } else if (data) {
                        switch (wf.kind) {
                            case NA_FMT_F32:
                                v = ((const float *)data)[fi * wf.channels];
                                break;
                            case NA_FMT_I16:
                                v = (float)(((const int16_t *)data)[fi * wf.channels]) / 32768.0f;
                                break;
                            case NA_FMT_I24: {
                                const uint8_t *p = data + (fi * wf.channels) * 3u;
                                int32_t x = (int32_t)((uint32_t)p[0] | ((uint32_t)p[1] << 8) | ((uint32_t)p[2] << 16));
                                if (x & 0x800000) x |= ~0xFFFFFF;
                                v = (float)x / 8388608.0f;
                                break;
                            }
                            case NA_FMT_I32:
                                v = (float)((double)((const int32_t *)data)[fi * wf.channels] / 2147483648.0);
                                break;
                            case NA_FMT_U16:
                                v = ((float)((const uint16_t *)data)[fi * wf.channels] - 32768.0f) / 32768.0f;
                                break;
                            default:
                                v = 0.0f;
                                break;
                        }
                    }
                    tmp[i] = v;
                }
                na_ring_push(s, tmp, chunk);
                done += chunk;
            }
            InterlockedExchangeAdd64(&s->frames_captured, (LONG64)frames);
            hr = IAudioCaptureClient_ReleaseBuffer(cap, frames);
            if (FAILED(hr)) { na_session_set_error(s, "IAudioCaptureClient::ReleaseBuffer", hr); failed = 1; break; }
        }
        if (failed) break;
    }

done:
    if (!ok && s->in_ready) {
        InterlockedExchange(&s->in_ok, 0);
        SetEvent(s->in_ready);
    }
    if (started && ac) IAudioClient_Stop(ac);
    if (mmcss) AvRevertMmThreadCharacteristics(mmcss);
    free(tmp);
    if (cap) IAudioCaptureClient_Release(cap);
    if (ac) IAudioClient_Release(ac);
    if (fmt) CoTaskMemFree(fmt);
    if (dev) IMMDevice_Release(dev);
    if (ev) CloseHandle(ev);
    if (en) IMMDeviceEnumerator_Release(en);
    if (did_init) CoUninitialize();
    return 0;
}

static DWORD WINAPI na_render_thread(LPVOID arg) {
    NaSession *s = (NaSession *)arg;
    HRESULT hr = CoInitializeEx(NULL, COINIT_MULTITHREADED);
    int did_init = SUCCEEDED(hr);

    IAudioClient *ac = NULL;
    IAudioRenderClient *rend = NULL;
    WAVEFORMATEX *fmt = NULL;
    IMMDevice *dev = NULL;
    IMMDeviceEnumerator *en = NULL;
    HANDLE ev = NULL;
    DWORD task_idx = 0;
    HANDLE mmcss = NULL;
    int started = 0;
    int ok = 0;

    hr = CoCreateInstance(&CLSID_MMDeviceEnumerator, NULL, CLSCTX_ALL,
                          &IID_IMMDeviceEnumerator, (void **)&en);
    if (FAILED(hr) || !en) { na_session_set_error(s, "render CoCreateInstance", hr); goto done; }

    na_open_endpoint(en, eRender, s->out_id, &ac, &fmt, &dev, &hr);
    if (FAILED(hr) || !ac) { na_session_set_error(s, "open output device", hr); goto done; }

    NaFormat wf;
    if (!na_classify_format(fmt, &wf)) {
        na_session_set_error_msg(s, "unsupported output mix format", -2);
        goto done;
    }
    s->out_rate = wf.rate;
    s->out_ch = wf.channels;

    ev = CreateEventW(NULL, FALSE, FALSE, NULL);
    if (!ev) { na_session_set_error(s, "CreateEvent(render)", E_OUTOFMEMORY); goto done; }

    /* Use the device's default period (typically 10 ms) as the shared-mode
     * render buffer so playback start and mute/stop latency stay within one
     * period instead of a 50 ms prefilled silence buffer. */
    REFERENCE_TIME def_period = 0, min_period = 0;
    if (FAILED(IAudioClient_GetDevicePeriod(ac, &def_period, &min_period)) || def_period <= 0) {
        def_period = 100000;
    }
    if (def_period < 100000) def_period = 100000;
    hr = IAudioClient_Initialize(ac, AUDCLNT_SHAREMODE_SHARED,
                                 AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                                 (UINT64)def_period, 0, fmt, NULL);
    if (hr == AUDCLNT_E_BUFFER_SIZE_ERROR) {
        /* Some engines refuse a duration below their internal period; fall
         * back to a conservative 50 ms buffer. */
        hr = IAudioClient_Initialize(ac, AUDCLNT_SHAREMODE_SHARED,
                                     AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                                     500000, 0, fmt, NULL);
    }
    if (FAILED(hr)) { na_session_set_error(s, "IAudioClient::Initialize(render)", hr); goto done; }
    hr = IAudioClient_SetEventHandle(ac, ev);
    if (FAILED(hr)) { na_session_set_error(s, "SetEventHandle(render)", hr); goto done; }
    hr = IAudioClient_GetService(ac, &IID_IAudioRenderClient, (void **)&rend);
    if (FAILED(hr) || !rend) { na_session_set_error(s, "GetService(render)", hr); goto done; }

    UINT32 buf_frames = 0;
    hr = IAudioClient_GetBufferSize(ac, &buf_frames);
    if (FAILED(hr) || buf_frames == 0) {
        na_session_set_error(s, "GetBufferSize(render)", hr);
        goto done;
    }

    /* Pre-fill the whole render buffer with silence BEFORE starting. */
    BYTE *pre = NULL;
    hr = IAudioRenderClient_GetBuffer(rend, buf_frames, &pre);
    if (SUCCEEDED(hr) && pre) {
        memset(pre, 0, (size_t)buf_frames * (size_t)wf.block_align);
        IAudioRenderClient_ReleaseBuffer(rend, buf_frames, 0);
    }

    hr = IAudioClient_Start(ac);
    if (FAILED(hr)) { na_session_set_error(s, "IAudioClient::Start(render)", hr); goto done; }
    started = 1;

    mmcss = AvSetMmThreadCharacteristicsW(L"Pro Audio", &task_idx);
    ok = 1;
    InterlockedExchange(&s->out_ok, 1);
    if (s->out_ready) SetEvent(s->out_ready);

    /* Render-thread-owned playback cursor / generation tracking. */
    size_t pos = 0;
    LONG seen_gen = 0;
    int was_playing = 0;

    while (InterlockedCompareExchange(&s->stop, 0, 0) == 0) {
        DWORD w = WaitForSingleObject(ev, 50);
        if (w != WAIT_OBJECT_0) continue;
        UINT32 padding = 0;
        hr = IAudioClient_GetCurrentPadding(ac, &padding);
        if (FAILED(hr)) { na_session_set_error(s, "GetCurrentPadding", hr); break; }
        UINT32 avail = buf_frames > padding ? buf_frames - padding : 0;
        if (avail == 0) continue;
        BYTE *data = NULL;
        hr = IAudioRenderClient_GetBuffer(rend, avail, &data);
        if (FAILED(hr) || !data) {
            if (FAILED(hr)) na_session_set_error(s, "IAudioRenderClient::GetBuffer", hr);
            else na_session_set_error_msg(s, "IAudioRenderClient::GetBuffer returned NULL", -1);
            break;
        }

        EnterCriticalSection(&s->play_lock);
        int playing = InterlockedCompareExchange(&s->playing, 0, 0) != 0;
        LONG gen = InterlockedCompareExchange(&s->restart_gen, 0, 0);
        if (gen != seen_gen) { pos = 0; seen_gen = gen; }
        if (playing && !was_playing) pos = 0;
        was_playing = playing;
        float *pbuf = s->play_buf;
        size_t plen = s->play_len;
        int ploop = s->play_loop;
        int pmode = s->play_mode;
        int exhausted = 0;

        for (UINT32 f = 0; f < avail; ++f) {
            float mono = 0.0f;
            if (playing && pbuf && plen > 0) {
                if (pos < plen) {
                    mono = pbuf[pos];
                    pos += 1;
                } else if (ploop) {
                    pos = 0;
                    mono = pbuf[0];
                    pos = 1;
                } else {
                    /* One-shot playback finished; rest of buffer is silence.
                     * Clear the atomic so a later re-arm restarts from 0. */
                    playing = 0;
                    exhausted = 1;
                }
            }
            size_t base_idx = (size_t)f * wf.channels;
            for (uint16_t c = 0; c < wf.channels; ++c) {
                float v = 0.0f;
                if (c == 0 && (pmode == 0 || pmode == 1)) v = mono;
                else if (c == 1 && (pmode == 0 || pmode == 2)) v = mono;
                na_store_frame_sample(data, &wf, base_idx + c, v);
            }
        }
        if (exhausted) InterlockedExchange(&s->playing, 0);
        LeaveCriticalSection(&s->play_lock);

        InterlockedExchangeAdd64(&s->frames_played, (LONG64)avail);
        hr = IAudioRenderClient_ReleaseBuffer(rend, avail, 0);
        if (FAILED(hr)) { na_session_set_error(s, "IAudioRenderClient::ReleaseBuffer", hr); break; }
    }

done:
    if (!ok && s->out_ready) {
        InterlockedExchange(&s->out_ok, 0);
        SetEvent(s->out_ready);
    }
    if (started && ac) IAudioClient_Stop(ac);
    if (mmcss) AvRevertMmThreadCharacteristics(mmcss);
    if (rend) IAudioRenderClient_Release(rend);
    if (ac) IAudioClient_Release(ac);
    if (fmt) CoTaskMemFree(fmt);
    if (dev) IMMDevice_Release(dev);
    if (ev) CloseHandle(ev);
    if (en) IMMDeviceEnumerator_Release(en);
    if (did_init) CoUninitialize();
    return 0;
}

/* ------------------------------------------------------------------------- */
/* Public session API                                                        */
/* ------------------------------------------------------------------------- */

uint64_t na_session_open(const uint8_t *input_id, uint64_t input_len, int32_t have_input,
                         const uint8_t *output_id, uint64_t output_len, int32_t have_output,
                         uint8_t *err, uint64_t err_cap) {
    if (err && err_cap > 0) err[0] = 0;
    NaSession *s = (NaSession *)calloc(1, sizeof(NaSession));
    if (!s) {
        na_copy_err("failed to allocate audio session", err, err_cap);
        return 0;
    }
    InitializeCriticalSection(&s->ring.lock);
    InitializeCriticalSection(&s->play_lock);
    InitializeCriticalSection(&s->err_lock);
    s->want_in = have_input != 0;
    s->want_out = have_output != 0;
    s->play_mode = 0;

    int oom = 0;
    if (s->want_in) {
        s->in_id = na_utf8_to_wide_dup(input_id, input_len, &oom);
    }
    if (s->want_out) {
        s->out_id = na_utf8_to_wide_dup(output_id, output_len, &oom);
    }
    if (oom) {
        free(s->in_id);
        free(s->out_id);
        DeleteCriticalSection(&s->ring.lock);
        DeleteCriticalSection(&s->play_lock);
        DeleteCriticalSection(&s->err_lock);
        free(s);
        na_copy_err("failed to allocate audio session", err, err_cap);
        return 0;
    }
    return (uint64_t)(uintptr_t)s;
}

int32_t na_session_set_playback(uint64_t h, const float *samples, uint64_t n,
                                int32_t loop, int32_t mode) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (!s) return -1;
    if (InterlockedCompareExchange(&s->playing, 0, 0) != 0) return -2;
    float *fresh = NULL;
    if (n > 0 && samples) {
        fresh = (float *)malloc((size_t)n * sizeof(float));
        if (!fresh) return -3;
        memcpy(fresh, samples, (size_t)n * sizeof(float));
    }
    EnterCriticalSection(&s->play_lock);
    /* Re-check under the lock: arming could have raced with the copy above. */
    if (InterlockedCompareExchange(&s->playing, 0, 0) != 0) {
        LeaveCriticalSection(&s->play_lock);
        free(fresh);
        return -2;
    }
    free(s->play_buf);
    s->play_buf = fresh;
    s->play_len = fresh ? (size_t)n : 0;
    s->play_loop = loop != 0;
    s->play_mode = mode;
    InterlockedIncrement(&s->restart_gen);
    LeaveCriticalSection(&s->play_lock);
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
        na_session_set_error_msg(s, "audio session has no enabled streams", -1);
        goto fail;
    }

    if (s->want_in) {
        s->in_ready = CreateEventW(NULL, TRUE, FALSE, NULL);
        if (!s->in_ready) {
            na_session_set_error_msg(s, "CreateEvent(input ready) failed", -1);
            goto fail;
        }
        s->in_thread = CreateThread(NULL, 0, na_capture_thread, s, 0, NULL);
        if (!s->in_thread) {
            na_session_set_error_msg(s, "CreateThread(capture) failed", -1);
            goto fail;
        }
    }
    if (s->want_out) {
        s->out_ready = CreateEventW(NULL, TRUE, FALSE, NULL);
        if (!s->out_ready) {
            na_session_set_error_msg(s, "CreateEvent(output ready) failed", -1);
            goto fail;
        }
        s->out_thread = CreateThread(NULL, 0, na_render_thread, s, 0, NULL);
        if (!s->out_thread) {
            na_session_set_error_msg(s, "CreateThread(render) failed", -1);
            goto fail;
        }
    }

    if (s->in_ready) {
        DWORD w = WaitForSingleObject(s->in_ready, 4000);
        if (w != WAIT_OBJECT_0) {
            na_session_set_error_msg(s, "input stream did not start in time", -1);
            goto fail;
        }
        if (InterlockedCompareExchange(&s->in_ok, 0, 0) == 0) goto fail;
    }
    if (s->out_ready) {
        DWORD w = WaitForSingleObject(s->out_ready, 4000);
        if (w != WAIT_OBJECT_0) {
            na_session_set_error_msg(s, "output stream did not start in time", -1);
            goto fail;
        }
        if (InterlockedCompareExchange(&s->out_ok, 0, 0) == 0) goto fail;
    }
    return 0;

fail:
    {
        int32_t code = InterlockedCompareExchange(&s->status, 0, 0);
        if (code == 0) code = -1;
        char msg[512];
        EnterCriticalSection(&s->err_lock);
        if (s->err[0] == 0) snprintf(s->err, sizeof(s->err), "audio session start failed");
        snprintf(msg, sizeof(msg), "%s", s->err);
        LeaveCriticalSection(&s->err_lock);
        na_session_stop(h);
        na_copy_err(msg, err, err_cap);
        return code;
    }
}

int32_t na_session_set_playing(uint64_t h, int32_t on) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (!s) return -1;
    if (on) {
        if (InterlockedCompareExchange(&s->playing, 1, 0) == 0) {
            InterlockedIncrement(&s->restart_gen);
        }
    } else {
        InterlockedExchange(&s->playing, 0);
    }
    return 0;
}

int64_t na_session_read(uint64_t h, float *out, uint64_t out_len) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (!s) return -1;
    if (!s->want_in || !out || out_len == 0) return 0;
    NaRing *r = &s->ring;
    int64_t status = (int64_t)InterlockedCompareExchange(&s->status, 0, 0);
    size_t n = 0;
    EnterCriticalSection(&r->lock);
    n = r->count < out_len ? r->count : (size_t)out_len;
    if (n > 0 && r->buf) {
        size_t first = r->cap - r->head;
        if (first > n) first = n;
        memcpy(out, r->buf + r->head, first * sizeof(float));
        if (n > first) memcpy(out + first, r->buf, (n - first) * sizeof(float));
        r->head = (r->head + n) % r->cap;
        r->count -= n;
    }
    LeaveCriticalSection(&r->lock);
    if (status < 0) return status;
    return (int64_t)n;
}

int32_t na_session_status(uint64_t h) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (!s) return -1;
    return (int32_t)InterlockedCompareExchange(&s->status, 0, 0);
}

int64_t na_session_error(uint64_t h, uint8_t *out, uint64_t cap) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (!s || !out || cap == 0) return 0;
    EnterCriticalSection(&s->err_lock);
    size_t n = strlen(s->err);
    if (n >= (size_t)cap) n = (size_t)cap - 1;
    if (n > 0) memcpy(out, s->err, n);
    out[n] = 0;
    LeaveCriticalSection(&s->err_lock);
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
    if (!s) return 0;
    return (uint64_t)InterlockedCompareExchange64(&s->frames_captured, 0, 0);
}

uint64_t na_session_frames_played(uint64_t h) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (!s) return 0;
    return (uint64_t)InterlockedCompareExchange64(&s->frames_played, 0, 0);
}

uint64_t na_session_dropped(uint64_t h) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (!s) return 0;
    uint64_t d = 0;
    EnterCriticalSection(&s->ring.lock);
    d = s->ring.dropped;
    LeaveCriticalSection(&s->ring.lock);
    return d;
}

void na_session_stop(uint64_t h) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (!s) return;
    InterlockedExchange(&s->playing, 0);
    InterlockedExchange(&s->stop, 1);
    int all_joined = 1;
    if (s->in_thread) {
        DWORD w = WaitForSingleObject(s->in_thread, 3000);
        if (w == WAIT_OBJECT_0) {
            CloseHandle(s->in_thread);
            s->in_thread = NULL;
        } else {
            all_joined = 0;
        }
    }
    if (s->out_thread) {
        DWORD w = WaitForSingleObject(s->out_thread, 3000);
        if (w == WAIT_OBJECT_0) {
            CloseHandle(s->out_thread);
            s->out_thread = NULL;
        } else {
            all_joined = 0;
        }
    }
    if (all_joined) {
        if (s->in_ready) { CloseHandle(s->in_ready); s->in_ready = NULL; }
        if (s->out_ready) { CloseHandle(s->out_ready); s->out_ready = NULL; }
    } else {
        /* A worker refused to join; keep every allocation alive so the
         * lingering thread can never touch freed memory. */
        s->leaked = 1;
    }
}

void na_session_close(uint64_t h) {
    NaSession *s = (NaSession *)(uintptr_t)h;
    if (!s) return;
    na_session_stop(h);
    if (s->leaked) return;
    free(s->play_buf);
    s->play_buf = NULL;
    free(s->ring.buf);
    s->ring.buf = NULL;
    DeleteCriticalSection(&s->ring.lock);
    DeleteCriticalSection(&s->play_lock);
    DeleteCriticalSection(&s->err_lock);
    free(s->in_id);
    free(s->out_id);
    free(s);
}

int64_t na_dialog_open_csv(uint8_t *out, uint64_t cap) {
    if (!out || cap == 0) return -1;
    out[0] = 0;

    wchar_t file_buf[4096];
    file_buf[0] = L'\0';

    OPENFILENAMEW ofn;
    memset(&ofn, 0, sizeof(ofn));
    ofn.lStructSize = sizeof(ofn);
    ofn.hwndOwner = GetActiveWindow();
    ofn.lpstrFilter = L"Messungen (*.csv)\0*.csv\0Alle Dateien (*.*)\0*.*\0";
    ofn.nFilterIndex = 1;
    ofn.lpstrFile = file_buf;
    ofn.nMaxFile = (DWORD)(sizeof(file_buf) / sizeof(file_buf[0]));
    ofn.lpstrTitle = L"Messung importieren";
    ofn.Flags = OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER;

    if (!GetOpenFileNameW(&ofn)) {
        return 0;
    }

    int needed = WideCharToMultiByte(CP_UTF8, 0, file_buf, -1, NULL, 0, NULL, NULL);
    if (needed <= 1 || (uint64_t)needed > cap) {
        return -2;
    }
    int written = WideCharToMultiByte(CP_UTF8, 0, file_buf, -1, (char *)out, (int)cap, NULL, NULL);
    if (written <= 1) {
        out[0] = 0;
        return -2;
    }
    return (int64_t)(written - 1);
}

int64_t na_dialog_save_csv(const uint8_t *default_name, uint64_t default_name_len,
                           uint8_t *out, uint64_t cap) {
    if (!out || cap == 0) return -1;
    out[0] = 0;

    wchar_t file_buf[4096];
    file_buf[0] = L'\0';
    if (default_name && default_name_len > 0) {
        int wlen = MultiByteToWideChar(CP_UTF8, 0, (const char *)default_name, (int)default_name_len,
                                       file_buf, (int)(sizeof(file_buf) / sizeof(file_buf[0])) - 1);
        if (wlen > 0) {
            file_buf[wlen] = L'\0';
        }
    }

    OPENFILENAMEW ofn;
    memset(&ofn, 0, sizeof(ofn));
    ofn.lStructSize = sizeof(ofn);
    ofn.hwndOwner = GetActiveWindow();
    ofn.lpstrFilter = L"Messungen (*.csv)\0*.csv\0Alle Dateien (*.*)\0*.*\0";
    ofn.nFilterIndex = 1;
    ofn.lpstrFile = file_buf;
    ofn.nMaxFile = (DWORD)(sizeof(file_buf) / sizeof(file_buf[0]));
    ofn.lpstrDefExt = L"csv";
    ofn.lpstrTitle = L"Messung exportieren";
    ofn.Flags = OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER;

    if (!GetSaveFileNameW(&ofn)) {
        return 0;
    }

    int needed = WideCharToMultiByte(CP_UTF8, 0, file_buf, -1, NULL, 0, NULL, NULL);
    if (needed <= 1 || (uint64_t)needed > cap) {
        return -2;
    }
    int written = WideCharToMultiByte(CP_UTF8, 0, file_buf, -1, (char *)out, (int)cap, NULL, NULL);
    if (written <= 1) {
        out[0] = 0;
        return -2;
    }
    return (int64_t)(written - 1);
}

/* ------------------------------------------------------------------------- */
/* No-op stubs for macOS Core Audio Process Tap FFI (satisfy linking and     */
/* report unsupported at runtime on Windows).                                */
/* ------------------------------------------------------------------------- */

int32_t sreq_tap_is_supported(void) { return 0; }

uint64_t sreq_tap_create_handle(void) { return 0; }
void sreq_tap_destroy_handle(uint64_t h) { (void)h; }
void sreq_tap_stop_handle(uint64_t h) { (void)h; }

int32_t sreq_tap_start_handle(uint64_t h, const uint8_t *uid, uint64_t uid_len,
                              uint8_t *err, uint64_t err_cap) {
    (void)h;
    (void)uid;
    (void)uid_len;
    if (err && err_cap > 0) {
        const char *msg = "Core Audio Process Taps require macOS 14.2 or newer";
        size_t n = strlen(msg);
        if (n > (size_t)err_cap - 1) n = (size_t)err_cap - 1;
        memcpy(err, msg, n);
        err[n] = 0;
    }
    return -1;
}

void sreq_tap_set_eq_slices(uint64_t h, int32_t bypassed, double preamp_db,
                            const int32_t *kinds, uint64_t n_kinds,
                            const double *freqs, uint64_t n_freqs,
                            const double *gains, uint64_t n_gains,
                            const double *qs, uint64_t n_qs,
                            const int32_t *enableds, uint64_t n_enableds) {
    (void)h;
    (void)bypassed;
    (void)preamp_db;
    (void)kinds;
    (void)n_kinds;
    (void)freqs;
    (void)n_freqs;
    (void)gains;
    (void)n_gains;
    (void)qs;
    (void)n_qs;
    (void)enableds;
    (void)n_enableds;
}

int32_t sreq_tap_status_running(uint64_t h) { (void)h; return 0; }
double sreq_tap_status_sample_rate(uint64_t h) { (void)h; return 0.0; }
uint64_t sreq_tap_status_frames(uint64_t h) { (void)h; return 0; }
float sreq_tap_status_peak_in(uint64_t h) { (void)h; return 0.0f; }
float sreq_tap_status_peak_out(uint64_t h) { (void)h; return 0.0f; }

int64_t sreq_tap_status_device(uint64_t h, uint8_t *out, uint64_t cap) {
    (void)h;
    if (out && cap > 0) out[0] = 0;
    return 0;
}

int64_t sreq_tap_status_error(uint64_t h, uint8_t *out, uint64_t cap) {
    (void)h;
    if (out && cap > 0) out[0] = 0;
    return 0;
}

uint64_t sreq_tap_live_handle(void) { return 0; }
uint64_t sreq_tap_live_handle_existing(void) { return 0; }

int32_t sreq_tap_dsp_self_test(double *out_bypass_db, double *out_eq_db) {
    if (out_bypass_db) *out_bypass_db = 0.0;
    if (out_eq_db) *out_eq_db = 0.0;
    return -1;
}
