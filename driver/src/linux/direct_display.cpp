#include "linux/direct_display.h"

#include <algorithm>
#include <chrono>
#include <cstdio>
#include <cstdlib>

namespace openlink::linux_vr {

namespace {

uint64_t now_ns() {
    return uint64_t(std::chrono::duration_cast<std::chrono::nanoseconds>(
                        std::chrono::steady_clock::now().time_since_epoch())
                        .count());
}

uint32_t micros(uint64_t ns) {
    const uint64_t us = ns / 1000;
    return us > 0xffffffffULL ? 0xffffffffu : uint32_t(us);
}

}  // namespace

DirectDisplay::DirectDisplay(link::LinkClient& link, PoseFn head_for_frame, uint32_t width, uint32_t height,
                             uint32_t fps, uint32_t bitrate_kbps, LogFn log)
    : link_(link),
      head_for_frame_(std::move(head_for_frame)),
      width_(width),
      height_(height),
      fps_(fps ? fps : 72),
      bitrate_kbps_(bitrate_kbps),
      log_(std::move(log)),
      rate_(bitrate_kbps, fps ? fps : 72) {}

DirectDisplay::~DirectDisplay() {
    stop_ = true;
    frame_ready_.notify_all();
    if (worker_.joinable()) worker_.join();
    std::unique_lock<std::mutex> lock(sets_mutex_);
    for (auto& set : sets_) destroy_set(set, lock);
    sets_.clear();
    lock.unlock();
    encoder_.reset();
}

bool DirectDisplay::Prepare() {
    if (prepared_) return true;
    if (!alloc_.init([this](const std::string& m) { log(("OpenLink " + m).c_str()); })) {
        log("OpenLink: this GPU cannot share images with SteamVR (Vulkan DMA-BUF export).");
        return false;
    }
    const char* forced = std::getenv("OPENLINK_VAAPI_DEVICE");
    render_node_ = forced && *forced ? forced : alloc_.render_node();
    if (render_node_.empty()) render_node_ = "/dev/dri/renderD128";
    prepared_ = true;
    worker_ = std::thread(&DirectDisplay::worker, this);
    return true;
}

// The resource manager's IPC connection is not up while the driver is in Init (error 300,
// VRInitError_IPC_ServerInitFailed), so it is fetched on first use.
bool DirectDisplay::connect_ipc() {
    if (ipc_) return true;
    ipc_ = ipc_resource_manager();
    if (!ipc_) log("OpenLink: SteamVR's resource manager (" "IVRIPCResourceManagerClient_004" ") is missing.");
    return ipc_ != nullptr;
}

void DirectDisplay::CreateSwapTextureSet(uint32_t pid, const SwapTextureSetDesc_t* desc, SwapTextureSet_t* out) {
    if (!out) return;
    *out = SwapTextureSet_t{};
    if (!desc || !prepared_ || !connect_ipc()) return;
    const VkFormat format = VkFormat(desc->nFormat);
    const uint32_t drm = drm_format_for(format);
    if (!drm) {
        char line[96];
        std::snprintf(line, sizeof(line), "OpenLink: unsupported swap texture format %u.", desc->nFormat);
        log(line);
        return;
    }
    format_ = desc->nFormat;
    uint32_t n = 0;
    ipc_->GetDmabufModifiers(vr::VRApplication_Scene, drm, &n, nullptr);
    std::vector<uint64_t> mods(n);
    if (n) ipc_->GetDmabufModifiers(vr::VRApplication_Scene, drm, &n, mods.data());
    mods.resize(std::min<size_t>(n, mods.size()));

    Set set;
    set.pid = pid;
    bool ok = true;
    for (int i = 0; i < 3 && ok; ++i) {
        DmabufImage& img = set.images[i];
        ok = alloc_.create(desc->nWidth, desc->nHeight, format, mods, img);
        if (!ok) break;
        DmabufAttributes a;
        a.width = img.width;
        a.height = img.height;
        a.drm_format = img.drm_format;
        a.drm_modifier = img.modifier;
        a.plane_count = 1;
        a.plane[0] = {img.offset, img.stride, img.fd};
        ok = ipc_->ImportDmabuf(vr::VRApplication_Scene, &a, &set.handles[i]);
        if (!ok) log("OpenLink: SteamVR refused a shared image (ImportDmabuf).");
    }
    std::unique_lock<std::mutex> lock(sets_mutex_);
    if (!ok) {
        destroy_set(set, lock);
        return;
    }
    for (int i = 0; i < 3; ++i) out->rSharedTextureHandles[i] = set.handles[i];
    char line[128];
    std::snprintf(line, sizeof(line), "OpenLink swap textures %ux%u format %u ready (modifier 0x%llx).", desc->nWidth,
                  desc->nHeight, desc->nFormat, (unsigned long long)set.images[0].modifier);
    log(line);
    sets_.push_back(std::move(set));
}

void DirectDisplay::destroy_set(Set& set, std::unique_lock<std::mutex>& lock) {
    set_idle_.wait(lock, [&] { return set.busy == 0; });
    {
        std::lock_guard<std::mutex> enc(encoder_mutex_);
        for (auto& img : set.images)
            if (img.fd >= 0 && encoder_) encoder_->forget(img);
    }
    for (auto& img : set.images)
        if (img.fd >= 0) alloc_.destroy(img);
    // SteamVR drops its own references with the handles; nothing to release on our side.
}

void DirectDisplay::DestroySwapTextureSet(vr::SharedTextureHandle_t handle) {
    std::unique_lock<std::mutex> lock(sets_mutex_);
    for (auto it = sets_.begin(); it != sets_.end(); ++it)
        if (it->owns(handle)) {
            destroy_set(*it, lock);
            sets_.erase(it);
            return;
        }
}

void DirectDisplay::DestroyAllSwapTextureSets(uint32_t pid) {
    std::unique_lock<std::mutex> lock(sets_mutex_);
    for (auto it = sets_.begin(); it != sets_.end();) {
        if (it->pid == pid) {
            destroy_set(*it, lock);
            it = sets_.erase(it);
        } else {
            ++it;
        }
    }
}

void DirectDisplay::GetNextSwapTextureSetIndex(vr::SharedTextureHandle_t handles[2], uint32_t (*indices)[2]) {
    std::lock_guard<std::mutex> lock(sets_mutex_);
    for (int eye = 0; eye < 2; ++eye) {
        Set* found = nullptr;
        for (auto& s : sets_)
            if (s.owns(handles[eye])) found = &s;
        (*indices)[eye] = found ? (found->next = (found->next + 1) % 3) : 0;
    }
}

DirectDisplay::Set* DirectDisplay::set_for(vr::SharedTextureHandle_t h, int& index) {
    for (auto& s : sets_)
        for (int i = 0; i < 3; ++i)
            if (s.handles[i] == h) {
                index = i;
                return &s;
            }
    return nullptr;
}

void DirectDisplay::SubmitLayer(const SubmitLayerPerEye_t (&eyes)[2]) {
    std::lock_guard<std::mutex> lock(frame_mutex_);
    if (building_.have) return;  // the first layer of a frame is the scene; overlays are not composited
    for (int e = 0; e < 2; ++e) {
        building_.texture[e] = eyes[e].hTexture;
        building_.bounds[e] = eyes[e].bounds;
    }
    building_.pose = eyes[0].mHmdPose;
    building_.have = true;
}

void DirectDisplay::Present(vr::SharedTextureHandle_t) {
    ++presents_;
    const uint64_t t = now_ns();
    std::lock_guard<std::mutex> lock(frame_mutex_);
    if (!building_.have) return;
    if (pending_.have) ++dropped_;  // the worker had not taken the previous one yet
    pending_ = building_;
    pending_.entered_ns = t;
    pending_.id = next_id_++;
    building_ = Frame{};
    frame_ready_.notify_one();
}

void DirectDisplay::PostPresent(const Throttling_t*) {
    // One frame period after the previous wake. A frame that ran late is not pushed to the next
    // period boundary (that halved the rate whenever the compositor overran slightly); the schedule
    // only restarts from now when it has fallen more than a period behind.
    const uint64_t period = uint64_t(1e9 / double(fps_));
    const uint64_t t = now_ns();
    uint64_t target = pace_epoch_ ? pace_epoch_ + period : t;
    if (target + period < t) target = t;
    if (target > t) std::this_thread::sleep_for(std::chrono::nanoseconds(target - t));
    pace_epoch_ = target;
}

bool DirectDisplay::ensure_encoder() {
    if (encoder_) return true;
    if (encoder_tried_) return false;
    encoder_tried_ = true;
    video::EncoderParams params;
    params.width = width_;
    params.height = height_;
    params.fps = fps_;
    rate_.reset();
    applied_kbps_ = rate_.cap();
    params.bitrate_kbps = applied_kbps_;
    params.intra_only = intra_only_;
    params.min_qp = min_qp_;
    params.bottom_up = bottom_up_;
    std::string reason;
    auto made = VaapiEncoder::create(render_node_.c_str(), params, reason);
    {
        std::lock_guard<std::mutex> lock(encoder_mutex_);  // destroy_set() reads encoder_
        encoder_ = std::move(made);
    }
    {
        std::lock_guard<std::mutex> lock(name_mutex_);
        name_ = encoder_ ? encoder_->name() : "";
    }
    char line[256];
    if (encoder_)
        std::snprintf(line, sizeof(line), "OpenLink encoder %s ready at %ux%u.", encoder_->name(), width_, height_);
    else
        std::snprintf(line, sizeof(line), "OpenLink has no encoder: %s. Frames are dropped.", reason.c_str());
    log(line);
    return encoder_ != nullptr;
}

void DirectDisplay::worker() {
    while (!stop_.load()) {
        Frame frame;
        {
            std::unique_lock<std::mutex> lock(frame_mutex_);
            frame_ready_.wait_for(lock, std::chrono::milliseconds(50), [&] { return stop_.load() || pending_.have; });
            if (!pending_.have) continue;
            frame = pending_;
            pending_ = Frame{};
        }
        if (link_.take_keyframe_request()) need_keyframe_ = true;
        if (!link_.connected()) {
            ++dropped_;
            need_keyframe_ = true;
            continue;
        }
        if (!ensure_encoder()) {
            ++dropped_;
            continue;
        }
        if (!config_sent_) {
            link::StreamConfigMsg config;
            config.width = width_;
            config.height = height_;
            config.fps_milli = fps_ * 1000;
            config.bitrate_kbps = bitrate_kbps_;
            config_sent_ = link_.send_config(config);
        }
        // The server lowers the share when the network or the headset cannot keep up.
        const uint32_t share = link_.snapshot().rate_percent;
        const uint32_t steered = intra_only_ ? rate_.cap() : rate_.rate(need_keyframe_);
        const uint32_t want_kbps =
            std::max(uint32_t(uint64_t(steered) * std::min(share, 100u) / 100), std::min(steered, 5000u));
        if (want_kbps != applied_kbps_ && encoder_->set_bitrate(want_kbps)) applied_kbps_ = want_kbps;

        video::EncodedFrame out;
        std::string error;
        const uint64_t started = now_ns();
        bool ok = false;
        Set* sets[2] = {nullptr, nullptr};
        DmabufImage images[2];
        {
            std::lock_guard<std::mutex> lock(sets_mutex_);
            for (int e = 0; e < 2; ++e) {
                int index = 0;
                sets[e] = set_for(frame.texture[e], index);
                if (sets[e]) {
                    images[e] = sets[e]->images[index];
                    ++sets[e]->busy;
                }
            }
        }
        if (!sets[0] || !sets[1]) {
            error = "the frame's images are not ours";
        } else {
            const auto& bl = frame.bounds[0];
            const auto& br = frame.bounds[1];
            const EyeSource l{&images[0], bl.uMin, bl.vMin, bl.uMax, bl.vMax};
            const EyeSource r{&images[1], br.uMin, br.vMin, br.uMax, br.vMax};
            std::lock_guard<std::mutex> enc(encoder_mutex_);
            ok = encoder_->encode(l, r, need_keyframe_, out, error);
        }
        {
            std::lock_guard<std::mutex> lock(sets_mutex_);
            for (Set* set : sets)
                if (set) --set->busy;
        }
        set_idle_.notify_all();
        encode_ns_ += now_ns() - started;
        if (!ok) {
            ++failed_;
            if (failed_.load() <= 5 || failed_.load() % 500 == 0) {
                const std::string line = "OpenLink encoder error: " + error;
                log(line.c_str());
            }
            need_keyframe_ = true;
            continue;
        }
        if (!intra_only_ && !rate_.picture(out.data.size(), out.keyframe)) {
            ++dropped_;
            need_keyframe_ = true;  // later pictures would predict from the dropped one
            continue;
        }
        if (intra_only_ && out.data.size() > video::kMaxPicture) {
            ++dropped_;
            continue;
        }
        ++encoded_;
        link::FrameMsg msg;
        msg.id = frame.id;
        msg.keyframe = out.keyframe;
        if (head_for_frame_) msg.render_pose = head_for_frame_(frame.pose, true, now_ns() - frame.entered_ns);
        const uint64_t sending = now_ns();
        msg.has_timing = true;
        msg.timing.copy_us = 0;  // no copy: the encoder reads the compositor's image
        msg.timing.wait_us = micros(started - frame.entered_ns);
        msg.timing.encode_us = micros(sending - started);
        msg.timing.age_us = micros(sending - frame.entered_ns);
        msg.data = out.data.data();
        msg.size = uint32_t(out.data.size());
        if (link_.send_frame(msg)) {
            ++sent_;
            bytes_ += out.data.size();
            if (out.keyframe) need_keyframe_ = false;
        } else {
            ++dropped_;
            need_keyframe_ = true;
        }
    }
}

DirectDisplay::Stats DirectDisplay::stats() const {
    Stats s;
    s.presents = presents_.load();
    s.copied = 0;
    s.encoded = encoded_.load();
    s.sent = sent_.load();
    s.dropped = dropped_.load();
    s.failed = failed_.load();
    s.bytes = bytes_.load();
    s.width = width_;
    s.height = height_;
    s.format = format_.load();
    s.encode_ns = encode_ns_.load();
    return s;
}

}  // namespace openlink::linux_vr
