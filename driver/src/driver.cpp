// OpenLink SteamVR driver: the OpenVR device model. It owns no network protocol of its own; the
// OpenLink server (Rust) talks to the headset and this driver talks to the server over the
// loopback driver link (docs/driver-link.md).
//
// The headset device carries a direct-mode component: the compositor renders into DMA-BUF images
// the driver allocates, and the driver encodes them with VA-API (linux/, docs/linux-driver.md).

#include <atomic>
#include <chrono>
#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <ctime>
#include <memory>
#include <mutex>
#include <thread>

#include "device/chaperone.h"
#include "device/input_profile.h"
#include "device/pose_math.h"
#include "link/exit_watch.h"
#include "link/link_client.h"
#include "openvr_driver.h"
#include "linux/direct_display.h"
#include "linux/ipc_resource_manager.h"

namespace {

using openlink::link::ControllerEntry;
using openlink::link::LinkClient;
using openlink::link::LinkSnapshot;
namespace dev = openlink::device;

constexpr uint64_t kStaleNs = 500'000'000ULL;  // tracking older than this is "lost"

using Sink = openlink::linux_vr::DirectDisplay;

uint64_t steady_ns() {
    return uint64_t(std::chrono::duration_cast<std::chrono::nanoseconds>(
                        std::chrono::steady_clock::now().time_since_epoch())
                        .count());
}

void log(const char* message) { vr::VRDriverLog()->Log(message); }

// ---- HMD display geometry --------------------------------------------------------------

// Size of one eye's picture; the stream is both eyes side by side. Set from the driver settings
// before SteamVR asks (eye_width, eye_height).
uint32_t g_fps = 72;
// Time from SteamVR's idea of the display moment to light reaching the eyes: the encode, the
// network, the headset's decode. SteamVR extrapolates the controllers that far ahead (milliseconds).
float g_photon_ms = 25.f;
// How much more of the picture the centre gets than the edges (0 to 1; the server's
// --sharp-centre). A flat projection gives the edges the most pixels per degree. The server's mesh
// puts the resampled picture back; both use the same function (media::centre_bias_to_display).
float g_bias = 0.f;
float bias_to_display(float t, float strength) {
    const float a = 1.f - 0.6f * strength;
    const float s = 2.f * t - 1.f;
    return (a * s + (1.f - a) * s * s * s + 1.f) / 2.f;
}
float display_to_bias(float x, float strength) {
    float lo = 0.f, hi = 1.f;
    for (int i = 0; i < 40; ++i) {
        const float mid = (lo + hi) / 2.f;
        (bias_to_display(mid, strength) < x ? lo : hi) = mid;
    }
    return (lo + hi) / 2.f;
}
uint32_t g_eye_w = 960;
uint32_t g_eye_h = 1088;
// Left eye's field of view as tangents: up, down, outward (left), inward (right). The right eye is
// its mirror image. Set from the server's link file (fov_up, fov_down, fov_out, fov_in, in
// thousandths), which names the same field of view to the headset with every picture.
// The default is about 110 by 96 degrees with a little overscan.
float g_fov[4] = {1.277f, 1.277f, 1.642f, 1.642f};

bool read_whole(const std::string& path, std::string& out) {
    FILE* f = std::fopen(path.c_str(), "rb");
    if (!f) return false;
    out.clear();
    char buf[4096];
    size_t n;
    while ((n = std::fread(buf, 1, sizeof(buf), f)) > 0 && out.size() < (1u << 20)) out.append(buf, n);
    std::fclose(f);
    return !out.empty();
}
bool write_whole(const std::string& path, const std::string& text) {
    const std::string temp = path + ".new";
    FILE* f = std::fopen(temp.c_str(), "wb");
    if (!f) return false;
    const bool ok = std::fwrite(text.data(), 1, text.size(), f) == text.size();
    if (std::fclose(f) != 0 || !ok || std::rename(temp.c_str(), path.c_str()) != 0) {
        std::remove(temp.c_str());
        return false;
    }
    return true;
}
std::string resource_path(const char* name) {
    char buf[1024] = {};
    const uint32_t n = vr::VRResources()->GetResourceFullPath(name, "", buf, sizeof(buf));
    return n > 0 && n <= sizeof(buf) ? std::string(buf) : std::string();
}

// The controllers' input profile (device/input_profile.h): written once per start into the link
// folder from SteamVR's own Touch files; SteamVR's unchanged profile if that fails.
const std::string& input_profile() {
    static const std::string path = [] {
        const std::string fallback = "{oculus}/input/touch_profile.json";
        const std::string dir = openlink::link::link_dir();
        std::string profile, bindings;
        const std::string from = resource_path("{oculus}/input/touch_profile.json");
        const size_t slash = from.rfind('/');
        if (dir.empty() || slash == std::string::npos || !read_whole(from, profile) ||
            !read_whole(from.substr(0, slash + 1) + "vrcompositor_bindings_touch.json", bindings)) {
            log("OpenLink: SteamVR's Touch profile was not found; the Meta button stays unmapped.");
            return fallback;
        }
        const std::string bindings_path = dir + "/" + dev::kCompositorBindings;
        const auto p = dev::profile_for_meta(profile, bindings_path);
        const auto b = dev::compositor_for_meta(bindings);
        const std::string out = dir + "/openlink_touch_profile.json";
        if (p.empty() || b.empty() || !write_whole(bindings_path, b) || !write_whole(out, p)) {
            log("OpenLink: SteamVR's Touch profile has an unexpected form; the Meta button stays unmapped.");
            return fallback;
        }
        return out;
    }();
    return path;
}

// Approximate geometry: not calibrated for any headset.
class Display final : public vr::IVRDisplayComponent {
public:
    void GetWindowBounds(int32_t* x, int32_t* y, uint32_t* w, uint32_t* h) override {
        *x = 0;
        *y = 0;
        *w = 2 * g_eye_w;
        *h = g_eye_h;
    }
    bool IsDisplayOnDesktop() override { return false; }
    bool IsDisplayRealDisplay() override { return false; }
    void GetRecommendedRenderTargetSize(uint32_t* w, uint32_t* h) override {
        *w = g_eye_w;
        *h = g_eye_h;
        if (g_bias > 0.f) {
            // The centre is read from a render that has its pixels spread flat; rendering a little
            // larger keeps the centre from being under-sampled. Costs the game up to 1.35 per side.
            const float scale = 1.f + 0.35f * g_bias;
            *w = uint32_t(g_eye_w * scale + 8) / 16 * 16;
            *h = uint32_t(g_eye_h * scale + 8) / 16 * 16;
        }
    }
    void GetEyeOutputViewport(vr::EVREye eye, uint32_t* x, uint32_t* y, uint32_t* w, uint32_t* h) override {
        *x = eye == vr::Eye_Left ? 0 : g_eye_w;
        *y = 0;
        *w = g_eye_w;
        *h = g_eye_h;
    }
    // The server's field of view (g_fov): the headset places each picture by it, so the two must
    // match. It includes some overscan, so the headset has picture to reproject into when the head
    // moves between render and display. OpenVR's vertical pair is the other way round from the
    // headset's: the scene's upper edge is at `bottom` (with the picture sent bottom-up, as Disco
    // wants it). With top = -up the picture showed up and down exchanged (one Quest 3).
    static void projection(vr::EVREye eye, float* l, float* r, float* t, float* b) {
        const bool left = eye == vr::Eye_Left;
        *l = -(left ? g_fov[2] : g_fov[3]);
        *r = left ? g_fov[3] : g_fov[2];
        *t = -g_fov[1];
        *b = g_fov[0];
    }
    void GetProjectionRaw(vr::EVREye eye, float* l, float* r, float* t, float* b) override {
        projection(eye, l, r, t, b);
    }
    // `u`, `v` is a point of the picture the headset gets; the result is where in the eye's
    // rendered image it comes from. Flat projection: the same point. With a sharper centre the
    // picture's centre covers less of the render (media::centre_bias_to_display).
    vr::DistortionCoordinates_t ComputeDistortion(vr::EVREye, float u, float v) override {
        vr::DistortionCoordinates_t out{};
        const float su = g_bias > 0.f ? bias_to_display(u, g_bias) : u;
        const float sv = g_bias > 0.f ? bias_to_display(v, g_bias) : v;
        for (auto* channel : {out.rfRed, out.rfGreen, out.rfBlue}) {
            channel[0] = su;
            channel[1] = sv;
        }
        return out;
    }
    bool ComputeInverseDistortion(vr::HmdVector2_t* out, vr::EVREye, uint32_t, float u, float v) override {
        out->v[0] = u;
        out->v[1] = v;
        if (g_bias > 0.f) {
            out->v[0] = display_to_bias(u, g_bias);
            out->v[1] = display_to_bias(v, g_bias);
        }
        return true;
    }
};

// ---- Devices -------------------------------------------------------------------------

class Device : public vr::ITrackedDeviceServerDriver {
public:
    uint32_t index() const { return index_.load(); }
    bool active() const { return index_.load() != vr::k_unTrackedDeviceIndexInvalid; }
    void EnterStandby() override {}
    void DebugRequest(const char*, char* response, uint32_t length) override {
        if (response && length) response[0] = '\0';
    }
    vr::DriverPose_t GetPose() override {
        std::lock_guard<std::mutex> lock(pose_mutex_);
        return pose_;
    }
    void Publish(const vr::DriverPose_t& pose) {
        if (!active()) return;
        {
            std::lock_guard<std::mutex> lock(pose_mutex_);
            pose_ = pose;
        }
        vr::VRServerDriverHost()->TrackedDevicePoseUpdated(index(), pose, sizeof(pose));
    }

protected:
    std::atomic<uint32_t> index_{vr::k_unTrackedDeviceIndexInvalid};
    std::mutex pose_mutex_;
    vr::DriverPose_t pose_ = dev::invalid_pose();
};

class Headset final : public Device {
public:
    vr::EVRInitError Activate(uint32_t index) override {
        index_ = index;
        auto c = vr::VRProperties()->TrackedDeviceToPropertyContainer(index);
        auto* p = vr::VRProperties();
        p->SetStringProperty(c, vr::Prop_TrackingSystemName_String, "OpenLink");
        p->SetStringProperty(c, vr::Prop_ModelNumber_String, "OpenLink Headset");
        p->SetStringProperty(c, vr::Prop_ManufacturerName_String, "OpenLink");
        p->SetStringProperty(c, vr::Prop_NamedIconPathDeviceReady_String, "{oculus}/icons/quest_headset_ready.png");
        p->SetStringProperty(c, vr::Prop_NamedIconPathDeviceOff_String, "{oculus}/icons/quest_headset_off.png");
        p->SetStringProperty(c, vr::Prop_NamedIconPathDeviceSearching_String,
                             "{oculus}/icons/quest_headset_searching.gif");
        p->SetFloatProperty(c, vr::Prop_UserIpdMeters_Float, 0.064f);
        p->SetFloatProperty(c, vr::Prop_DisplayFrequency_Float, float(g_fps));
        p->SetFloatProperty(c, vr::Prop_SecondsFromVsyncToPhotons_Float, g_photon_ms / 1000.f);
        p->SetBoolProperty(c, vr::Prop_IsOnDesktop_Bool, false);
        // The compositor renders into images the driver hands it (direct mode).
        p->SetBoolProperty(c, vr::Prop_HasDisplayComponent_Bool, true);
        p->SetBoolProperty(c, vr::Prop_HasDriverDirectModeComponent_Bool, direct_ != nullptr);
        p->SetBoolProperty(c, vr::Prop_HasVirtualDisplayComponent_Bool, false);
        // SteamVR puts a still headset into standby after a few seconds and then stops rendering;
        // without a proximity sensor only movement wakes it. The sensor reads "worn" while the
        // headset is connected (set_worn).
        p->SetBoolProperty(c, vr::Prop_ContainsProximitySensor_Bool, true);
        if (vr::VRDriverInput()->CreateBooleanComponent(c, "/proximity", &proximity_) != vr::VRInputError_None)
            proximity_ = vr::k_ulInvalidInputComponentHandle;
        worn_ = false;
        // The play space (device/chaperone.h). SteamVR checks it as soon as the headset is
        // added and otherwise starts Room Setup, so it is given now with the seated origin at the
        // expected eye height, and again with the first head pose.
        p->SetUint64Property(c, vr::Prop_CurrentUniverseId_Uint64, dev::kUniverseId);
        p->SetBoolProperty(c, vr::Prop_DriverProvidedChaperoneVisibility_Bool, false);
        {
            const double eye[3] = {0.0, eye_height_, 0.0}, ahead[4] = {0.0, 0.0, 0.0, 1.0};
            if (!write_chaperone(dev::origin_at(eye, ahead))) log("OpenLink could not give SteamVR the play space.");
        }
        chaperone_ = false;
        log("OpenLink headset activated.");
        return vr::VRInitError_None;
    }
    void Deactivate() override { index_ = vr::k_unTrackedDeviceIndexInvalid; }
    void* GetComponent(const char* name) override {
        if (!name) return nullptr;
        if (std::strcmp(name, vr::IVRDisplayComponent_Version) == 0) return &display_;
        if (direct_ && std::strcmp(name, vr::IVRDriverDirectModeComponent_Version) == 0) return direct_;
        return nullptr;
    }
    // Linux: the direct-mode component; set before the headset is added.
    void set_direct(vr::IVRDriverDirectModeComponent* direct) { direct_ = direct; }
    // The seated origin's height before the first head pose: the floor offset, as the headset's
    // origin is at eye level. Set before the headset is added.
    void set_eye_height(double metres) { eye_height_ = metres; }
    // Moves the seated origin to the first tracked head pose (floor-level coordinates), once.
    void publish_chaperone(const vr::DriverPose_t& head) {
        if (!active() || chaperone_ || !head.poseIsValid) return;
        const double q[4] = {head.qRotation.x, head.qRotation.y, head.qRotation.z, head.qRotation.w};
        const bool ok = write_chaperone(dev::origin_at(head.vecPosition, q));
        log(ok ? "OpenLink seated origin set at the head." : "OpenLink could not give SteamVR the play space.");
        chaperone_ = true;  // once either way: retrying with every pose would flood the log
    }
    // Whether a headset is connected, as the proximity sensor reports it. Sent on change only.
    void set_worn(bool worn) {
        if (!active() || proximity_ == vr::k_ulInvalidInputComponentHandle || worn == worn_) return;
        worn_ = worn;
        vr::VRDriverInput()->UpdateBooleanComponent(proximity_, worn, 0);
    }

private:
    Display display_;
    vr::VRInputComponentHandle_t proximity_ = vr::k_ulInvalidInputComponentHandle;
    bool worn_ = false;
    bool chaperone_ = false;
    double eye_height_ = 1.6;

