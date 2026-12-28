// Checks the edits to SteamVR's Touch profile and compositor bindings (hand-written stand-ins).
#include <cstdio>
#include <string>

#include "device/input_profile.h"

using namespace openlink::device;

static int failures = 0;
#define CHECK(cond)                                                          \
    do {                                                                     \
        if (!(cond)) {                                                       \
            std::fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond); \
            ++failures;                                                      \
        }                                                                    \
    } while (0)

int main() {
    const std::string profile = R"({
  "jsonid": "input_profile",
  "controller_type": "oculus_touch",
  "driver_name" : "oculus",
  "legacy_binding" : "{oculus}/input/legacy_bindings_touch.json",
  "remapping" : "{oculus}/input/touch_controller_remapping.json",
  "input_source" : {
    "/input/a" : { "type" : "button", "side" : "right", "click" : true },
    "/input/system" : {
        "type" : "button",
        "side" : "left",
        "click" : true
    },
    "/input/x" : { "type" : "button", "side" : "left" }
  },
  "default_bindings": [ { "app_key": "openvr.component.vrcompositor", "binding_url": "vrcompositor_bindings_touch.json" } ]
})";
    const auto p = profile_for_meta(profile, "/state/openlink/b.json");
    CHECK(!p.empty());
    const size_t sys = p.find("\"/input/system\"");
    const size_t end = p.find('}', sys);
    CHECK(p.substr(sys, end - sys).find("side") == std::string::npos);
    CHECK(p.find("\"/input/a\" : { \"type\" : \"button\", \"side\" : \"right\"") != std::string::npos);
    CHECK(p.find("\"/input/x\" : { \"type\" : \"button\", \"side\" : \"left\" }") != std::string::npos);
    CHECK(p.find("\"binding_url\": \"/state/openlink/b.json\"") != std::string::npos);
    CHECK(p.find("\"controller_type\": \"openlink_touch\",\n  \"compatibility_mode_controller_type\": \"oculus_touch\",") != std::string::npos);
    CHECK(p.find("\"driver_name\" : \"openlink\"") != std::string::npos);
    CHECK(p.find("remapping") == std::string::npos);
    CHECK(p.find("\"legacy_binding\" : \"{oculus}/input/legacy_bindings_touch.json\",\n  \"input_source\"") != std::string::npos);
    CHECK(p.find("\"type\" : \"button\",\n        \"click\"") != std::string::npos);  // nothing else moved
    CHECK(profile_for_meta("{\"input_source\": {}}", "x").empty());

    const std::string bindings =
        R"({"sources": [ {"path": "/user/hand/left/input/system", "mode": "complex_button"},)"
        R"( {"path": "/user/hand/right/input/system", "mode": "none"} ],)"
        R"( "chords": [["/user/hand/left/input/system", "held"]]})";
    const auto b = compositor_for_meta(bindings);
    CHECK(b.find(R"({"path": "/user/hand/right/input/system", "mode": "complex_button"})") != std::string::npos);
    CHECK(b.find(R"({"path": "/user/hand/left/input/system", "mode": "none"})") != std::string::npos);
    CHECK(b.find(R"(["/user/hand/right/input/system", "held"])") != std::string::npos);
    CHECK(compositor_for_meta("{}").empty());
    if (failures) return 1;
    std::puts("input_profile_test ok");
    return 0;
}
