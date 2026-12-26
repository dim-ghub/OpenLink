// Linux display probe: a throwaway SteamVR driver that answers one question per run, "how does
// SteamVR on Linux hand a driver its finished frames?". It adds one headset with a fixed pose and
// logs, to SteamVR's vrserver log (lines start with "OpenLinkProbe"), every display call it gets.
//
// The mode comes from resources/settings/default.vrsettings, key driver_openlink_probe/mode:
//   virtual  a display redirect device with IVRVirtualDisplay (what the Windows driver uses);
//            the manifest needs "redirectsDisplay": true for this mode only
//   direct   the headset exposes IVRDriverDirectModeComponent
//   dmabuf   direct mode with real textures: DMA-BUF images registered through SteamVR's
//            IVRIPCResourceManagerClient_004 (src/linux), read back once to check their content
//   real     the headset claims a real (non-desktop) display and nothing else, so the compositor
//            tries to drive it itself through Vulkan (the path a capture layer would intercept)
//
// In every mode it also sets OPENLINK_PROBE_ENV in vrserver's environment, then looks for that
// variable in each running vrcompositor's environment: if it is there, a driver can switch on a
// Vulkan layer in the compositor without replacing SteamVR's files.
//
// Not part of the shipped driver. It logs sizes, handles and call counts, nothing personal.

#include <dirent.h>
#include <unistd.h>

#include <atomic>
#include <cstdarg>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <iterator>
#include <string>
#include <mutex>
#include <thread>
#include <vector>

#include "linux/dmabuf_images.h"
#include "linux/ipc_resource_manager.h"
#include "openvr_driver.h"

