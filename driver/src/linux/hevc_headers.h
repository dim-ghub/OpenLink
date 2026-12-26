// HEVC parameter sets and slice headers for a VA-API encoder that is given packed headers
// (VA_ENC_PACKED_HEADER_SEQUENCE and _SLICE). Main profile, 8-bit 4:2:0, one slice per picture,
// pictures are either IDR or P pictures predicting from the one before (low delay, no B pictures).
//
// The fields written here must match the VA parameter buffers the encoder sends with them;
// vaapi_encoder.cpp fills both from the same HevcConfig. Syntax per ITU-T H.265 (7.3). Pure code:
// tested by tests/hevc_headers_test.cpp, and the encoder's output is checked by decoding it with
// ffmpeg (tests/vaapi_encoder_probe.cpp).
#pragma once

#include <cstddef>
#include <cstdint>
#include <vector>

namespace openlink::linux_vr {

class BitWriter {
public:
    void u(uint32_t bits, uint64_t value);  // `bits` <= 64, most significant first
    void ue(uint32_t value);                // Exp-Golomb, unsigned
    void se(int32_t value);                 // Exp-Golomb, signed
    void flag(bool b) { u(1, b ? 1 : 0); }
    void rbsp_trailing_bits();              // a 1 then zeros to the byte boundary
    void byte_alignment() { rbsp_trailing_bits(); }  // same bits (H.265 7.3.2.12)
    bool byte_aligned() const { return bit_ == 0; }
    size_t bit_count() const { return bytes_.size() * 8 - (bit_ ? 8 - bit_ : 0); }
    const std::vector<uint8_t>& bytes() const { return bytes_; }

private:
    std::vector<uint8_t> bytes_;
    uint32_t bit_ = 0;  // bits used in the last byte, 0 = byte aligned
};

// Start code, 2-byte NAL header, then the payload with emulation-prevention bytes inserted.
void append_nal(std::vector<uint8_t>& out, uint8_t nal_type, const std::vector<uint8_t>& rbsp);

constexpr uint8_t kNalTrailR = 1;
constexpr uint8_t kNalIdrWRadl = 19;
constexpr uint8_t kNalVps = 32;
constexpr uint8_t kNalSps = 33;
constexpr uint8_t kNalPps = 34;

struct HevcConfig {
    uint32_t width = 0, height = 0;  // picture size; multiples of 2
    uint32_t coded_width = 0, coded_height = 0;  // rounded up to min_cb; filled by finalize()
    uint8_t level_idc = 0;  // general_level_idc (30 * level); 0: finalize() picks one
    uint32_t fps = 72;

    // Coding tools, chosen from what the driver reports (VAConfigAttribEncHEVC*).
    uint32_t log2_min_cb = 3;   // 8x8
    uint32_t log2_ctb = 5;      // 32x32
    uint32_t log2_min_tb = 2;   // 4x4
    uint32_t log2_max_tb = 5;   // 32x32
    uint32_t max_th_depth_inter = 3, max_th_depth_intra = 3;
    bool amp = false, sao = false, temporal_mvp = false, transform_skip = false;
    bool cu_qp_delta = true;  // needed by rate control
    bool strong_intra_smoothing = false;
    int init_qp = 30;  // pps init_qp; slices send their QP as a delta from it

    // BT.601 limited range, the colour the headset has been fed so far (see encoder.rs).
    uint8_t matrix_coefficients = 5;  // BT470BG
    bool full_range = false;

    // Rounds the coded size up to the minimum coding block and picks a level for the size and rate.
    void finalize();
    uint32_t ctb_count() const;
};

// VPS + SPS + PPS, each as a NAL unit with start code: sent before every IDR picture.
std::vector<uint8_t> parameter_sets(const HevcConfig& c);

struct SliceInfo {
    bool idr = true;
    uint32_t poc = 0;      // picture order count; 0 at an IDR
    uint32_t ref_poc = 0;  // P pictures: the POC of the picture predicted from
    int slice_qp_delta = 0;
};

// The slice segment header NAL (start code, NAL header, header bits, byte alignment). The hardware
// appends the slice data. `bit_length` receives the number of meaningful bits written.
std::vector<uint8_t> slice_header(const HevcConfig& c, const SliceInfo& s, size_t& bit_length);

}  // namespace openlink::linux_vr
