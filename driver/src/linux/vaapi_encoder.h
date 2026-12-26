// Linux: the video encoder. Takes the two eye images the SteamVR compositor rendered into
// (DMA-BUFs, see dmabuf_images.h), places them side by side in one NV12 picture with the GPU's
// video processor (VA-API VPP: scaling and RGB to YUV in one pass, no CPU copy), and encodes that
// picture as HEVC with packed headers from hevc_headers.h. Output is one Annex B access unit per
// picture; keyframes carry VPS, SPS and PPS (docs/driver-link.md).
//
// AMD and Intel GPUs expose VA-API encoding; NVIDIA's VA-API driver decodes only.
// Status: see docs/linux-driver.md (checked by tests/vaapi_encoder_probe.cpp on one AMD GPU).
#pragma once

#include <cstdint>
#include <map>
#include <memory>
#include <string>

#include "linux/dmabuf_images.h"
#include "linux/hevc_headers.h"
#include "video/encoder_params.h"

namespace ulnk::linux_vr {

// One eye's source: an image and the part of it holding the picture (normalized 0..1).
struct EyeSource {
    const DmabufImage* image = nullptr;
    float u0 = 0.f, v0 = 0.f, u1 = 1.f, v1 = 1.f;
};

class VaapiEncoder {
public:
    // `render_node`: the DRM render node (for example /dev/dri/renderD128). Null and `reason` set
    // if the GPU cannot encode HEVC or process video through VA-API.
    static std::unique_ptr<VaapiEncoder> create(const char* render_node, const video::EncoderParams& params,
                                                std::string& reason);
    ~VaapiEncoder();
    VaapiEncoder(const VaapiEncoder&) = delete;
    VaapiEncoder& operator=(const VaapiEncoder&) = delete;

    const char* name() const { return name_.c_str(); }
    // From the next picture on.
    bool set_bitrate(uint32_t kbps);
    // Composes left and right into one picture and encodes it. False when nothing was produced;
    // `error` says why.
    bool encode(const EyeSource& left, const EyeSource& right, bool force_keyframe, video::EncodedFrame& out,
                std::string& error);
    // Images are imported once and kept; call before the image's memory is freed.
    void forget(const DmabufImage& image);

private:
    struct Impl;
    explicit VaapiEncoder(std::unique_ptr<Impl> impl);
    std::unique_ptr<Impl> impl_;
    std::string name_;
};

}  // namespace ulnk::linux_vr