    bool write_chaperone(const dev::UniverseOrigin& seated) {
        char time[32];
        const std::time_t now = std::time(nullptr);
        std::tm utc{};
        gmtime_r(&now, &utc);
        std::strftime(time, sizeof(time), "%Y-%m-%dT%H:%M:%SZ", &utc);
        const auto json = dev::chaperone_json(seated, time);
        auto c = vr::VRProperties()->TrackedDeviceToPropertyContainer(index());
        return vr::VRProperties()->SetStringProperty(c, vr::Prop_DriverProvidedChaperoneJson_String, json.c_str()) ==
               vr::TrackedProp_Success;
    }
    vr::IVRDriverDirectModeComponent* direct_ = nullptr;
};

class Controller final : public Device {
public:
    explicit Controller(unsigned hand) : hand_(hand), mask_(hand == 0 ? dev::kLeftMask : dev::kRightMask) {}

    vr::EVRInitError Activate(uint32_t index) override {
        index_ = index;
        vr::EVRSettingsError err = vr::VRSettingsError_None;
        const char* key = hand_ == 0 ? "controller_pitch_left_degrees" : "controller_pitch_right_degrees";
        const float pitch = vr::VRSettings()->GetFloat("driver_openlink", key, &err);
        pitch_ = err == vr::VRSettingsError_None && std::isfinite(pitch) && std::fabs(pitch) <= 180 ? pitch : 0.0;

        auto* p = vr::VRProperties();
        auto c = p->TrackedDeviceToPropertyContainer(index);
        const bool left = hand_ == 0;
        p->SetStringProperty(c, vr::Prop_TrackingSystemName_String, "OpenLink");
        // Present as a Touch controller so games find their default bindings (an unknown
        // controller type has none, which left Beat Saber without controllers). The input profile
        // comes from SteamVR's own Oculus driver.
        p->SetStringProperty(c, vr::Prop_ModelNumber_String,
                             left ? "Oculus Quest2 (Left Controller)" : "Oculus Quest2 (Right Controller)");
        p->SetStringProperty(c, vr::Prop_ManufacturerName_String, "Oculus");
        // Our own type when its profile was written (device/input_profile.h), else Touch.
        const bool own = input_profile() != "{oculus}/input/touch_profile.json";
        p->SetStringProperty(c, vr::Prop_ControllerType_String, own ? dev::kControllerType : "oculus_touch");
        p->SetStringProperty(c, vr::Prop_RenderModelName_String,
                             left ? "oculus_quest_plus_controller_left" : "oculus_quest_plus_controller_right");
        p->SetStringProperty(c, vr::Prop_InputProfilePath_String, input_profile().c_str());
        p->SetStringProperty(c, vr::Prop_NamedIconPathDeviceReady_String,
                             left ? "{oculus}/icons/rifts_left_controller_ready.png"
                                  : "{oculus}/icons/rifts_right_controller_ready.png");
        p->SetStringProperty(c, vr::Prop_NamedIconPathDeviceOff_String,
                             left ? "{oculus}/icons/rifts_left_controller_off.png"
                                  : "{oculus}/icons/rifts_right_controller_off.png");
        p->SetStringProperty(c, vr::Prop_NamedIconPathDeviceSearching_String,
                             left ? "{oculus}/icons/rifts_left_controller_searching.gif"
                                  : "{oculus}/icons/rifts_right_controller_searching.gif");
        p->SetInt32Property(c, vr::Prop_ControllerRoleHint_Int32,
                            left ? vr::TrackedControllerRole_LeftHand : vr::TrackedControllerRole_RightHand);

        auto* in = vr::VRDriverInput();
        in->CreateHapticComponent(c, "/output/haptic", &haptic_);
        in->CreateBooleanComponent(c, left ? "/input/x/click" : "/input/a/click", &first_);
        in->CreateBooleanComponent(c, left ? "/input/y/click" : "/input/b/click", &second_);
        in->CreateBooleanComponent(c, "/input/joystick/click", &stick_click_);
        if (left) in->CreateBooleanComponent(c, "/input/application_menu/click", &menu_);
        // The right Meta button opens the SteamVR dashboard (HandMask).
        in->CreateBooleanComponent(c, "/input/system/click", &system_);
        in->CreateBooleanComponent(c, "/input/grip/click", &grip_click_);
        in->CreateScalarComponent(c, "/input/joystick/x", &stick_x_, vr::VRScalarType_Absolute,
                                  vr::VRScalarUnits_NormalizedTwoSided);
        in->CreateScalarComponent(c, "/input/joystick/y", &stick_y_, vr::VRScalarType_Absolute,
                                  vr::VRScalarUnits_NormalizedTwoSided);
        in->CreateScalarComponent(c, "/input/grip/value", &grip_, vr::VRScalarType_Absolute,
                                  vr::VRScalarUnits_NormalizedOneSided);
        in->CreateScalarComponent(c, "/input/trigger/value", &trigger_value_, vr::VRScalarType_Absolute,
                                  vr::VRScalarUnits_NormalizedOneSided);
        in->CreateBooleanComponent(c, "/input/trigger/click", &trigger_click_);
        in->CreateBooleanComponent(c, "/input/trigger/touch", &trigger_touch_);
        log(left ? "OpenLink left controller activated." : "OpenLink right controller activated.");
        return vr::VRInitError_None;
    }
    void Deactivate() override {
        index_ = vr::k_unTrackedDeviceIndexInvalid;
        haptic_ = first_ = second_ = stick_click_ = menu_ = stick_x_ = stick_y_ = grip_ = trigger_value_ =
            trigger_click_ = trigger_touch_ = system_ = grip_click_ = vr::k_ulInvalidInputComponentHandle;
    }
    void* GetComponent(const char*) override { return nullptr; }