namespace {

constexpr uint32_t kEyeW = 1920, kEyeH = 2080;
constexpr float kFps = 72.f;

void logf(const char* fmt, ...) __attribute__((format(printf, 1, 2)));
void logf(const char* fmt, ...) {
    char buf[512];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(buf, sizeof(buf), fmt, ap);
    va_end(ap);
    std::string line = std::string("OpenLinkProbe ") + buf;
    vr::VRDriverLog()->Log(line.c_str());
    std::fprintf(stderr, "%s\n", line.c_str());
}

uint64_t now_ns() {
    return uint64_t(std::chrono::duration_cast<std::chrono::nanoseconds>(
                        std::chrono::steady_clock::now().time_since_epoch())
                        .count());
}

std::string g_mode = "virtual";

class Display final : public vr::IVRDisplayComponent {
public:
    void GetWindowBounds(int32_t* x, int32_t* y, uint32_t* w, uint32_t* h) override {
        *x = 0;
        *y = 0;
        *w = 2 * kEyeW;
        *h = kEyeH;
        once(calls_bounds_, "GetWindowBounds");
    }
    bool IsDisplayOnDesktop() override {
        once(calls_desktop_, "IsDisplayOnDesktop -> false");
        return false;
    }
    bool IsDisplayRealDisplay() override {
        const bool real = g_mode == "real";
        once(calls_real_, real ? "IsDisplayRealDisplay -> true" : "IsDisplayRealDisplay -> false");
        return real;
    }
    void GetRecommendedRenderTargetSize(uint32_t* w, uint32_t* h) override {
        *w = kEyeW;
        *h = kEyeH;
    }
    void GetEyeOutputViewport(vr::EVREye eye, uint32_t* x, uint32_t* y, uint32_t* w, uint32_t* h) override {
        *x = eye == vr::Eye_Left ? 0 : kEyeW;
        *y = 0;
        *w = kEyeW;
        *h = kEyeH;
    }
    void GetProjectionRaw(vr::EVREye, float* l, float* r, float* t, float* b) override {
        *l = -1.43f;
        *r = 1.43f;
        *t = -1.11f;
        *b = 1.11f;
    }
    vr::DistortionCoordinates_t ComputeDistortion(vr::EVREye, float u, float v) override {
        vr::DistortionCoordinates_t out{};
        for (auto* c : {out.rfRed, out.rfGreen, out.rfBlue}) {
            c[0] = u;
            c[1] = v;
        }
        return out;
    }
    bool ComputeInverseDistortion(vr::HmdVector2_t* out, vr::EVREye, uint32_t, float u, float v) override {
        out->v[0] = u;
        out->v[1] = v;
        return true;
    }

private:
    static void once(std::atomic<int>& n, const char* what) {
        if (n.fetch_add(1) == 0) logf("display: %s", what);
    }
    std::atomic<int> calls_bounds_{0}, calls_desktop_{0}, calls_real_{0};
};

class VirtualDisplay final : public vr::IVRVirtualDisplay {
public:
    void Present(const vr::PresentInfo_t* info, uint32_t size) override {
        const int n = presents_.fetch_add(1) + 1;
        if (n <= 5 || n % 500 == 0)
            logf("virtual: Present #%d info_size=%u handle=0x%llx mode=%d vsync_time=%.4f", n, size,
                 info ? (unsigned long long)info->backbufferTextureHandle : 0ULL, info ? int(info->vsync) : -1,
                 info ? info->flVSyncTimeInSeconds : 0.0);
    }
    void WaitForPresent() override {
        if (waits_.fetch_add(1) == 0) logf("virtual: first WaitForPresent");
        const uint64_t period = uint64_t(1e9 / kFps);
        const uint64_t t = now_ns();
        const uint64_t next = (t / period + 1) * period;
        std::this_thread::sleep_for(std::chrono::nanoseconds(next - t));
    }
    bool GetTimeSinceLastVsync(float* seconds, uint64_t* counter) override {
        if (vsyncs_.fetch_add(1) == 0) logf("virtual: first GetTimeSinceLastVsync");
        const uint64_t period = uint64_t(1e9 / kFps);
        const uint64_t t = now_ns();
        *seconds = float(double(t % period) / 1e9);
        *counter = t / period;
        return true;
    }
    int presents() const { return presents_.load(); }

private:
    std::atomic<int> presents_{0}, waits_{0}, vsyncs_{0};
};

// Direct mode. In "direct" mode it returns no textures (only to see whether it is called). In
// "dmabuf" mode it allocates DMA-BUF images, registers them with SteamVR's resource manager and,
// on the 300th Present, reads the left eye back: mean colour to the log, a quarter-size picture
// to $XDG_RUNTIME_DIR/openlink-probe-left.ppm (what SteamVR drew; nothing else).
class DirectMode final : public vr::IVRDriverDirectModeComponent {
public:
    // The resource manager's IPC connection is not up while the driver is in Init (error 300,
    // VRInitError_IPC_ServerInitFailed), so it is fetched on first use.
    bool init_dmabuf() { return alloc_.init([](const std::string& m) { logf("%s", m.c_str()); }); }
    bool connect_ipc() {
        if (ipc_) return true;
        ipc_ = ulnk::linux_vr::ipc_resource_manager();
        logf("dmabuf: resource manager %s %s", ulnk::linux_vr::kIPCResourceManagerVersion, ipc_ ? "found" : "MISSING");
        if (!ipc_) return false;
        uint32_t n = 0;
        ipc_->GetDmabufFormats(&n, nullptr);
        std::vector<uint32_t> formats(n);
        ipc_->GetDmabufFormats(&n, formats.data());
        std::string list;
        for (uint32_t i = 0; i < n && i < formats.size(); ++i) list += std::string(reinterpret_cast<const char*>(&formats[i]), 4) + " ";
        logf("dmabuf: SteamVR accepts %u DRM formats: %s", n, list.c_str());
        return true;
    }

