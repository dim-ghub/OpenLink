// Linux: the headset's display, as a SteamVR direct-mode component. On Linux SteamVR never calls
// a virtual display's Present (docs/linux-driver.md), so the driver owns the images the compositor
// renders into: DMA-BUFs from its own Vulkan device, registered with SteamVR's resource manager.
// The compositor submits the frame's layers, then Present(); a worker thread encodes the newest
// frame's scene layer with VA-API (both eyes side by side) and sends it over the driver link.
// Present() never waits for encoding or the network, and PostPresent() paces the compositor to the
// headset's refresh rate (with no real display, nothing else does).
//
// Limits: only the first layer of a frame (the scene) is encoded; overlays such as the SteamVR
// dashboard drawn over a running game are not composited.
#pragma once

#include <atomic>
#include <condition_variable>
#include <cstdint>
#include <functional>
#include <list>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "link/link_client.h"
#include "linux/dmabuf_images.h"
#include "linux/ipc_resource_manager.h"
#include "linux/vaapi_encoder.h"
#include "openvr_driver.h"
#include "video/rate_control.h"

namespace openlink::linux_vr {

class DirectDisplay final : public vr::IVRDriverDirectModeComponent {
public:
    using LogFn = std::function<void(const char*)>;
    // The head pose to echo with a picture: `render` is the pose the compositor rendered the layer
    // with (`have_render` false when there was none), `age_ns` how long ago Present() was entered.
    using PoseFn = std::function<link::HeadEntry(const vr::HmdMatrix34_t& render, bool have_render, uint64_t age_ns)>;

    // `width` x `height` is the encoded picture (both eyes side by side).
    DirectDisplay(link::LinkClient& link, PoseFn head_for_frame, uint32_t width, uint32_t height, uint32_t fps,
                  uint32_t bitrate_kbps, LogFn log);
    ~DirectDisplay();

    // Creates the Vulkan device the images are allocated on. Call once, before SteamVR uses the
    // component; false (with a log line) when the GPU cannot export DMA-BUFs.
    bool Prepare();
    // Call before Prepare().
    void set_encoder_options(bool intra_only, uint32_t min_qp, bool bottom_up) {
        intra_only_ = intra_only;
        min_qp_ = min_qp;
        bottom_up_ = bottom_up;
    }

    void CreateSwapTextureSet(uint32_t pid, const SwapTextureSetDesc_t* desc, SwapTextureSet_t* out) override;
    void DestroySwapTextureSet(vr::SharedTextureHandle_t handle) override;
    void DestroyAllSwapTextureSets(uint32_t pid) override;
    void GetNextSwapTextureSetIndex(vr::SharedTextureHandle_t handles[2], uint32_t (*indices)[2]) override;
    void SubmitLayer(const SubmitLayerPerEye_t (&eyes)[2]) override;
    void Present(vr::SharedTextureHandle_t sync) override;
    void PostPresent(const Throttling_t* throttling) override;

    struct Stats {
        uint64_t presents = 0, copied = 0, encoded = 0, sent = 0, dropped = 0, failed = 0, bytes = 0;
        uint32_t width = 0, height = 0, format = 0;
        uint64_t encode_ns = 0;
    };
    Stats stats() const;
    std::string encoder_name() const {
        std::lock_guard<std::mutex> lock(name_mutex_);
        return name_;
    }

private:
    struct Set {
        uint32_t pid = 0;
        DmabufImage images[3];
        vr::SharedTextureHandle_t handles[3]{};
        uint32_t next = 0;
        int busy = 0;  // pictures from this set being encoded; it is not freed while above 0
        bool owns(vr::SharedTextureHandle_t h) const {
            return h && (h == handles[0] || h == handles[1] || h == handles[2]);
        }
    };
    struct Frame {
        vr::SharedTextureHandle_t texture[2]{};
        vr::VRTextureBounds_t bounds[2]{};
        vr::HmdMatrix34_t pose{};
        bool have = false;
        uint64_t entered_ns = 0;
        uint64_t id = 0;
    };

    bool connect_ipc();
    Set* set_for(vr::SharedTextureHandle_t h, int& index);  // sets_mutex_ held
    // Waits until no picture of the set is being encoded, then frees it. `lock` holds sets_mutex_.
    void destroy_set(Set& set, std::unique_lock<std::mutex>& lock);
    bool ensure_encoder();
    void worker();
    void log(const char* line) const {
        if (log_) log_(line);
    }

    link::LinkClient& link_;
    PoseFn head_for_frame_;
    uint32_t width_, height_, fps_, bitrate_kbps_;
    LogFn log_;
    bool intra_only_ = true;
    bool bottom_up_ = false;
    uint32_t min_qp_ = 36;

    IPCResourceManager* ipc_ = nullptr;
    DmabufAllocator alloc_;
    bool prepared_ = false;
    std::string render_node_;

    // Swap texture sets. The compositor takes this lock every frame, so it is held only briefly:
    // the worker marks the sets it encodes from as busy instead of holding it.
    mutable std::mutex sets_mutex_;
    std::condition_variable set_idle_;
    std::list<Set> sets_;  // stable addresses while busy
    std::mutex encoder_mutex_;  // encode() against forget() when a set is freed

    std::mutex frame_mutex_;  // guards building_, pending_
    std::condition_variable frame_ready_;
    Frame building_, pending_;
    uint64_t next_id_ = 1;

    std::thread worker_;
    std::atomic<bool> stop_{false};
    std::unique_ptr<VaapiEncoder> encoder_;
    bool encoder_tried_ = false;
    bool config_sent_ = false;
    bool need_keyframe_ = true;
    video::RateController rate_;
    uint32_t applied_kbps_ = 0;
    mutable std::mutex name_mutex_;
    std::string name_;

    std::atomic<uint64_t> presents_{0}, encoded_{0}, sent_{0}, dropped_{0}, failed_{0}, bytes_{0}, encode_ns_{0};
    std::atomic<uint32_t> format_{0};
    uint64_t pace_epoch_ = 0;  // the previous PostPresent wake
};

}  // namespace openlink::linux_vr