    bool matches_haptic(vr::VRInputComponentHandle_t h) const {
        return haptic_ != vr::k_ulInvalidInputComponentHandle && haptic_ == h;
    }
    double pitch() const { return pitch_; }

    // Writes input only when a value changed, so SteamVR is not flooded at the tracking rate.
    void update_input(const ControllerEntry& e) {
        if (!active()) return;
        auto* in = vr::VRDriverInput();
        auto set_bool = [&](vr::VRInputComponentHandle_t h, bool& last, bool now) {
            if (h == vr::k_ulInvalidInputComponentHandle || last == now) return;
            in->UpdateBooleanComponent(h, now, 0);
            last = now;
        };
        auto set_scalar = [&](vr::VRInputComponentHandle_t h, float& last, float now) {
            if (h == vr::k_ulInvalidInputComponentHandle || last == now) return;
            in->UpdateScalarComponent(h, now, 0);
            last = now;
        };
        if (e.pressed != last_pressed_) {
            last_pressed_ = e.pressed;
            char line[96];
            std::snprintf(line, sizeof(line), "OpenLink input %s pressed=0x%08x", hand_ == 0 ? "left" : "right", e.pressed);
            log(line);
        }
        set_bool(first_, v_first_, (e.pressed & mask_.first) != 0);
        set_bool(second_, v_second_, (e.pressed & mask_.second) != 0);
        set_bool(stick_click_, v_stick_click_, (e.pressed & mask_.stick) != 0);
        if (mask_.menu) set_bool(menu_, v_menu_, (e.pressed & mask_.menu) != 0);
        if (mask_.system) set_bool(system_, v_system_, (e.pressed & mask_.system) != 0);
        set_bool(grip_click_, v_grip_click_, e.grip >= (v_grip_click_ ? 0.7f : 0.85f));
        set_scalar(stick_x_, v_stick_x_, e.stick_x);
        set_scalar(stick_y_, v_stick_y_, e.stick_y);
        set_scalar(grip_, v_grip_, e.grip);
        set_scalar(trigger_value_, v_trigger_, e.trigger);
        set_bool(trigger_click_, v_trigger_click_, dev::trigger_click(v_trigger_click_, e.trigger));
        set_bool(trigger_touch_, v_trigger_touch_, e.trigger > 0.02f);
    }
    void release_input() { update_input(ControllerEntry{}); }

private:
    unsigned hand_;
    dev::HandMask mask_;
    double pitch_ = 0.0;
    uint32_t last_pressed_ = 0;
    vr::VRInputComponentHandle_t haptic_ = vr::k_ulInvalidInputComponentHandle, first_ = haptic_,
                                 second_ = haptic_, stick_click_ = haptic_, menu_ = haptic_,
                                 stick_x_ = haptic_, stick_y_ = haptic_, grip_ = haptic_,
                                 trigger_value_ = haptic_, trigger_click_ = haptic_,
                                 trigger_touch_ = haptic_, system_ = haptic_, grip_click_ = haptic_;
    bool v_first_ = false, v_second_ = false, v_stick_click_ = false, v_menu_ = false,
         v_trigger_click_ = false, v_trigger_touch_ = false, v_system_ = false, v_grip_click_ = false;
    float v_stick_x_ = 0, v_stick_y_ = 0, v_grip_ = 0, v_trigger_ = 0;
};

// ---- Provider ------------------------------------------------------------------------

class Provider final : public vr::IServerTrackedDeviceProvider {
public:
    vr::EVRInitError Init(vr::IVRDriverContext* context) override {
        VR_INIT_SERVER_DRIVER_CONTEXT(context);
        // Stay out of the way when no OpenLink server is running (and when a real headset is up).
        if (!openlink::link::server_advertised()) {
            log("OpenLink idle: no OpenLink server is running.");
            return vr::VRInitError_None;
        }
        vr::TrackedDevicePose_t hmd{};
        vr::VRServerDriverHost()->GetRawTrackedDevicePoses(0, &hmd, 1);
        if (hmd.bDeviceIsConnected) {
            log("OpenLink idle: another headset is active.");
            return vr::VRInitError_None;
        }

        // What the server was started with (--refresh-hz, --video-mbps, --eye-size) wins over the
        // SteamVR settings.
        const auto option = [](const char* key) {
            const int hint = openlink::link::server_hint(key);
            return hint >= 0 ? hint : int(vr::VRSettings()->GetInt32("driver_openlink", key));
        };
        g_bias = float(std::clamp(openlink::link::server_hint("centre_bias"), 0, 100)) / 100.f;
        if (g_bias > 0.f) log("OpenLink picture: the centre gets more pixels than the edges.");
        uint32_t fps = uint32_t(option("fps"));
        if (fps < 30 || fps > 144) fps = 72;
        uint32_t mbps = uint32_t(option("bitrate_mbps"));
        if (mbps < 5 || mbps > 500) mbps = 100;
        fps_ = fps;
        g_fps = fps;
        mbps_ = mbps;
        {
            // When the headset ends its session (its Disconnect button), close SteamVR after this
            // many seconds, as Steam Link does; negative keeps SteamVR running.
            vr::EVRSettingsError err = vr::VRSettingsError_None;
            float delay = vr::VRSettings()->GetFloat("driver_openlink", "quit_after_headset_left_s", &err);
            if (err != vr::VRSettingsError_None || !std::isfinite(delay)) delay = 10.f;
            exit_watch_ = openlink::link::ExitWatch(delay);
        }

        {
            // Picture size per eye, rounded to the encoder's 16-pixel blocks. The headset's panel is
            // 2064x2208 per eye; larger pictures cost GPU time and need predicted frames to fit the
            // 262,140-byte frame limit.
            int ew = option("eye_width");
            int eh = option("eye_height");
            if (ew < 640 || ew > 4096) ew = 960;
            if (eh < 640 || eh > 4096) eh = 1088;
            g_eye_w = uint32_t(ew + 8) / 16 * 16;
            g_eye_h = uint32_t(eh + 8) / 16 * 16;
        }
        {
            const char* keys[4] = {"fov_up", "fov_down", "fov_out", "fov_in"};
            int milli[4];
            bool all = true;
            for (int i = 0; i < 4; ++i) {
                milli[i] = openlink::link::server_hint(keys[i]);
                all = all && milli[i] >= 100 && milli[i] <= 10000;
            }
            if (all) {
                for (int i = 0; i < 4; ++i) g_fov[i] = float(milli[i]) / 1000.f;
            }
        }
        // Negative means automatic: the app renders for about one frame after it asks for its pose,
        // and the compositor takes a few milliseconds more before Present.
        {
            const float age = setting_float("render_pose_age_ms", -1.f, -1.f, 100.f);
            render_pose_age_ms_.store(age >= 0.f ? age : 1000.f / float(fps) + 4.f);
        }
        exact_pose_ = setting_float("exact_pose", 1.f, 0.f, 1.f) > 0.5f;
        g_photon_ms = setting_float("photon_latency_ms", 25.f, 0.f, 100.f);
        render_lead_ms_ = setting_float("render_lead_ms", 0.f, 0.f, 60.f);
        floor_offset_ = setting_float("floor_offset_m", 1.6f, -3.f, 3.f);
        floor_from_headset_ = setting_float("floor_from_headset", 1.f, 0.f, 1.f) > 0.5f;
        // Prediction. SteamVR extrapolates each pose from its timestamp to the moment of display
        // using the velocities given here, so noisy or too-large velocities overshoot. All of these
        // can be tuned in the driver settings; 0 gain turns prediction off.
        controller_gain_ = setting_float("controller_prediction_gain", 1.0f, 0.f, 2.f);
        // Not "head_prediction_gain": stale values of that key may remain in users' settings.
        head_gain_ = setting_float("head_prediction", 0.f, 0.f, 2.f);
        headset_velocity_ = setting_float("controller_velocity", 1.f, 0.f, 1.f) < 0.5f;
        // Moves the controller model from the reported pose, in the controller's own frame
        // (metres, right hand; mirrored for the left). The default is dev::kModelOffset.
        controller_offset_[0] = setting_float("controller_offset_x_m", float(dev::kModelOffset[0]), -0.3f, 0.3f);
        controller_offset_[1] = setting_float("controller_offset_y_m", float(dev::kModelOffset[1]), -0.3f, 0.3f);
        controller_offset_[2] = setting_float("controller_offset_z_m", float(dev::kModelOffset[2]), -0.3f, 0.3f);
        age_compensation_ = setting_float("pose_age_compensation", 1.0f, 0.f, 1.f);
        const double alpha = setting_float("velocity_smoothing", 0.4f, 0.05f, 1.f);
        head_motion_.set_alpha(alpha);
        left_motion_.set_alpha(alpha);
        right_motion_.set_alpha(alpha);
        link_.start();
        display_ = std::make_unique<openlink::linux_vr::DirectDisplay>(
            link_,
            [this](const vr::HmdMatrix34_t& render, bool have, uint64_t age_ns) {
                return head_for_render(render, have, age_ns);
            },
            2 * g_eye_w, g_eye_h, fps, mbps * 1000, [](const char* m) { log(m); });
        {
            // 1 keeps every picture a keyframe (what has been seen working on the headset).
            vr::EVRSettingsError err = vr::VRSettingsError_None;
            const int intra = vr::VRSettings()->GetInt32("driver_openlink", "intra_only", &err);
            int qp = vr::VRSettings()->GetInt32("driver_openlink", "min_qp");
            if (qp < 0 || qp > 51) qp = 36;
            display_->set_encoder_options(err != vr::VRSettingsError_None || intra != 0, uint32_t(qp),
                                          openlink::link::server_hint("bottom_up") == 1);
        }
        if (!display_->Prepare()) {
            log("OpenLink display preparation failed.");
            display_.reset();
            link_.stop();
            return vr::VRInitError_Driver_Failed;
        }
        headset_.set_direct(display_.get());
        headset_.set_eye_height(floor_offset_);
        if (!vr::VRServerDriverHost()->TrackedDeviceAdded("openlink-hmd", vr::TrackedDeviceClass_HMD, &headset_)) {
            log("OpenLink headset registration failed.");
            return vr::VRInitError_Driver_Failed;
        }
        vr::VRServerDriverHost()->TrackedDeviceAdded("openlink-controller-left", vr::TrackedDeviceClass_Controller, &left_);
        vr::VRServerDriverHost()->TrackedDeviceAdded("openlink-controller-right", vr::TrackedDeviceClass_Controller, &right_);
        running_ = true;
        pose_thread_ = std::thread(&Provider::pose_loop, this);
        log("OpenLink provider loaded.");
        return vr::VRInitError_None;
    }

