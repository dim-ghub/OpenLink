#pragma once
// Encoder settings and output shared by the Windows (Media Foundation) and Linux (VA-API)
// encoders. No platform headers.
#include <cstdint>
#include <vector>

namespace ulnk::video {

struct EncoderParams {
    uint32_t width = 0, height = 0;
    uint32_t fps = 72;
    uint32_t bitrate_kbps = 100000;
    // Lowest quantiser the encoder may use, fixed for the life of the encoder: the NVIDIA transform
    // accepts a new value mid-stream and ignores it. Picture size is steered with set_bitrate().
    uint32_t min_qp = 36;
    // Every picture a keyframe. The headset-side handling of predicted pictures (frame-type flags in
    // the metadata) is unverified; intra-only streams are what has been seen working, and a lost
    // picture cannot corrupt the next one.
    bool intra_only = true;
    // Rate-control (VBV) buffer in bytes; 0 picks one from the bit rate and frame rate.
    uint32_t buffer_bytes = 0;
    // 0 (fastest) to 100 (best compression); negative leaves the encoder's own default.
    int quality_vs_speed = -1;
};

struct EncodedFrame {
    std::vector<uint8_t> data;
    bool keyframe = false;
};

}  // namespace ulnk::video
