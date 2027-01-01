/*
 * native_audio.h - Platform-neutral C ABI for Silent Room EQ audio I/O.
 *
 * Implemented by:
 *   - native_audio_win.c  (Windows WASAPI shared-mode, event-driven)
 *   - native_audio_macos.c (macOS CoreAudio AUHAL)
 *
 * All functions are C ABI and safe to call from the Blood side through the
 * `sreq.audio.NativeAudio` extern service. Every session owns its own OS
 * audio threads / AudioUnits; the Blood side only drains mono f32 samples and
 * flips the atomic `playing` flag.
 */
#ifndef NATIVE_AUDIO_H
#define NATIVE_AUDIO_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/*
 * Enumerate active endpoints of one flow.
 *   flow: 0 = render (outputs / playback), 1 = capture (inputs / microphones)
 *
 * Writes TSV lines (UTF-8, NUL-terminated at the end of the buffer):
 *   id \t name \t flags \t rate \t channels \t bits \t fmt_tag \t is_float \t state \n
 *
 * Returns bytes written (excluding NUL). If out == NULL or cap is too small,
 * returns the required buffer size in bytes including the trailing NUL
 * (caller allocates that many bytes and calls again). Negative on failure.
 */
int64_t na_enumerate(int32_t flow, uint8_t *out, uint64_t cap);

/*
 * Create a session (does not touch COM/devices; copies the endpoint IDs).
 *   input_id/output_id: UTF-8 endpoint IDs from na_enumerate; empty (or
 *                       have_* == 0) selects the system default endpoint.
 *   have_input/have_output: 0 disables that side (live meter = input only).
 *   err/err_cap: receives NUL-terminated UTF-8 error text on failure.
 * Returns an opaque non-zero handle on success, 0 on allocation failure.
 */
uint64_t na_session_open(const uint8_t *input_id, uint64_t input_len, int32_t have_input,
                         const uint8_t *output_id, uint64_t output_len, int32_t have_output,
                         uint8_t *err, uint64_t err_cap);

/*
 * Copy a mono f32 playback buffer into the session. Only allowed while not
 * playing (returns -2 if armed/playing). looping != 0 wraps modulo n;
 * looping == 0 plays once then emits silence. mode: 0 = Both (L+R stereo),
 * 1 = Left (ch 0 only), 2 = Right (ch 1 only); channels >= 2 are zeroed.
 */
int32_t na_session_set_playback(uint64_t h, const float *samples, uint64_t n,
                                int32_t looping, int32_t mode);

/*
 * Spawn capture/render worker threads (or start AUHAL units on macOS), wait
 * until all enabled sides are open and running. Returns 0 on success, or a
 * negative HRESULT-ish status with error text in `err`. Rates/channels are
 * valid after success.
 */
int32_t na_session_start(uint64_t h, uint8_t *err, uint64_t err_cap);

/*
 * Arm/disarm playback. Arming (0 -> 1 transition) resets the playback position
 * to 0 and increments the restart generation observed by the render thread.
 */
int32_t na_session_set_playing(uint64_t h, int32_t on);

/*
 * Drain up to out_len captured mono f32 samples (oldest first). Non-blocking.
 * Returns count copied, or a negative session error status. The ring holds
 * 4 seconds of input; overflow drops oldest samples and counts them.
 */
int64_t na_session_read(uint64_t h, float *out, uint64_t out_len);

/* 0 = ok, negative = stream/session failure. */
int32_t na_session_status(uint64_t h);

/* Copy the NUL-terminated UTF-8 error message; returns length written. */
int64_t na_session_error(uint64_t h, uint8_t *out, uint64_t cap);

uint32_t na_session_input_rate(uint64_t h);
uint32_t na_session_input_channels(uint64_t h);
uint32_t na_session_output_rate(uint64_t h);
uint32_t na_session_output_channels(uint64_t h);
uint64_t na_session_frames_captured(uint64_t h);
uint64_t na_session_frames_played(uint64_t h);
uint64_t na_session_dropped(uint64_t h);

/* Stop and join all worker threads / AudioUnits. Idempotent. */
void na_session_stop(uint64_t h);

/* Stop and free the session. Idempotent-safe on 0. */
void na_session_close(uint64_t h);

/*
 * Native open/save file dialogs for measurement CSV files.
 * Writes UTF-8 path (NUL-terminated) into `out` (up to `cap` bytes).
 * Returns byte length written (excluding NUL), 0 if cancelled, or negative on error.
 */
int64_t na_dialog_open_csv(uint8_t *out, uint64_t cap);
int64_t na_dialog_save_csv(const uint8_t *default_name, uint64_t default_name_len,
                           uint8_t *out, uint64_t cap);

#ifdef __cplusplus
}
#endif

#endif /* NATIVE_AUDIO_H */