    void Cleanup() override {
        running_ = false;
        if (pose_thread_.joinable()) pose_thread_.join();
        display_.reset();
        link_.stop();
        VR_CLEANUP_SERVER_DRIVER_CONTEXT();
    }
    // Declares the IPC resource manager version the direct-mode images need.
    const char* const* GetInterfaceVersions() override { return openlink::linux_vr::interface_versions(); }

    void RunFrame() override {
        vr::VREvent_t event{};
        while (vr::VRServerDriverHost()->PollNextEvent(&event, sizeof(event))) {
            if (event.eventType != vr::VREvent_Input_HapticVibration) continue;
            const auto& h = event.data.hapticVibration;
            openlink::link::HapticMsg msg;
            msg.duration_s = h.fDurationSeconds;
            msg.frequency_hz = h.fFrequency;
            msg.amplitude = h.fAmplitude;
            if (left_.matches_haptic(h.componentHandle)) msg.device = 0;
            else if (right_.matches_haptic(h.componentHandle)) msg.device = 1;
            else continue;
            link_.send_haptic(msg);
        }
        {
            const auto state = link_.state();
            headset_.set_worn(state == openlink::link::LinkState::Starting ||
                              state == openlink::link::LinkState::Streaming);
        }
        if (exit_watch_.observe(link_.state(), steady_ns())) {
            log("OpenLink: the headset ended the session; closing SteamVR.");
            vr::VREvent_Data_t data{};
            vr::VRServerDriverHost()->VendorSpecificEvent(vr::k_unTrackedDeviceIndex_Hmd,
                                                          vr::VREvent_DriverRequestedQuit, data, 0);
        }
        report();
    }
    bool ShouldBlockStandbyMode() override { return false; }
    void EnterStandby() override {}
    void LeaveStandby() override {}

private:
    // Linux: the compositor names the head pose it rendered each layer with (SubmitLayer).
    openlink::link::HeadEntry head_for_render(const vr::HmdMatrix34_t& render, bool have, uint64_t age_ns) {
        return head_from_render(have && exact_pose_ ? &render : nullptr, int64_t(steady_ns() - age_ns));
    }