    void CreateSwapTextureSet(uint32_t pid, const SwapTextureSetDesc_t* d, SwapTextureSet_t* out) override {
        logf("direct: CreateSwapTextureSet pid=%u %ux%u format=%u samples=%u", pid, d ? d->nWidth : 0,
             d ? d->nHeight : 0, d ? d->nFormat : 0, d ? d->nSampleCount : 0);
        if (!out) return;
        *out = SwapTextureSet_t{};
        if (g_mode != "dmabuf" || !d || !connect_ipc()) return;
        const VkFormat format = VkFormat(d->nFormat);
        const uint32_t drm = ulnk::linux_vr::drm_format_for(format);
        uint32_t n = 0;
        ipc_->GetDmabufModifiers(vr::VRApplication_Scene, drm, &n, nullptr);
        std::vector<uint64_t> mods(n);
        ipc_->GetDmabufModifiers(vr::VRApplication_Scene, drm, &n, mods.data());
        mods.resize(n);
        logf("dmabuf: SteamVR accepts %u modifiers for this format", n);
        std::lock_guard<std::mutex> lock(mutex_);
        Set set;
        for (int i = 0; i < 3; ++i) {
            ulnk::linux_vr::DmabufImage& img = set.images[i];
            if (!alloc_.create(d->nWidth, d->nHeight, format, mods, img)) return;
            ulnk::linux_vr::DmabufAttributes a;
            a.width = img.width;
            a.height = img.height;
            a.drm_format = img.drm_format;
            a.drm_modifier = img.modifier;
            a.plane_count = 1;
            a.plane[0] = {img.offset, img.stride, img.fd};
            if (!ipc_->ImportDmabuf(vr::VRApplication_Scene, &a, &set.handles[i])) {
                logf("dmabuf: ImportDmabuf failed");
                return;
            }
            out->rSharedTextureHandles[i] = set.handles[i];
        }
        logf("dmabuf: set ready, handles 0x%llx 0x%llx 0x%llx", (unsigned long long)set.handles[0],
             (unsigned long long)set.handles[1], (unsigned long long)set.handles[2]);
        sets_.push_back(std::move(set));
    }
    void DestroySwapTextureSet(vr::SharedTextureHandle_t h) override {
        std::lock_guard<std::mutex> lock(mutex_);
        for (auto it = sets_.begin(); it != sets_.end(); ++it) {
            if (it->owns(h)) {
                for (auto& img : it->images) alloc_.destroy(img);
                sets_.erase(it);
                logf("dmabuf: set destroyed");
                return;
            }
        }
    }
    void DestroyAllSwapTextureSets(uint32_t pid) override { logf("direct: DestroyAllSwapTextureSets pid=%u", pid); }
    void GetNextSwapTextureSetIndex(vr::SharedTextureHandle_t handles[2], uint32_t (*indices)[2]) override {
        std::lock_guard<std::mutex> lock(mutex_);
        for (int eye = 0; eye < 2; ++eye) {
            Set* s = find(handles[eye]);
            (*indices)[eye] = s ? (s->next = (s->next + 1) % 3) : 0;
        }
    }
    void SubmitLayer(const SubmitLayerPerEye_t (&eyes)[2]) override {
        if (layers_.fetch_add(1) == 0)
            logf("direct: first SubmitLayer left=0x%llx right=0x%llx", (unsigned long long)eyes[0].hTexture,
                 (unsigned long long)eyes[1].hTexture);
        std::lock_guard<std::mutex> lock(mutex_);
        if (!have_layer_) {  // the first layer of the frame is the scene
            left_ = eyes[0].hTexture;
            have_layer_ = true;
        }
    }
    void Present(vr::SharedTextureHandle_t sync) override {
        const int n = presents_.fetch_add(1) + 1;
        if (n <= 3 || n % 500 == 0) logf("direct: Present #%d sync=0x%llx", n, (unsigned long long)sync);
        vr::SharedTextureHandle_t left;
        {
            std::lock_guard<std::mutex> lock(mutex_);
            left = left_;
            have_layer_ = false;
        }
        if ((n == 300 || n == 2000 || n == 5000) && g_mode == "dmabuf") dump(left, n);
    }
    // Paces the compositor to the display rate: without a real display nothing else blocks it.
    void PostPresent(const Throttling_t*) override {
        const uint64_t period = uint64_t(1e9 / kFps);
        const uint64_t t = now_ns();
        std::this_thread::sleep_for(std::chrono::nanoseconds((t / period + 1) * period - t));
    }
    int presents() const { return presents_.load(); }

private:
    struct Set {
        ulnk::linux_vr::DmabufImage images[3];
        vr::SharedTextureHandle_t handles[3]{};
        uint32_t next = 0;
        bool owns(vr::SharedTextureHandle_t h) const { return h && (h == handles[0] || h == handles[1] || h == handles[2]); }
    };
    Set* find(vr::SharedTextureHandle_t h) {
        for (auto& s : sets_)
            if (s.owns(h)) return &s;
        return nullptr;
    }
    void dump(vr::SharedTextureHandle_t handle, int frame) {
        const ulnk::linux_vr::DmabufImage* img = nullptr;
        {
            std::lock_guard<std::mutex> lock(mutex_);
            for (auto& s : sets_)
                for (int i = 0; i < 3; ++i)
                    if (s.handles[i] == handle) img = &s.images[i];
        }
        if (!img) {
            logf("dmabuf: frame %d's left eye is not one of our images (handle 0x%llx)", frame, (unsigned long long)handle);
            return;
        }
        std::vector<uint8_t> px;
        if (!alloc_.read_back(*img, px)) return;
        uint64_t sum[3] = {0, 0, 0};
        for (size_t i = 0; i + 3 < px.size(); i += 4)
            for (int c = 0; c < 3; ++c) sum[c] += px[i + c];
        const uint64_t count = px.size() / 4;
        logf("dmabuf: frame %d left eye %ux%u mean RGB %llu %llu %llu", frame, img->width, img->height,
             (unsigned long long)(sum[0] / count), (unsigned long long)(sum[1] / count), (unsigned long long)(sum[2] / count));
        const char* dir = std::getenv("XDG_RUNTIME_DIR");
        if (!dir) return;
        const std::string path = std::string(dir) + "/openlink-probe-left.ppm";
        FILE* f = std::fopen(path.c_str(), "wb");
        if (!f) return;
        const uint32_t w = img->width / 4, h = img->height / 4;
        std::fprintf(f, "P6\n%u %u\n255\n", w, h);
        for (uint32_t y = 0; y < h; ++y)
            for (uint32_t x = 0; x < w; ++x) std::fwrite(&px[(size_t(y) * 4 * img->width + x * 4) * 4], 1, 3, f);
        std::fclose(f);
        logf("dmabuf: wrote a quarter-size picture of it");
    }

