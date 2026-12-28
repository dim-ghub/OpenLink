#include "linux/vaapi_encoder.h"

#include <fcntl.h>
#include <linux/dma-buf.h>
#include <poll.h>
#include <sys/ioctl.h>
#include <unistd.h>
#include <va/va.h>
#include <va/va_drm.h>
#include <va/va_drmcommon.h>
#include <va/va_enc_hevc.h>
#include <va/va_vpp.h>

#include <algorithm>
#include <cmath>
#include <cstring>
#include <vector>

#include "video/rate_control.h"

namespace openlink::linux_vr {

namespace {

constexpr int kRing = 2;  // encoder input pictures and reconstructed pictures, each

uint32_t va_fourcc_for(uint32_t drm_format) {
    switch (drm_format) {
    case 0x34324241:  // DRM_FORMAT_ABGR8888: bytes R, G, B, A
        return VA_FOURCC_RGBA;
    case 0x34325258:  // DRM_FORMAT_XBGR8888
        return VA_FOURCC_RGBX;
    case 0x34325241:  // DRM_FORMAT_ARGB8888: bytes B, G, R, A
        return VA_FOURCC_BGRA;
    default:
        return 0;
    }
}

// Waits (bounded) until whoever last wrote the DMA-BUF has finished: the compositor's rendering
// carries an implicit fence on the buffer. Without kernel support this returns at once.
void wait_for_writers(int dmabuf_fd) {
#ifdef DMA_BUF_IOCTL_EXPORT_SYNC_FILE
    dma_buf_export_sync_file arg{};
    arg.flags = DMA_BUF_SYNC_READ;
    arg.fd = -1;
    if (ioctl(dmabuf_fd, DMA_BUF_IOCTL_EXPORT_SYNC_FILE, &arg) == 0 && arg.fd >= 0) {
        pollfd p{arg.fd, POLLIN, 0};
        poll(&p, 1, 50);
        close(arg.fd);
    }
#else
    (void)dmabuf_fd;
#endif
}

}  // namespace

struct VaapiEncoder::Impl {
    int fd = -1;
    VADisplay dpy = nullptr;
    VAConfigID enc_cfg = VA_INVALID_ID, vpp_cfg = VA_INVALID_ID;
    VAContextID enc_ctx = VA_INVALID_ID, vpp_ctx = VA_INVALID_ID;
    VASurfaceID input[kRing]{VA_INVALID_SURFACE, VA_INVALID_SURFACE};
    VASurfaceID recon[kRing]{VA_INVALID_SURFACE, VA_INVALID_SURFACE};
    VABufferID coded = VA_INVALID_ID;
    HevcConfig hc;
    video::EncoderParams params;
    uint32_t rc_mode = VA_RC_CBR;
    bool max_frame_size = false;
    uint32_t kbps = 0;
    bool rc_dirty = true;
    int next_input = 0, next_recon = 0;
    bool have_ref = false;
    VASurfaceID ref_surface = VA_INVALID_SURFACE;
    uint32_t ref_poc = 0;
    std::map<int, VASurfaceID> imported;  // by DMA-BUF fd
    std::vector<VABufferID> pending;      // destroyed after each picture

    ~Impl() {
        if (dpy) {
            for (auto& [fd_, s] : imported) vaDestroySurfaces(dpy, &s, 1);
            if (coded != VA_INVALID_ID) vaDestroyBuffer(dpy, coded);
            if (enc_ctx != VA_INVALID_ID) vaDestroyContext(dpy, enc_ctx);
            if (vpp_ctx != VA_INVALID_ID) vaDestroyContext(dpy, vpp_ctx);
            for (VASurfaceID* set : {input, recon})
                for (int i = 0; i < kRing; ++i)
                    if (set[i] != VA_INVALID_SURFACE) vaDestroySurfaces(dpy, &set[i], 1);
            if (enc_cfg != VA_INVALID_ID) vaDestroyConfig(dpy, enc_cfg);
            if (vpp_cfg != VA_INVALID_ID) vaDestroyConfig(dpy, vpp_cfg);
            vaTerminate(dpy);
        }
        if (fd >= 0) close(fd);
    }