    // `render`: the head pose SteamVR rendered the picture with, if known; `entered`: when the
    // picture reached the driver. RenderMatch turns the pose back into the headset sample it came from.
    openlink::link::HeadEntry head_from_render(const vr::HmdMatrix34_t* render, int64_t entered) {
        const uint64_t extra_age_ns = steady_ns() - uint64_t(entered);
        std::lock_guard<std::mutex> lock(head_mutex_);
        if (render && head_.valid) {
            const int64_t now = int64_t(steady_ns());
            const int64_t expected = entered - 4'000'000;
            openlink::link::HeadEntry rendered;
            switch (match_.match(history_, *render, now, expected, rendered)) {
                case dev::RenderMatch::Result::kExact: ++exact_frames_; return rendered;
                case dev::RenderMatch::Result::kClose: ++close_frames_; return rendered;
                case dev::RenderMatch::Result::kNone: break;
            }
        }
        ++estimated_frames_;
        // The pose from `render_pose_age_ms` ago: SteamVR picked the pose it rendered with before
        // the picture reached Present. Tunable (driver settings) because it is measured by eye.
        const int64_t age = int64_t(double(render_pose_age_ms_.load()) * 1e6) + int64_t(extra_age_ns);
        const int64_t lead = int64_t(double(render_lead_ms_) * 1e6);
        const auto entry = history_.predicted(int64_t(steady_ns()) - age, lead, head_gain_);
        return entry.valid ? entry : head_;
    }