    ulnk::linux_vr::IPCResourceManager* ipc_ = nullptr;
    ulnk::linux_vr::DmabufAllocator alloc_;
    std::mutex mutex_;
    std::vector<Set> sets_;
    vr::SharedTextureHandle_t left_ = 0;
    bool have_layer_ = false;
    std::atomic<int> layers_{0}, presents_{0};
};

Display g_display;
VirtualDisplay g_virtual;
DirectMode g_direct;

vr::DriverPose_t fixed_pose() {
    vr::DriverPose_t p{};
    p.qWorldFromDriverRotation.w = p.qDriverFromHeadRotation.w = p.qRotation.w = 1.0;
    p.vecPosition[1] = 1.6;
    p.poseIsValid = p.deviceIsConnected = true;
    p.result = vr::TrackingResult_Running_OK;
    return p;
}

class Headset final : public vr::ITrackedDeviceServerDriver {
public:
    vr::EVRInitError Activate(uint32_t index) override {
        index_ = index;
        auto* p = vr::VRProperties();
        auto c = p->TrackedDeviceToPropertyContainer(index);
        p->SetStringProperty(c, vr::Prop_ModelNumber_String, "OpenLink Linux Probe");
        p->SetStringProperty(c, vr::Prop_ManufacturerName_String, "OpenLink");
        p->SetStringProperty(c, vr::Prop_TrackingSystemName_String, "openlink_probe");
        p->SetFloatProperty(c, vr::Prop_DisplayFrequency_Float, kFps);
        p->SetFloatProperty(c, vr::Prop_UserIpdMeters_Float, 0.064f);
        p->SetFloatProperty(c, vr::Prop_SecondsFromVsyncToPhotons_Float, 0.02f);
        p->SetBoolProperty(c, vr::Prop_IsOnDesktop_Bool, false);
        p->SetBoolProperty(c, vr::Prop_HasDisplayComponent_Bool, true);
        p->SetBoolProperty(c, vr::Prop_HasDriverDirectModeComponent_Bool, g_mode == "direct" || g_mode == "dmabuf");
        p->SetBoolProperty(c, vr::Prop_HasVirtualDisplayComponent_Bool, false);
        logf("headset activated as device %u (mode %s)", index, g_mode.c_str());
        return vr::VRInitError_None;
    }
    void Deactivate() override { index_ = vr::k_unTrackedDeviceIndexInvalid; }
    void EnterStandby() override {}
    void* GetComponent(const char* name) override {
        if (!name) return nullptr;
        logf("headset: GetComponent %s", name);
        if (std::strcmp(name, vr::IVRDisplayComponent_Version) == 0) return &g_display;
        if ((g_mode == "direct" || g_mode == "dmabuf") && std::strcmp(name, vr::IVRDriverDirectModeComponent_Version) == 0)
            return &g_direct;
        return nullptr;
    }
    void DebugRequest(const char*, char* r, uint32_t n) override {
        if (r && n) r[0] = '\0';
    }
    vr::DriverPose_t GetPose() override { return fixed_pose(); }
    uint32_t index() const { return index_; }

private:
    uint32_t index_ = vr::k_unTrackedDeviceIndexInvalid;
};

class Redirect final : public vr::ITrackedDeviceServerDriver {
public:
    vr::EVRInitError Activate(uint32_t index) override {
        auto c = vr::VRProperties()->TrackedDeviceToPropertyContainer(index);
        vr::VRProperties()->SetStringProperty(c, vr::Prop_ModelNumber_String, "OpenLink probe redirect");
        logf("redirect activated as device %u", index);
        return vr::VRInitError_None;
    }
    void Deactivate() override {}
    void EnterStandby() override {}
    void* GetComponent(const char* name) override {
        if (!name) return nullptr;
        logf("redirect: GetComponent %s", name);
        return std::strcmp(name, vr::IVRVirtualDisplay_Version) == 0 ? &g_virtual : nullptr;
    }
    void DebugRequest(const char*, char* r, uint32_t n) override {
        if (r && n) r[0] = '\0';
    }
    vr::DriverPose_t GetPose() override { return fixed_pose(); }
};

// Reads /proc/<pid>/cmdline and /proc/<pid>/environ of every vrcompositor process and logs
// whether our marker variable is present. Logs only the marker's presence and the Vulkan layer
// variables' names, not their values or anything else from the environment.
void check_compositor_environment() {
    DIR* d = opendir("/proc");
    if (!d) return;
    int found = 0;
    while (dirent* e = readdir(d)) {
        const char* name = e->d_name;
        if (*name < '0' || *name > '9') continue;
        const std::string base = std::string("/proc/") + name;
        std::ifstream cmd(base + "/cmdline", std::ios::binary);
        std::string argv0;
        std::getline(cmd, argv0, '\0');
        const auto slash = argv0.rfind('/');
        const std::string exe = slash == std::string::npos ? argv0 : argv0.substr(slash + 1);
        if (exe != "vrcompositor" && exe != "vrcompositor-launcher") continue;
        ++found;
        std::ifstream env(base + "/environ", std::ios::binary);
        const std::string all((std::istreambuf_iterator<char>(env)), std::istreambuf_iterator<char>());
        const bool marker = all.find(std::string("OPENLINK_PROBE_ENV=1")) != std::string::npos;
        std::string vk;
        for (const char* var : {"VK_INSTANCE_LAYERS=", "VK_LAYER_PATH=", "VK_ADD_LAYER_PATH=",
                                "VK_LOADER_LAYERS_ENABLE=", "VK_LOADER_LAYERS_DISABLE=", "LD_PRELOAD="}) {
            if (all.find(std::string("\0", 1) + var) != std::string::npos || all.rfind(var, 0) == 0) {
                vk += std::string(var, std::strlen(var) - 1) + " ";
            }
        }
        logf("compositor process %s (%s): marker %s; set: %s", name, exe.c_str(),
             marker ? "PRESENT" : "absent", vk.empty() ? "(no Vulkan layer variables)" : vk.c_str());
    }
    closedir(d);
    if (found == 0) logf("no vrcompositor process found yet");
}

class Provider final : public vr::IServerTrackedDeviceProvider {
public:
    vr::EVRInitError Init(vr::IVRDriverContext* context) override {
        VR_INIT_SERVER_DRIVER_CONTEXT(context);
        char mode[32]{};
        vr::EVRSettingsError err = vr::VRSettingsError_None;
        vr::VRSettings()->GetString("driver_openlink_probe", "mode", mode, sizeof(mode), &err);
        if (err == vr::VRSettingsError_None && mode[0]) g_mode = mode;
        setenv("OPENLINK_PROBE_ENV", "1", 1);
        logf("init in vrserver pid %d, mode %s; set OPENLINK_PROBE_ENV in this process", int(getpid()),
             g_mode.c_str());
        if (g_mode == "dmabuf" && !g_direct.init_dmabuf()) logf("dmabuf: setup failed; the compositor will not start");
        if (g_mode == "virtual") {
            if (!vr::VRServerDriverHost()->TrackedDeviceAdded("openlink-probe-redirect",
                                                              vr::TrackedDeviceClass_DisplayRedirect, &redirect_))
                logf("could not add the display redirect");
        }
        if (!vr::VRServerDriverHost()->TrackedDeviceAdded("openlink-probe-hmd", vr::TrackedDeviceClass_HMD, &headset_))
            logf("could not add the headset");
        started_ns_ = now_ns();
        return vr::VRInitError_None;
    }
    void Cleanup() override {
        logf("cleanup: virtual presents %d, direct presents %d", g_virtual.presents(), g_direct.presents());
    }
    const char* const* GetInterfaceVersions() override { return ulnk::linux_vr::interface_versions(); }
    void RunFrame() override {
        if (headset_.index() != vr::k_unTrackedDeviceIndexInvalid)
            vr::VRServerDriverHost()->TrackedDevicePoseUpdated(headset_.index(), fixed_pose(), sizeof(vr::DriverPose_t));
        vr::VREvent_t ev{};
        while (vr::VRServerDriverHost()->PollNextEvent(&ev, sizeof(ev))) {
        }
        const uint64_t t = now_ns();
        // Check the compositor at 10 s and 30 s, then report frame counts every 30 s.
        if (!checked_10_ && t - started_ns_ > 10'000'000'000ULL) {
            checked_10_ = true;
            check_compositor_environment();
        }
        if (t - last_report_ns_ > 30'000'000'000ULL && t - started_ns_ > 30'000'000'000ULL) {
            last_report_ns_ = t;
            check_compositor_environment();
            logf("so far: virtual presents %d, direct presents %d", g_virtual.presents(), g_direct.presents());
        }
    }
    bool ShouldBlockStandbyMode() override { return false; }
    void EnterStandby() override {}
    void LeaveStandby() override {}

private:
    Headset headset_;
    Redirect redirect_;
    uint64_t started_ns_ = 0, last_report_ns_ = 0;
    bool checked_10_ = false;
};

Provider g_provider;

}  // namespace

extern "C" __attribute__((visibility("default"))) void* HmdDriverFactory(const char* name, int* error) {
    if (name && std::strcmp(name, vr::IServerTrackedDeviceProvider_Version) == 0) return &g_provider;
    if (error) *error = vr::VRInitError_Init_InterfaceNotFound;
    return nullptr;
}
