#include "linux/hevc_headers.h"

namespace openlink::linux_vr {

void BitWriter::u(uint32_t bits, uint64_t value) {
    for (uint32_t i = bits; i-- > 0;) {
        if (bit_ == 0) bytes_.push_back(0);
        if ((value >> i) & 1) bytes_.back() |= uint8_t(0x80 >> bit_);
        bit_ = (bit_ + 1) & 7;
    }
}

void BitWriter::ue(uint32_t value) {
    const uint64_t v = uint64_t(value) + 1;
    uint32_t len = 0;
    while ((v >> (len + 1)) != 0) ++len;
    u(len, 0);
    u(len + 1, v);
}

void BitWriter::se(int32_t value) {
    ue(value > 0 ? uint32_t(2 * int64_t(value) - 1) : uint32_t(-2 * int64_t(value)));
}

void BitWriter::rbsp_trailing_bits() {
    u(1, 1);
    while (bit_ != 0) u(1, 0);
}

void append_nal(std::vector<uint8_t>& out, uint8_t nal_type, const std::vector<uint8_t>& rbsp) {
    out.insert(out.end(), {0, 0, 0, 1});
    out.push_back(uint8_t(nal_type << 1));  // forbidden_zero_bit 0, layer id 0
    out.push_back(1);                       // nuh_temporal_id_plus1 = 1
    int zeros = 0;
    for (uint8_t b : rbsp) {
        if (zeros >= 2 && b <= 3) {
            out.push_back(3);  // emulation_prevention_three_byte
            zeros = 0;
        }
        out.push_back(b);
        zeros = b == 0 ? zeros + 1 : 0;
    }
}

namespace {

uint32_t align_up(uint32_t v, uint32_t a) { return (v + a - 1) / a * a; }

// profile_tier_level(1, 0): Main profile, Main tier.
void profile_tier_level(BitWriter& w, uint8_t level_idc) {
    w.u(2, 0);  // general_profile_space
    w.flag(false);  // general_tier_flag (Main)
    w.u(5, 1);  // general_profile_idc: Main
    for (int j = 0; j < 32; ++j) w.flag(j == 1 || j == 2);  // compatible with Main and Main 10
    w.flag(true);   // general_progressive_source_flag
    w.flag(false);  // general_interlaced_source_flag
    w.flag(false);  // general_non_packed_constraint_flag
    w.flag(true);   // general_frame_only_constraint_flag
    w.u(43, 0);     // general_reserved_zero_43bits
    w.u(1, 0);      // general_reserved_zero_bit (general_inbld_flag)
    w.u(8, level_idc);
}

}  // namespace

void HevcConfig::finalize() {
    const uint32_t min_cb = 1u << log2_min_cb;
    coded_width = align_up(width, min_cb);
    coded_height = align_up(height, min_cb);
    if (level_idc == 0) {
        // Table A.8: max luma picture size and luma sample rate per level (Main tier).
        struct Level {
            uint8_t idc;
            uint64_t max_ps, max_rate;
        };
        static constexpr Level kLevels[] = {
            {123, 2228224, 133693440},   {150, 8912896, 267386880},   {153, 8912896, 534773760},
            {156, 8912896, 1069547520},  {180, 35651584, 1069547520}, {183, 35651584, 2139095040},
            {186, 35651584, 4278190080ULL},
        };
        const uint64_t ps = uint64_t(coded_width) * coded_height;
        const uint64_t rate = ps * (fps ? fps : 72);
        level_idc = 186;
        for (const Level& l : kLevels)
            if (ps <= l.max_ps && rate <= l.max_rate) {
                level_idc = l.idc;
                break;
            }
    }
}

uint32_t HevcConfig::ctb_count() const {
    const uint32_t ctb = 1u << log2_ctb;
    return ((coded_width + ctb - 1) / ctb) * ((coded_height + ctb - 1) / ctb);
}

std::vector<uint8_t> parameter_sets(const HevcConfig& c) {
    std::vector<uint8_t> out;
    {  // VPS (7.3.2.1)
        BitWriter w;
        w.u(4, 0);      // vps_video_parameter_set_id
        w.flag(true);   // vps_base_layer_internal_flag
        w.flag(true);   // vps_base_layer_available_flag
        w.u(6, 0);      // vps_max_layers_minus1
        w.u(3, 0);      // vps_max_sub_layers_minus1
        w.flag(true);   // vps_temporal_id_nesting_flag
        w.u(16, 0xffff);
        profile_tier_level(w, c.level_idc);
        w.flag(false);  // vps_sub_layer_ordering_info_present_flag
        w.ue(1);        // vps_max_dec_pic_buffering_minus1: current + one reference
        w.ue(0);        // vps_max_num_reorder_pics
        w.ue(0);        // vps_max_latency_increase_plus1
        w.u(6, 0);      // vps_max_layer_id
        w.ue(0);        // vps_num_layer_sets_minus1
        w.flag(false);  // vps_timing_info_present_flag
        w.flag(false);  // vps_extension_flag
        w.rbsp_trailing_bits();
        append_nal(out, kNalVps, w.bytes());
    }
    {  // SPS (7.3.2.2)
        BitWriter w;
        w.u(4, 0);     // sps_video_parameter_set_id
        w.u(3, 0);     // sps_max_sub_layers_minus1
        w.flag(true);  // sps_temporal_id_nesting_flag
        profile_tier_level(w, c.level_idc);
        w.ue(0);  // sps_seq_parameter_set_id
        w.ue(1);  // chroma_format_idc: 4:2:0
        w.ue(c.coded_width);
        w.ue(c.coded_height);
        const bool crop = c.coded_width != c.width || c.coded_height != c.height;
        w.flag(crop);  // conformance_window_flag
        if (crop) {    // offsets in chroma samples (SubWidthC = SubHeightC = 2)
            w.ue(0);
            w.ue((c.coded_width - c.width) / 2);
            w.ue(0);
            w.ue((c.coded_height - c.height) / 2);
        }
        w.ue(0);  // bit_depth_luma_minus8
        w.ue(0);  // bit_depth_chroma_minus8
        w.ue(4);  // log2_max_pic_order_cnt_lsb_minus4: 8-bit POC LSB
        w.flag(true);  // sps_sub_layer_ordering_info_present_flag
        w.ue(1);       // sps_max_dec_pic_buffering_minus1
        w.ue(0);       // sps_max_num_reorder_pics
        w.ue(0);       // sps_max_latency_increase_plus1
        w.ue(c.log2_min_cb - 3);
        w.ue(c.log2_ctb - c.log2_min_cb);
        w.ue(c.log2_min_tb - 2);
        w.ue(c.log2_max_tb - c.log2_min_tb);
        w.ue(c.max_th_depth_inter);
        w.ue(c.max_th_depth_intra);
        w.flag(false);  // scaling_list_enabled_flag
        w.flag(c.amp);
        w.flag(c.sao);
        w.flag(false);  // pcm_enabled_flag
        w.ue(0);        // num_short_term_ref_pic_sets: sent in each slice header
        w.flag(false);  // long_term_ref_pics_present_flag
        w.flag(c.temporal_mvp);
        w.flag(c.strong_intra_smoothing);
        w.flag(true);  // vui_parameters_present_flag
        {              // VUI (E.2.1): colour only
            w.flag(false);  // aspect_ratio_info_present_flag
            w.flag(false);  // overscan_info_present_flag
            w.flag(true);   // video_signal_type_present_flag
            w.u(3, 5);      // video_format: unspecified
            w.flag(c.full_range);
            w.flag(true);  // colour_description_present_flag
            w.u(8, 2);     // colour_primaries: unspecified
            w.u(8, 2);     // transfer_characteristics: unspecified
            w.u(8, c.matrix_coefficients);
            w.flag(false);  // chroma_loc_info_present_flag
            w.flag(false);  // neutral_chroma_indication_flag
            w.flag(false);  // field_seq_flag
            w.flag(false);  // frame_field_info_present_flag
            w.flag(false);  // default_display_window_flag
            w.flag(false);  // vui_timing_info_present_flag
            w.flag(false);  // bitstream_restriction_flag
        }
        w.flag(false);  // sps_extension_present_flag
        w.rbsp_trailing_bits();
        append_nal(out, kNalSps, w.bytes());
    }
    {  // PPS (7.3.2.3)
        BitWriter w;
        w.ue(0);        // pps_pic_parameter_set_id
        w.ue(0);        // pps_seq_parameter_set_id
        w.flag(false);  // dependent_slice_segments_enabled_flag
        w.flag(false);  // output_flag_present_flag
        w.u(3, 0);      // num_extra_slice_header_bits
        w.flag(false);  // sign_data_hiding_enabled_flag
        w.flag(false);  // cabac_init_present_flag
        w.ue(0);        // num_ref_idx_l0_default_active_minus1
        w.ue(0);        // num_ref_idx_l1_default_active_minus1
        w.se(c.init_qp - 26);
        w.flag(false);  // constrained_intra_pred_flag
        w.flag(c.transform_skip);
        w.flag(c.cu_qp_delta);
        if (c.cu_qp_delta) w.ue(0);  // diff_cu_qp_delta_depth
        w.se(0);        // pps_cb_qp_offset
        w.se(0);        // pps_cr_qp_offset
        w.flag(false);  // pps_slice_chroma_qp_offsets_present_flag
        w.flag(false);  // weighted_pred_flag
        w.flag(false);  // weighted_bipred_flag
        w.flag(false);  // transquant_bypass_enabled_flag
        w.flag(false);  // tiles_enabled_flag
        w.flag(false);  // entropy_coding_sync_enabled_flag
        w.flag(true);   // pps_loop_filter_across_slices_enabled_flag
        w.flag(true);   // deblocking_filter_control_present_flag
        w.flag(false);  // deblocking_filter_override_enabled_flag
        w.flag(false);  // pps_deblocking_filter_disabled_flag
        w.se(0);        // pps_beta_offset_div2
        w.se(0);        // pps_tc_offset_div2
        w.flag(false);  // pps_scaling_list_data_present_flag
        w.flag(false);  // lists_modification_present_flag
        w.ue(0);        // log2_parallel_merge_level_minus2
        w.flag(false);  // slice_segment_header_extension_present_flag
        w.flag(false);  // pps_extension_present_flag
        w.rbsp_trailing_bits();
        append_nal(out, kNalPps, w.bytes());
    }
    return out;
}

std::vector<uint8_t> slice_header(const HevcConfig& c, const SliceInfo& s, size_t& bit_length) {
    const uint8_t nal = s.idr ? kNalIdrWRadl : kNalTrailR;
    BitWriter w;
    w.flag(true);  // first_slice_segment_in_pic_flag
    if (s.idr) w.flag(false);  // no_output_of_prior_pics_flag (IRAP pictures only)
    w.ue(0);                    // slice_pic_parameter_set_id
    w.ue(s.idr ? 2 : 1);        // slice_type: 2 = I, 1 = P
    if (!s.idr) {
        w.u(8, s.poc & 0xff);  // slice_pic_order_cnt_lsb
        w.flag(false);         // short_term_ref_pic_set_sps_flag: the set follows
        // st_ref_pic_set(0): one picture before the current one, used for reference.
        w.ue(1);  // num_negative_pics
        w.ue(0);  // num_positive_pics
        w.ue(s.poc - s.ref_poc - 1);  // delta_poc_s0_minus1
        w.flag(true);                 // used_by_curr_pic_s0_flag
        if (c.temporal_mvp) w.flag(true);  // slice_temporal_mvp_enabled_flag
    }
    if (c.sao) {
        w.flag(true);  // slice_sao_luma_flag
        w.flag(true);  // slice_sao_chroma_flag
    }
    if (!s.idr) {
        w.flag(false);  // num_ref_idx_active_override_flag: one reference (PPS default)
        // One reference, so no collocated_ref_idx even with temporal MVP.
        w.ue(0);  // five_minus_max_num_merge_cand: 5 merge candidates
    }
    w.se(s.slice_qp_delta);
    // pps_loop_filter_across_slices_enabled_flag && (SAO || deblocking on): always true here.
    w.flag(true);  // slice_loop_filter_across_slices_enabled_flag
    w.byte_alignment();
    std::vector<uint8_t> out;
    append_nal(out, nal, w.bytes());
    bit_length = out.size() * 8;
    return out;
}

}  // namespace openlink::linux_vr