    // Raises the tracking origin from eye level to the floor and adds velocities for prediction.
    vr::DriverPose_t shape_controller(const ControllerEntry& c, const openlink::link::TrackingMsg& t, int64_t held,
                                      double pitch, dev::Motion& motion) {
        auto raw = dev::to_driver_pose(c.pose, c.pose_valid, dev::controller_age_ns(t.age_ns, t.head, c), held, pitch);
        const bool left = &motion == &left_motion_;
        const double offset[3] = {left ? -controller_offset_[0] : controller_offset_[0], controller_offset_[1],
                                  controller_offset_[2]};
        const double reported[3] = {raw.vecPosition[0], raw.vecPosition[1], raw.vecPosition[2]};
        if (c.pose_valid) dev::offset_local(raw, offset);
        // From the reported point to the model origin, for the velocities below.
        const double d[3] = {raw.vecPosition[0] - reported[0], raw.vecPosition[1] - reported[1],
                             raw.vecPosition[2] - reported[2]};
        auto pose = shape(raw, motion, c.pose.time_ns, c.pose_valid, controller_gain_);
        if (c.pose_valid && c.velocity_valid && headset_velocity_) {
            // The headset's own velocities (setting `controller_velocity` = 0). The default is the
            // fit in Motion: the same estimate for both hands.
            for (int i = 0; i < 3; ++i) {
                pose.vecVelocity[i] = double(c.linear[i]);
                pose.vecAngularVelocity[i] = double(c.angular[i]);
            }
            // They are the reported point's; the model origin's linear velocity differs by w x d.
            const double* w = pose.vecAngularVelocity;
            pose.vecVelocity[0] += w[1] * d[2] - w[2] * d[1];
            pose.vecVelocity[1] += w[2] * d[0] - w[0] * d[2];
            pose.vecVelocity[2] += w[0] * d[1] - w[1] * d[0];
            for (int i = 0; i < 3; ++i) {
                pose.vecVelocity[i] *= controller_gain_;
                pose.vecAngularVelocity[i] *= controller_gain_;
            }
        }
        return pose;
    }