    bool buffer(VAContextID ctx, VABufferType type, size_t size, const void* data, std::string& error) {
        VABufferID id = VA_INVALID_ID;
        const VAStatus st = vaCreateBuffer(dpy, ctx, type, uint32_t(size), 1, const_cast<void*>(data), &id);
        if (st != VA_STATUS_SUCCESS) {
            error = std::string("vaCreateBuffer: ") + vaErrorStr(st);
            return false;
        }
        pending.push_back(id);
        return true;
    }

    template <class T>
    bool misc(VAEncMiscParameterType type, const T& payload, std::string& error) {
        std::vector<uint8_t> b(sizeof(VAEncMiscParameterBuffer) + sizeof(T));
        auto* m = reinterpret_cast<VAEncMiscParameterBuffer*>(b.data());
        m->type = type;
        std::memcpy(m->data, &payload, sizeof(T));
        return buffer(enc_ctx, VAEncMiscParameterBufferType, b.size(), b.data(), error);
    }

    bool packed(uint32_t type, const std::vector<uint8_t>& data, size_t bits, std::string& error) {
        VAEncPackedHeaderParameterBuffer p{};
        p.type = type;
        p.bit_length = uint32_t(bits);
        p.has_emulation_bytes = 1;
        return buffer(enc_ctx, VAEncPackedHeaderParameterBufferType, sizeof(p), &p, error) &&
               buffer(enc_ctx, VAEncPackedHeaderDataBufferType, data.size(), data.data(), error);
    }

    void release_pending() {
        for (VABufferID id : pending) vaDestroyBuffer(dpy, id);
        pending.clear();
    }

