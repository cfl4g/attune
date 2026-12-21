// transcribe-diarize.h - internal DIARIZE role surface: the session base,
// the per-arch ops table, and the shared probs -> segments step.
//
// Families compute frame probabilities; the role dispatcher
// (transcribe-diarize.cpp) turns them into speaker segments.

#pragma once

#include "transcribe-session-core.h"
#include "transcribe/diarize.h"

#include <vector>

namespace transcribe {

enum class DiarizeStreamState {
    Idle,       // no stream since the last run (or ever)
    Active,     // between begin and finalize
    Finalized,  // finalize succeeded; frames are complete
    Failed,     // a feed or finalize failed; frames so far stay readable
};

}  // namespace transcribe

struct transcribe_diarize_session : transcribe::SessionCore {
    std::vector<transcribe::SpeakerSegmentEntry> segments;  // last successful run's rows

    // Push-audio stream (transcribe_diarize_stream_*). The dispatcher owns
    // the state; the family appends decided frames to stream_probs
    // (row-major [stream_n_frames, stream_n_speakers]) and never changes a
    // frame it appended.
    transcribe::DiarizeStreamState stream_state = transcribe::DiarizeStreamState::Idle;
    std::vector<float>             stream_probs;
    int                            stream_n_frames   = 0;
    int                            stream_n_speakers = 0;
    double                         stream_frame_ms   = 0.0;
    int64_t                        stream_n_samples  = 0;
};

namespace transcribe {

// One run's family output: probs is row-major [n_frames, n_speakers].
struct DiarizeProbs {
    std::vector<float> probs;
    int                n_frames   = 0;
    int                n_speakers = 0;
    double             frame_ms   = 0.0;
};

struct DiarizeOps {
    int (*max_speakers)(const transcribe_model * model);
    transcribe_diarize_session * (*new_session)();
    // Pure pre-clear check of params->family (already kind/size-checked);
    // NULL = nothing to check.
    transcribe_status (*run_validate)(const transcribe_diarize_params * params);
    transcribe_status (*run)(transcribe_diarize_session *      session,
                             const float *                     pcm,
                             int                               n_samples,
                             const transcribe_diarize_params * params,
                             DiarizeProbs &                    out);

    // Push-audio streaming; NULL when the family cannot stream (the entry
    // points then return UNSUPPORTED_ROLE). params is validated as for run.
    // begin resets the family's stream state and sets stream_n_speakers and
    // stream_frame_ms; feed and finalize append decided frames to
    // stream_probs / stream_n_frames. finalize decides every remaining frame.
    transcribe_status (*stream_begin)(transcribe_diarize_session * session, const transcribe_diarize_params * params);
    transcribe_status (*stream_feed)(transcribe_diarize_session * session, const float * pcm, int n_samples);
    transcribe_status (*stream_finalize)(transcribe_diarize_session * session);
};

// Append one segment per contiguous run of probs > 0.5 per speaker,
// speaker-major and time-ordered (speaker_id 1-based, p = NaN).
void probs_to_segments(const float *                      probs,
                       int                                n_frames,
                       int                                n_speakers,
                       double                             frame_ms,
                       std::vector<SpeakerSegmentEntry> & out);

}  // namespace transcribe
