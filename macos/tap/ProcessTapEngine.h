#ifndef SREQ_PROCESS_TAP_ENGINE_H
#define SREQ_PROCESS_TAP_ENGINE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct SreqTapBand {
    int32_t kind;      /* 1 = low shelf, 2 = peaking, 3 = high shelf */
    double freq_hz;
    double gain_db;
    double q;
    int32_t enabled;
} SreqTapBand;

typedef struct SreqTapStatus {
    int32_t supported;
    int32_t running;
    double sample_rate;
    uint64_t frames_processed;
    float peak_in;
    float peak_out;
    char device_name[128];
    char last_error[256];
} SreqTapStatus;

int32_t sreq_tap_is_supported(void);
void* sreq_tap_create(void);
void sreq_tap_destroy(void* handle);
int sreq_tap_start(void* handle, char* err_buf, size_t err_buf_len);
/* Starts on a specific output device UID, or the default output device when
   device_uid_or_null is NULL/empty. */
int sreq_tap_start_on_device(void* handle, const char* device_uid_or_null,
                             char* err_buf, size_t err_buf_len);
void sreq_tap_stop(void* handle);
void sreq_tap_set_eq(void* handle, int32_t bypassed, double preamp_db,
                     const SreqTapBand* bands, size_t num_bands);
void sreq_tap_get_status(void* handle, SreqTapStatus* out_status);

/* Test hooks: process arbitrary Core Audio AudioBufferList topologies through
   the exact IOProc routing/DSP/crossfade path. */
int sreq_tap_process_buffers_for_test(void* handle, const void* in_input_data,
                                      void* out_output_data, uint32_t frames);
/* Finds a duplex device (physical input + output channels) for live tests. */
int sreq_tap_find_duplex_device(char* uid_buf, size_t uid_buf_len,
                                char* name_buf, size_t name_buf_len,
                                int* out_in_channels, int* out_out_channels);

/* ---------------------------------------------------------------------------
 * Blood-friendly FFI wrappers (uint64_t handles, (ptr, len) slices, no
 * struct-by-value layout hazards). Implemented in ProcessTapEngine.mm.
 * ------------------------------------------------------------------------- */

uint64_t sreq_tap_create_handle(void);
void sreq_tap_destroy_handle(uint64_t h);

/* Starts the engine for handle `h`. When uid_len == 0 the default output
   device is used; err/err_cap receives a NUL-terminated UTF-8 message on
   failure. Returns 0 on success, negative on failure. */
int32_t sreq_tap_start_handle(uint64_t h, const uint8_t* uid, uint64_t uid_len,
                              uint8_t* err, uint64_t err_cap);
void sreq_tap_stop_handle(uint64_t h);

/* Sets the EQ from parallel slices. All slice arrays use the smallest count
   among n_kinds/n_freqs/n_gains/n_qs/n_enableds (0 when any pointer is NULL). */
void sreq_tap_set_eq_slices(uint64_t h, int32_t bypassed, double preamp_db,
                            const int32_t* kinds, uint64_t n_kinds,
                            const double* freqs, uint64_t n_freqs,
                            const double* gains, uint64_t n_gains,
                            const double* qs, uint64_t n_qs,
                            const int32_t* enableds, uint64_t n_enableds);

int32_t sreq_tap_status_running(uint64_t h);
double sreq_tap_status_sample_rate(uint64_t h);
uint64_t sreq_tap_status_frames(uint64_t h);
float sreq_tap_status_peak_in(uint64_t h);
float sreq_tap_status_peak_out(uint64_t h);

/* Copy NUL-terminated UTF-8 device name / last error. Returns bytes written
   excluding NUL (0 when empty/invalid). */
int64_t sreq_tap_status_device(uint64_t h, uint8_t* out, uint64_t cap);
int64_t sreq_tap_status_error(uint64_t h, uint8_t* out, uint64_t cap);

/* Process-wide singleton engine handle used by the Blood app. Lazily creates
   the engine (never touches audio hardware until started) and is cleaned up at
   process exit. `sreq_tap_live_handle_existing` returns 0 until created. */
uint64_t sreq_tap_live_handle(void);
uint64_t sreq_tap_live_handle_existing(void);

/* Deterministic DSP self-test: runs a 1 kHz sine through the real processing
   path in bypass and with a -12 dB 1 kHz Q=1 peaking band, writing the measured
   output/input RMS ratio in dB for each case. Returns 0 on success. */
int32_t sreq_tap_dsp_self_test(double* out_bypass_db, double* out_eq_db);

#ifdef __cplusplus
}
#endif

#endif /* SREQ_PROCESS_TAP_ENGINE_H */
