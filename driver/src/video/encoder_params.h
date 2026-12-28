#pragma once
// Encoder settings and output. No platform headers.
#include <cstdint>
#include <vector>

namespace openlink::video {

struct EncoderParams {
    uint32_t width = 0, height = 0;
    uint32_t fps = 72;
    uint32_t bitrate_kbps = 100000;
    // Lowest quantiser the encoder may use, fixed for the life of the encoder. Picture size is
    // steered with set_bitrate().
    uint32_t min_qp = 36;
    // Every picture a keyframe. The metadata flags for predicted pictures are not known, and with
    // intra-only pictures a lost picture cannot corrupt the next one.
    bool intra_only = true;
    // Flip the picture vertically (Disco headsets take pictures bottom-up).
    bool bottom_up = false;
    // Rate-control (VBV) buffer in bytes; 0 picks one from the bit rate and frame rate.
    uint32_t buffer_bytes = 0;
    // 0 (fastest) to 100 (best compression); negative leaves the encoder's own default.
    int quality_vs_speed = -1;
};

struct EncodedFrame {
    std::vector<uint8_t> data;
    bool keyframe = false;
};

}  // namespace openlink::video