    vr::DriverPose_t shape(vr::DriverPose_t pose, dev::Motion& motion, int64_t time_ns, bool valid, float gain) {
        if (!valid) {
            motion.reset();
            return pose;
        }
        pose.vecPosition[1] += floor_offset_;
        motion.apply(pose, time_ns);
        for (int i = 0; i < 3; ++i) {
            pose.vecVelocity[i] *= gain;
            pose.vecAngularVelocity[i] *= gain;
        }
        pose.poseTimeOffset *= age_compensation_;
        return pose;
    }

    static float setting_float(const char* key, float fallback, float lo, float hi) {
        vr::EVRSettingsError err = vr::VRSettingsError_None;
        const float v = vr::VRSettings()->GetFloat("driver_openlink", key, &err);
        return err == vr::VRSettingsError_None && std::isfinite(v) && v >= lo && v <= hi ? v : fallback;
    }

    bool floor_from_headset_ = true;
    bool headset_velocity_ = false;
    double controller_offset_[3] = {0, 0, 0};  // right hand's; X is mirrored for the left
    bool exact_pose_ = true;
    dev::RenderMatch match_;  // guarded by head_mutex_
    std::atomic<uint64_t> exact_frames_{0}, close_frames_{0}, estimated_frames_{0};
    uint32_t floor_seen_ = 0;
    float floor_offset_ = 0.f, controller_gain_ = 0.5f, head_gain_ = 0.f, age_compensation_ = 1.f;
    dev::Motion head_motion_, left_motion_, right_motion_;

