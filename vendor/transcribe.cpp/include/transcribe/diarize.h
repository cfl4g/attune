/*
 * include/transcribe/diarize.h - DIARIZE role: who spoke when.
 *
 * Includes transcribe.h; safe to include in C or C++ TUs. For models whose
 * product is speaker turns rather than text (transcribe_model_roles() has
 * TRANSCRIBE_ROLE_DIARIZE). ASR models that attribute speakers inside a
 * transcript keep using transcribe_run_params::diarize instead.
 *
 * Open a transcribe_diarize_session on a loaded model, run, then read the
 * speaker segments. Threading and lifetime rules: docs/roles.md.
 */

#ifndef TRANSCRIBE_DIARIZE_H
#define TRANSCRIBE_DIARIZE_H

#include "transcribe.h"

#ifdef __cplusplus
extern "C" {
#endif

struct transcribe_diarize_session;

/* Static facts about a diarization model. */
struct transcribe_diarize_info {
    uint64_t struct_size;
    int32_t  sample_rate;  /* input PCM rate (16000) */
    int32_t  max_speakers; /* speaker_id is in [1, max_speakers] */
};

struct transcribe_diarize_session_params {
    uint64_t struct_size;
    int32_t  n_threads; /* 0 = library default */
};

struct transcribe_diarize_params {
    uint64_t                      struct_size;
    /* Typed family extension on TRANSCRIBE_EXT_SLOT_DIARIZE_RUN, or NULL. */
    const struct transcribe_ext * family;
};

TRANSCRIBE_API void transcribe_diarize_info_init(struct transcribe_diarize_info * out);
TRANSCRIBE_API void transcribe_diarize_session_params_init(struct transcribe_diarize_session_params * params);
TRANSCRIBE_API void transcribe_diarize_params_init(struct transcribe_diarize_params * params);

/* UNSUPPORTED_ROLE when the model does not serve TRANSCRIBE_ROLE_DIARIZE. */
TRANSCRIBE_API transcribe_status transcribe_diarize_get_info(const struct transcribe_model *  model,
                                                             struct transcribe_diarize_info * out);

/* params may be NULL for defaults. UNSUPPORTED_ROLE when the model does not
 * serve TRANSCRIBE_ROLE_DIARIZE. On failure *out_session is NULL. */
TRANSCRIBE_API transcribe_status
transcribe_diarize_session_init(struct transcribe_model *                        model,
                                const struct transcribe_diarize_session_params * params,
                                struct transcribe_diarize_session **             out_session);

/* NULL is a no-op. */
TRANSCRIBE_API void transcribe_diarize_session_free(struct transcribe_diarize_session * session);

/* Polled during a run; returning true stops it with TRANSCRIBE_ERR_ABORTED. */
TRANSCRIBE_API void transcribe_diarize_set_abort_callback(struct transcribe_diarize_session * session,
                                                          transcribe_abort_callback           cb,
                                                          void *                              user_data);

/*
 * Diarize one recording: 16 kHz mono float32 PCM, every sample finite.
 * params may be NULL for defaults. Replaces the previous result. Malformed
 * input (NULL pointers, n_samples <= 0, NaN / Inf, a bad extension) returns
 * an error before the previous result is touched.
 */
TRANSCRIBE_API transcribe_status transcribe_diarize_run(struct transcribe_diarize_session *      session,
                                                        const float *                            pcm,
                                                        int                                      n_samples,
                                                        const struct transcribe_diarize_params * params);

/*
 * Speaker segments of the last run, grouped by speaker and time-ordered
 * within a speaker; segments of different speakers may overlap. 0 before any
 * run, and 0 after a run that passed input validation but then failed
 * (aborted, backend error). An out-of-range index returns OK with a zeroed row.
 */
TRANSCRIBE_API int               transcribe_diarize_n_segments(const struct transcribe_diarize_session * session);
TRANSCRIBE_API transcribe_status transcribe_diarize_get_segment(const struct transcribe_diarize_session * session,
                                                                int                                       i,
                                                                struct transcribe_speaker_segment *       out);

/* load_ms plus the last run's stage times. */
TRANSCRIBE_API transcribe_status transcribe_diarize_get_timings(const struct transcribe_diarize_session * session,
                                                                struct transcribe_timings *               out);

/*
 * Push-audio streaming: live diarization.
 *
 * Instead of one recording, feed audio as it arrives and read the frames
 * the model has decided so far:
 *
 *   transcribe_diarize_stream_begin(session, params);
 *   for each piece of audio:
 *       transcribe_diarize_stream_feed(session, pcm, n);
 *       read frames [seen, status.n_frames) with ..._get_frames
 *   transcribe_diarize_stream_finalize(session);   (the last frames)
 *
 * A frame is one step of the model's output (80 ms for Sortformer): the
 * activity probability of each of its speakers, columns 0..n_speakers-1
 * for speaker_id 1..n_speakers. A frame never changes once decided. After
 * finalize the frames are those transcribe_diarize_run gives for the whole
 * recording (its segments are the runs of frames above 0.5), up to float
 * rounding in the feature front end.
 *
 * params on begin is the same struct transcribe_diarize_run takes (the
 * family extension picks the operating point; NULL for defaults). How
 * soon a frame is decided depends on it: a family decides a chunk of
 * frames once the chunk and its look-ahead have been fed.
 *
 * Feed computes every chunk the new audio completes before it returns, so
 * a feed may take as long as several chunks of inference. The abort
 * callback is polled between chunks; an aborted or failed feed ends the
 * stream (begin again to restart). Every decided frame stays readable
 * until the next begin, run or session free: 4 floats per 80 ms for
 * Sortformer. transcribe_diarize_run on the session ends an active
 * stream.
 *
 * Errors: UNSUPPORTED_ROLE when the family has no streaming; INVALID_ARG
 * for feed or finalize without an active stream, and for the input rules
 * of transcribe_diarize_run (NULL, n_samples <= 0, NaN / Inf).
 */
struct transcribe_diarize_stream_status {
    uint64_t struct_size;
    int32_t  active;        /* 1 between begin and finalize (or a failure) */
    int32_t  finalized;     /* 1 after a successful finalize */
    int32_t  n_speakers;    /* columns per frame (= max_speakers) */
    int32_t  n_frames;      /* frames decided since begin */
    double   frame_ms;      /* duration of one frame */
    int64_t  n_samples_fed; /* samples fed since begin */
};

TRANSCRIBE_API void transcribe_diarize_stream_status_init(struct transcribe_diarize_stream_status * out);

/* Starts a stream, discarding any earlier stream or run result. */
TRANSCRIBE_API transcribe_status transcribe_diarize_stream_begin(struct transcribe_diarize_session *      session,
                                                                 const struct transcribe_diarize_params * params);

/* Feeds 16 kHz mono float32 PCM; decides every chunk it completes. */
TRANSCRIBE_API transcribe_status transcribe_diarize_stream_feed(struct transcribe_diarize_session * session,
                                                                const float *                       pcm,
                                                                int                                 n_samples);

/* Ends the input and decides the remaining frames. */
TRANSCRIBE_API transcribe_status transcribe_diarize_stream_finalize(struct transcribe_diarize_session * session);

TRANSCRIBE_API transcribe_status transcribe_diarize_stream_get_status(const struct transcribe_diarize_session * session,
                                                                      struct transcribe_diarize_stream_status * out);

/*
 * Copies frames [first, first + n_frames) into out, row-major
 * [n_frames, n_speakers]; out holds n_frames * n_speakers floats (NULL
 * when n_frames is 0).
 * INVALID_ARG when the range is not inside [0, status.n_frames).
 */
TRANSCRIBE_API transcribe_status transcribe_diarize_stream_get_frames(const struct transcribe_diarize_session * session,
                                                                      int                                       first,
                                                                      int     n_frames,
                                                                      float * out);

#ifdef __cplusplus
}
#endif

#endif /* TRANSCRIBE_DIARIZE_H */