    VASurfaceID import(const DmabufImage& img, std::string& error) {
        auto it = imported.find(img.fd);
        if (it != imported.end()) return it->second;
        VADRMPRIMESurfaceDescriptor d{};
        d.fourcc = va_fourcc_for(img.drm_format);
        if (!d.fourcc) {
            error = "unsupported picture format";
            return VA_INVALID_SURFACE;
        }
        d.width = img.width;
        d.height = img.height;
        d.num_objects = 1;
        d.objects[0].fd = img.fd;
        const off_t size = lseek(img.fd, 0, SEEK_END);
        lseek(img.fd, 0, SEEK_SET);
        d.objects[0].size = size > 0 ? uint32_t(size) : 0;
        d.objects[0].drm_format_modifier = img.modifier;
        d.num_layers = 1;
        d.layers[0].drm_format = img.drm_format;
        d.layers[0].num_planes = 1;
        d.layers[0].object_index[0] = 0;
        d.layers[0].offset[0] = img.offset;
        d.layers[0].pitch[0] = img.stride;
        VASurfaceAttrib a[2]{};
        a[0].type = VASurfaceAttribMemoryType;
        a[0].flags = VA_SURFACE_ATTRIB_SETTABLE;
        a[0].value.type = VAGenericValueTypeInteger;
        a[0].value.value.i = VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2;
        a[1].type = VASurfaceAttribExternalBufferDescriptor;
        a[1].flags = VA_SURFACE_ATTRIB_SETTABLE;
        a[1].value.type = VAGenericValueTypePointer;
        a[1].value.value.p = &d;
        VASurfaceID s = VA_INVALID_SURFACE;
        const VAStatus st = vaCreateSurfaces(dpy, VA_RT_FORMAT_RGB32, img.width, img.height, &s, 1, a, 2);
        if (st != VA_STATUS_SUCCESS) {
            error = std::string("importing a picture: ") + vaErrorStr(st);
            return VA_INVALID_SURFACE;
        }
        imported[img.fd] = s;
        return s;
    }
};

VaapiEncoder::VaapiEncoder(std::unique_ptr<Impl> impl) : impl_(std::move(impl)) {}
VaapiEncoder::~VaapiEncoder() = default;

std::unique_ptr<VaapiEncoder> VaapiEncoder::create(const char* render_node, const video::EncoderParams& params,
                                                   std::string& reason) {
    auto m = std::make_unique<Impl>();
    m->params = params;
    m->fd = open(render_node, O_RDWR | O_CLOEXEC);
    if (m->fd < 0) {
        reason = std::string("cannot open ") + render_node;
        return nullptr;
    }
    m->dpy = vaGetDisplayDRM(m->fd);
    int major = 0, minor = 0;
    if (!m->dpy || vaInitialize(m->dpy, &major, &minor) != VA_STATUS_SUCCESS) {
        m->dpy = nullptr;
        reason = "VA-API is not available on this GPU";
        return nullptr;
    }

    // HEVC Main encoding and the video processor.
    auto has_entrypoint = [&](VAProfile profile, VAEntrypoint want) {
        std::vector<VAEntrypoint> eps(size_t(vaMaxNumEntrypoints(m->dpy)));
        int n = 0;
        if (vaQueryConfigEntrypoints(m->dpy, profile, eps.data(), &n) != VA_STATUS_SUCCESS) return false;
        return std::find(eps.begin(), eps.begin() + n, want) != eps.begin() + n;
    };
    VAEntrypoint enc_ep = VAEntrypointEncSlice;
    if (!has_entrypoint(VAProfileHEVCMain, enc_ep)) enc_ep = VAEntrypointEncSliceLP;
    if (!has_entrypoint(VAProfileHEVCMain, enc_ep)) {
        reason = "the GPU's VA-API driver cannot encode HEVC";
        return nullptr;
    }
    if (!has_entrypoint(VAProfileNone, VAEntrypointVideoProc)) {
        reason = "the GPU's VA-API driver has no video processor";
        return nullptr;
    }

    VAConfigAttrib q[6]{};
    q[0].type = VAConfigAttribRTFormat;
    q[1].type = VAConfigAttribRateControl;
    q[2].type = VAConfigAttribEncPackedHeaders;
    q[3].type = VAConfigAttribEncHEVCFeatures;
    q[4].type = VAConfigAttribEncHEVCBlockSizes;
    q[5].type = VAConfigAttribMaxFrameSize;
    vaGetConfigAttributes(m->dpy, VAProfileHEVCMain, enc_ep, q, 6);
    if (q[0].value == VA_ATTRIB_NOT_SUPPORTED || !(q[0].value & VA_RT_FORMAT_YUV420)) {
        reason = "no 4:2:0 encoding";
        return nullptr;
    }
    const uint32_t want_packed = VA_ENC_PACKED_HEADER_SEQUENCE | VA_ENC_PACKED_HEADER_SLICE;
    if (q[2].value == VA_ATTRIB_NOT_SUPPORTED || (q[2].value & want_packed) != want_packed) {
        reason = "the encoder does not take packed headers";
        return nullptr;
    }
    // VBR capped at the requested rate: CBR pads every small picture with filler data up to the
    // budget (measured on radeonsi), which costs link bandwidth and carries nothing.
    if (q[1].value != VA_ATTRIB_NOT_SUPPORTED && (q[1].value & VA_RC_VBR))
        m->rc_mode = VA_RC_VBR;
    else if (q[1].value != VA_ATTRIB_NOT_SUPPORTED && (q[1].value & VA_RC_CBR))
        m->rc_mode = VA_RC_CBR;
    else {
        reason = "the encoder has no bit rate control";
        return nullptr;
    }
    m->max_frame_size = q[5].value != VA_ATTRIB_NOT_SUPPORTED && q[5].value != 0;

    HevcConfig& hc = m->hc;
    hc.width = params.width;
    hc.height = params.height;
    hc.fps = params.fps;
    if (q[4].value != VA_ATTRIB_NOT_SUPPORTED) {
        VAConfigAttribValEncHEVCBlockSizes b{};
        b.value = q[4].value;
        hc.log2_ctb = b.bits.log2_max_coding_tree_block_size_minus3 + 3;
        hc.log2_min_cb = b.bits.log2_min_luma_coding_block_size_minus3 + 3;
        hc.log2_max_tb = b.bits.log2_max_luma_transform_block_size_minus2 + 2;
        hc.log2_min_tb = b.bits.log2_min_luma_transform_block_size_minus2 + 2;
        hc.max_th_depth_inter = b.bits.max_max_transform_hierarchy_depth_inter;
        hc.max_th_depth_intra = b.bits.max_max_transform_hierarchy_depth_intra;
    }
    if (q[3].value != VA_ATTRIB_NOT_SUPPORTED) {
        // 0 unsupported, 1 optional, 2 required.
        VAConfigAttribValEncHEVCFeatures f{};
        f.value = q[3].value;
        hc.amp = f.bits.amp != 0;
        hc.sao = f.bits.sao != 0;
        hc.temporal_mvp = f.bits.temporal_mvp == 2;
        hc.strong_intra_smoothing = f.bits.strong_intra_smoothing == 2;
        hc.transform_skip = f.bits.transform_skip == 2;
        hc.cu_qp_delta = f.bits.cu_qp_delta != 0;
    }
    hc.init_qp = std::clamp(int(params.min_qp) + 4, 20, 40);
    hc.finalize();
    m->kbps = params.bitrate_kbps;

    VAConfigAttrib ca[3]{};
    ca[0].type = VAConfigAttribRTFormat;
    ca[0].value = VA_RT_FORMAT_YUV420;
    ca[1].type = VAConfigAttribRateControl;
    ca[1].value = m->rc_mode;
    ca[2].type = VAConfigAttribEncPackedHeaders;
    ca[2].value = want_packed;
    VAStatus st = vaCreateConfig(m->dpy, VAProfileHEVCMain, enc_ep, ca, 3, &m->enc_cfg);
    if (st == VA_STATUS_SUCCESS)
        st = vaCreateSurfaces(m->dpy, VA_RT_FORMAT_YUV420, hc.coded_width, hc.coded_height, m->input, kRing, nullptr, 0);
    if (st == VA_STATUS_SUCCESS)
        st = vaCreateSurfaces(m->dpy, VA_RT_FORMAT_YUV420, hc.coded_width, hc.coded_height, m->recon, kRing, nullptr, 0);
    if (st == VA_STATUS_SUCCESS) {
        VASurfaceID all[2 * kRing] = {m->input[0], m->input[1], m->recon[0], m->recon[1]};
        st = vaCreateContext(m->dpy, m->enc_cfg, int(hc.coded_width), int(hc.coded_height), VA_PROGRESSIVE, all,
                             2 * kRing, &m->enc_ctx);
    }
    if (st == VA_STATUS_SUCCESS)
        st = vaCreateBuffer(m->dpy, m->enc_ctx, VAEncCodedBufferType,
                            std::max<uint32_t>(hc.coded_width * hc.coded_height * 3 / 2, 4u << 20), 1, nullptr, &m->coded);
    if (st == VA_STATUS_SUCCESS) st = vaCreateConfig(m->dpy, VAProfileNone, VAEntrypointVideoProc, nullptr, 0, &m->vpp_cfg);
    if (st == VA_STATUS_SUCCESS)
        st = vaCreateContext(m->dpy, m->vpp_cfg, int(hc.coded_width), int(hc.coded_height), VA_PROGRESSIVE, m->input,
                             kRing, &m->vpp_ctx);
    if (st != VA_STATUS_SUCCESS) {
        reason = std::string("setting up the encoder: ") + vaErrorStr(st);
        return nullptr;
    }

    std::unique_ptr<VaapiEncoder> e(new VaapiEncoder(std::move(m)));
    const char* vendor = vaQueryVendorString(e->impl_->dpy);
    e->name_ = std::string("VA-API HEVC (") + (vendor ? vendor : "unknown driver") + ")";
    return e;
}

bool VaapiEncoder::set_bitrate(uint32_t kbps) {
    if (kbps == 0) return false;
    if (kbps != impl_->kbps) {
        impl_->kbps = kbps;
        impl_->rc_dirty = true;
    }
    return true;
}

void VaapiEncoder::forget(const DmabufImage& image) {
    auto it = impl_->imported.find(image.fd);
    if (it == impl_->imported.end()) return;
    vaDestroySurfaces(impl_->dpy, &it->second, 1);
    impl_->imported.erase(it);
}

bool VaapiEncoder::encode(const EyeSource& left, const EyeSource& right, bool force_keyframe, video::EncodedFrame& out,
                          std::string& error) {
    Impl& m = *impl_;
    const HevcConfig& hc = m.hc;
    out.data.clear();
    out.keyframe = false;
    struct Release {
        Impl& m;
        ~Release() { m.release_pending(); }
    } release{m};
    auto failed = [&](const char* what, VAStatus st) {
        error = std::string(what) + ": " + vaErrorStr(st);
        return false;
    };

    // 1. Both eyes into one NV12 picture, side by side.
    const VASurfaceID target = m.input[m.next_input];
    m.next_input = (m.next_input + 1) % kRing;
    VARectangle src[2]{}, dst[2]{};
    VAProcPipelineParameterBuffer pp[2]{};
    const EyeSource* eyes[2] = {&left, &right};
    for (int e = 0; e < 2; ++e) {
        const EyeSource& eye = *eyes[e];
        if (!eye.image) {
            error = "missing eye picture";
            return false;
        }
        const VASurfaceID s = m.import(*eye.image, error);
        if (s == VA_INVALID_SURFACE) return false;
        wait_for_writers(eye.image->fd);
        const float w = float(eye.image->width), h = float(eye.image->height);
        float v0 = eye.v0, v1 = eye.v1;
        bool flip = m.params.bottom_up;
        if (v1 < v0) {  // SteamVR flips with inverted bounds
            std::swap(v0, v1);
            flip = !flip;
        }
        const uint32_t mirror = flip ? VA_MIRROR_VERTICAL : VA_MIRROR_NONE;
        src[e].x = int16_t(std::lround(std::min(eye.u0, eye.u1) * w));
        src[e].y = int16_t(std::lround(v0 * h));
        src[e].width = uint16_t(std::lround(std::fabs(eye.u1 - eye.u0) * w));
        src[e].height = uint16_t(std::lround((v1 - v0) * h));
        dst[e].x = int16_t(e * (hc.width / 2));
        dst[e].y = 0;
        dst[e].width = uint16_t(hc.width / 2);
        dst[e].height = uint16_t(hc.height);
        pp[e].surface = s;
        pp[e].surface_region = &src[e];
        pp[e].output_region = &dst[e];
        pp[e].output_background_color = 0xff000000;
        pp[e].surface_color_standard = VAProcColorStandardSRGB;
        pp[e].output_color_standard = VAProcColorStandardBT601;
        pp[e].input_color_properties.color_range = VA_SOURCE_RANGE_FULL;
        pp[e].output_color_properties.color_range = VA_SOURCE_RANGE_REDUCED;
        pp[e].filter_flags = VA_FILTER_SCALING_DEFAULT;
        pp[e].mirror_state = mirror;
    }
    VAStatus st = vaBeginPicture(m.dpy, m.vpp_ctx, target);
    if (st != VA_STATUS_SUCCESS) return failed("video processor", st);
    for (auto& p : pp) {
        if (!m.buffer(m.vpp_ctx, VAProcPipelineParameterBufferType, sizeof(p), &p, error)) return false;
        st = vaRenderPicture(m.dpy, m.vpp_ctx, &m.pending.back(), 1);
        if (st != VA_STATUS_SUCCESS) return failed("video processor", st);
    }
    st = vaEndPicture(m.dpy, m.vpp_ctx);
    if (st != VA_STATUS_SUCCESS) return failed("video processor", st);
    m.release_pending();

    // 2. Encode it.
    const bool idr = force_keyframe || m.params.intra_only || !m.have_ref;
    const uint32_t poc = idr ? 0 : m.ref_poc + 1;
    const VASurfaceID recon = m.recon[m.next_recon];

    VAEncSequenceParameterBufferHEVC sp{};
    sp.general_profile_idc = 1;
    sp.general_level_idc = hc.level_idc;
    sp.general_tier_flag = 0;
    sp.intra_period = m.params.intra_only ? 1 : 0;
    sp.intra_idr_period = sp.intra_period;
    sp.ip_period = 1;
    sp.bits_per_second = m.kbps * 1000;
    sp.pic_width_in_luma_samples = uint16_t(hc.coded_width);
    sp.pic_height_in_luma_samples = uint16_t(hc.coded_height);
    sp.seq_fields.bits.chroma_format_idc = 1;
    sp.seq_fields.bits.strong_intra_smoothing_enabled_flag = hc.strong_intra_smoothing;
    sp.seq_fields.bits.amp_enabled_flag = hc.amp;
    sp.seq_fields.bits.sample_adaptive_offset_enabled_flag = hc.sao;
    sp.seq_fields.bits.sps_temporal_mvp_enabled_flag = hc.temporal_mvp;
    sp.seq_fields.bits.low_delay_seq = 1;
    sp.log2_min_luma_coding_block_size_minus3 = uint8_t(hc.log2_min_cb - 3);
    sp.log2_diff_max_min_luma_coding_block_size = uint8_t(hc.log2_ctb - hc.log2_min_cb);
    sp.log2_min_transform_block_size_minus2 = uint8_t(hc.log2_min_tb - 2);
    sp.log2_diff_max_min_transform_block_size = uint8_t(hc.log2_max_tb - hc.log2_min_tb);
    sp.max_transform_hierarchy_depth_inter = uint8_t(hc.max_th_depth_inter);
    sp.max_transform_hierarchy_depth_intra = uint8_t(hc.max_th_depth_intra);
    sp.vui_parameters_present_flag = 1;

    VAEncPictureParameterBufferHEVC pic{};
    pic.decoded_curr_pic.picture_id = recon;
    pic.decoded_curr_pic.pic_order_cnt = int32_t(poc);
    for (auto& r : pic.reference_frames) {
        r.picture_id = VA_INVALID_SURFACE;
        r.flags = VA_PICTURE_HEVC_INVALID;
    }
    if (!idr) {
        pic.reference_frames[0].picture_id = m.ref_surface;
        pic.reference_frames[0].pic_order_cnt = int32_t(m.ref_poc);
        pic.reference_frames[0].flags = VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE;
    }
    pic.coded_buf = m.coded;
    pic.collocated_ref_pic_index = (!idr && hc.temporal_mvp) ? 0 : 0xff;
    pic.pic_init_qp = uint8_t(hc.init_qp);
    pic.nal_unit_type = idr ? kNalIdrWRadl : kNalTrailR;
    pic.pic_fields.bits.idr_pic_flag = idr;
    pic.pic_fields.bits.coding_type = idr ? 1 : 2;
    pic.pic_fields.bits.reference_pic_flag = 1;
    pic.pic_fields.bits.transform_skip_enabled_flag = hc.transform_skip;
    pic.pic_fields.bits.cu_qp_delta_enabled_flag = hc.cu_qp_delta;
    pic.pic_fields.bits.pps_loop_filter_across_slices_enabled_flag = 1;

    VAEncSliceParameterBufferHEVC sl{};
    sl.slice_segment_address = 0;
    sl.num_ctu_in_slice = hc.ctb_count();
    sl.slice_type = idr ? 2 : 1;
    for (int i = 0; i < 15; ++i) {
        sl.ref_pic_list0[i].picture_id = sl.ref_pic_list1[i].picture_id = VA_INVALID_SURFACE;
        sl.ref_pic_list0[i].flags = sl.ref_pic_list1[i].flags = VA_PICTURE_HEVC_INVALID;
    }
    if (!idr) sl.ref_pic_list0[0] = pic.reference_frames[0];
    sl.max_num_merge_cand = 5;
    sl.slice_qp_delta = 0;
    sl.slice_fields.bits.last_slice_of_pic_flag = 1;
    sl.slice_fields.bits.slice_temporal_mvp_enabled_flag = !idr && hc.temporal_mvp;
    sl.slice_fields.bits.slice_sao_luma_flag = hc.sao;
    sl.slice_fields.bits.slice_sao_chroma_flag = hc.sao;
    sl.slice_fields.bits.slice_loop_filter_across_slices_enabled_flag = 1;
    sl.slice_fields.bits.collocated_from_l0_flag = 1;

    if (idr && !m.buffer(m.enc_ctx, VAEncSequenceParameterBufferType, sizeof(sp), &sp, error)) return false;
    if (idr || m.rc_dirty) {
        const uint32_t vbv = m.params.buffer_bytes ? m.params.buffer_bytes : video::vbv_buffer_bytes(m.kbps, hc.fps);
        VAEncMiscParameterRateControl rc{};
        rc.bits_per_second = m.kbps * 1000;
        rc.target_percentage = m.rc_mode == VA_RC_VBR ? 80 : 100;  // VBR: average 80% of the cap
        rc.window_size = 1000;
        rc.initial_qp = uint32_t(hc.init_qp);
        rc.min_qp = m.params.min_qp;
        rc.max_qp = 51;
        rc.rc_flags.bits.disable_frame_skip = 1;
        VAEncMiscParameterHRD hrd{};
        hrd.buffer_size = vbv * 8;
        hrd.initial_buffer_fullness = vbv * 4;
        VAEncMiscParameterFrameRate fr{};
        fr.framerate = hc.fps | (1u << 16);
        if (!m.misc(VAEncMiscParameterTypeRateControl, rc, error) || !m.misc(VAEncMiscParameterTypeHRD, hrd, error) ||
            !m.misc(VAEncMiscParameterTypeFrameRate, fr, error))
            return false;
        if (m.max_frame_size) {
            VAEncMiscParameterBufferMaxFrameSize mfs{};
            mfs.max_frame_size = uint32_t(video::kMaxPicture * 8);
            std::vector<uint8_t> b(sizeof(VAEncMiscParameterBuffer) + sizeof(mfs));
            auto* hdr = reinterpret_cast<VAEncMiscParameterBuffer*>(b.data());
            hdr->type = VAEncMiscParameterTypeMaxFrameSize;
            std::memcpy(hdr->data, &mfs, sizeof(mfs));
            if (!m.buffer(m.enc_ctx, VAEncMiscParameterBufferType, b.size(), b.data(), error)) return false;
        }
    }
    if (!m.buffer(m.enc_ctx, VAEncPictureParameterBufferType, sizeof(pic), &pic, error)) return false;
    if (idr) {
        const std::vector<uint8_t> ps = parameter_sets(hc);
        if (!m.packed(VAEncPackedHeaderSequence, ps, ps.size() * 8, error)) return false;
    }
    SliceInfo si;
    si.idr = idr;
    si.poc = poc;
    si.ref_poc = m.ref_poc;
    size_t slice_bits = 0;
    const std::vector<uint8_t> sh = slice_header(hc, si, slice_bits);
    if (!m.packed(VAEncPackedHeaderSlice, sh, slice_bits, error)) return false;
    if (!m.buffer(m.enc_ctx, VAEncSliceParameterBufferType, sizeof(sl), &sl, error)) return false;

    st = vaBeginPicture(m.dpy, m.enc_ctx, target);
    if (st != VA_STATUS_SUCCESS) return failed("encoder", st);
    st = vaRenderPicture(m.dpy, m.enc_ctx, m.pending.data(), int(m.pending.size()));
    if (st != VA_STATUS_SUCCESS) return failed("encoder", st);
    st = vaEndPicture(m.dpy, m.enc_ctx);
    if (st != VA_STATUS_SUCCESS) return failed("encoder", st);
    st = vaSyncSurface(m.dpy, target);
    if (st != VA_STATUS_SUCCESS) return failed("encoder", st);

    VACodedBufferSegment* seg = nullptr;
    st = vaMapBuffer(m.dpy, m.coded, reinterpret_cast<void**>(&seg));
    if (st != VA_STATUS_SUCCESS) return failed("reading the picture", st);
    for (; seg; seg = static_cast<VACodedBufferSegment*>(seg->next)) {
        const auto* p = static_cast<const uint8_t*>(seg->buf);
        out.data.insert(out.data.end(), p, p + seg->size);
    }
    vaUnmapBuffer(m.dpy, m.coded);
    if (idr || m.rc_dirty) m.rc_dirty = false;
    if (out.data.empty()) {
        error = "the encoder produced nothing";
        return false;
    }
    out.keyframe = idr;
    m.have_ref = true;
    m.ref_surface = recon;
    m.ref_poc = poc;
    m.next_recon = (m.next_recon + 1) % kRing;
    return true;
}

}  // namespace openlink::linux_vr