    void pose_loop() {
        // Sleep(2) can last 15 ms when nothing raised the timer resolution, which would delay every
        // pose by that much; a high-resolution timer waits about a millisecond.
        uint32_t last_sequence = 0;
        bool have = false, lost = true;
        uint64_t lost_at = 0;
        while (running_.load()) {
            const LinkSnapshot snap = link_.snapshot();
            if (floor_from_headset_ && snap.floor_revision != floor_seen_) {
                // The headset reported where the floor is in its tracking space; that origin moves
                // between sessions, so a fixed offset cannot be right.
                floor_seen_ = snap.floor_revision;
                floor_offset_ = -snap.floor_y;
                char line[96];
                std::snprintf(line, sizeof(line), "OpenLink floor from the headset: %.3f m below the tracking origin.", double(snap.floor_y));
                log(line);
            }
            const uint64_t now = steady_ns();
            const bool fresh = snap.have_tracking && now - snap.received_ns <= kStaleNs;
            if (fresh && (!have || snap.tracking.sequence != last_sequence)) {
                if (lost && lost_at) {
                    char line[96];
                    std::snprintf(line, sizeof(line), "OpenLink tracking restored after %.1f s.", double(now - lost_at) / 1e9 + double(kStaleNs) / 1e9);
                    log(line);
                    lost_at = 0;
                }
                have = true;
                last_sequence = snap.tracking.sequence;
                lost = false;
                const auto& t = snap.tracking;
                const int64_t held = int64_t(now - snap.received_ns);
                // The way ALVR does it: SteamVR gets the sample itself with no velocity, so the pose it
                // renders with is exactly a pose we published and can echo back. With a head gain above
                // 0 SteamVR extrapolates and the echoed pose can only be approximate.
                auto head_pose = shape(dev::to_driver_pose(t.head.pose, t.head.valid, t.age_ns, held, 0.0), head_motion_, t.head.pose.time_ns, t.head.valid, head_gain_);
                if (head_gain_ == 0.f) head_pose.poseTimeOffset = 0.0;
                headset_.Publish(head_pose);
                headset_.publish_chaperone(head_pose);
                {
                    std::lock_guard<std::mutex> lock(head_mutex_);
                    head_ = t.head;
                    history_.push(int64_t(steady_ns()), t.head);
                    pose_age_ms_.store(float(double(t.age_ns + held) / 1e6));
                }
                left_.Publish(shape_controller(t.left, t, held, left_.pitch(), left_motion_));
                right_.Publish(shape_controller(t.right, t, held, right_.pitch(), right_motion_));
                if (t.left.input_valid) left_.update_input(t.left); else left_.release_input();
                if (t.right.input_valid) right_.update_input(t.right); else right_.release_input();
            } else if (!fresh && !lost) {
                lost = true;
                lost_at = now;
                have = false;
                head_motion_.reset();
                left_motion_.reset();
                right_motion_.reset();
                headset_.Publish(dev::invalid_pose());
                left_.Publish(dev::invalid_pose());
                right_.Publish(dev::invalid_pose());
                left_.release_input();
                right_.release_input();
                std::lock_guard<std::mutex> lock(head_mutex_);
                head_ = {};
                history_.clear();
                log("OpenLink tracking lost.");
            }
            std::this_thread::sleep_for(std::chrono::milliseconds(1));
        }
    }

    void report() {
        const uint64_t now = steady_ns();
        if (now - last_report_ < 5'000'000'000ULL) return;
        last_report_ = now;
        if (!display_) return;
        const auto s = display_->stats();
        // Average time per picture in the encoder (import, colour conversion, encode) since the
        // last report, in milliseconds.
        const uint64_t pictures = s.encoded + s.failed - last_pictures_;
        const double encode_ms = pictures ? double(s.encode_ns - last_encode_ns_) / double(pictures) / 1e6 : 0.0;
        last_pictures_ = s.encoded + s.failed;
        last_encode_ns_ = s.encode_ns;
        char line[416];
        std::snprintf(line, sizeof(line),
                      "OpenLink link=%s state=%u present=%llu copied=%llu encoded=%llu sent=%llu dropped=%llu "
                      "failed=%llu bytes=%llu size=%ux%u format=%u pose_exact=%llu pose_close=%llu pose_estimated=%llu "
                      "encode_ms=%.1f",
                      link_.connected() ? "up" : "down", unsigned(link_.state()),
                      (unsigned long long)s.presents, (unsigned long long)s.copied,
                      (unsigned long long)s.encoded, (unsigned long long)s.sent,
                      (unsigned long long)s.dropped, (unsigned long long)s.failed, (unsigned long long)s.bytes, s.width, s.height, s.format,
                      (unsigned long long)exact_frames_.load(), (unsigned long long)close_frames_.load(),
                      (unsigned long long)estimated_frames_.load(), encode_ms);
        log(line);
    }

    uint64_t last_pictures_ = 0, last_encode_ns_ = 0;
    LinkClient link_;
    std::unique_ptr<Sink> display_;
    Headset headset_;
    Controller left_{0};
    Controller right_{1};
    std::thread pose_thread_;
    std::atomic<bool> running_{false};
    std::mutex head_mutex_;
    uint32_t fps_ = 72, mbps_ = 100;
    openlink::link::ExitWatch exit_watch_{-1.0};
    std::atomic<float> pose_age_ms_{0.f};
    dev::HeadHistory history_;
    std::atomic<float> render_pose_age_ms_{10.f};
    float render_lead_ms_ = 0.f;
    openlink::link::HeadEntry head_;
    uint64_t last_report_ = 0;
};

Provider provider;

}  // namespace

#define OPENLINK_EXPORT extern "C" __attribute__((visibility("default")))

OPENLINK_EXPORT void* HmdDriverFactory(const char* name, int* error) {
    if (name && std::strcmp(name, vr::IServerTrackedDeviceProvider_Version) == 0) return &provider;
    if (error) *error = vr::VRInitError_Init_InterfaceNotFound;
    return nullptr;
}
