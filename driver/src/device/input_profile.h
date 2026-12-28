#pragma once
// The controllers' input profile. They present as Touch controllers (controller type
// "oculus_touch") so games find their Touch bindings, using SteamVR's own Touch profile from its
// Oculus driver. That profile has the system button on the left hand only (the menu button, which
// also opens the dashboard), because the right hand's Meta button belongs to Meta's software.
// Here the Meta button opens the SteamVR dashboard and the menu button stays the games' own, so
// the driver writes changed copies of two of SteamVR's files at start (nothing of Valve's is
// shipped): the profile with the system button on both hands, and the compositor's bindings with
// the left and right system buttons exchanged. Pure text edits; tests/input_profile_test.cpp.
#include <string>

namespace openlink::device {

// The file name the profile's compositor bindings are written under, next to the profile.
inline constexpr const char* kCompositorBindings = "openlink_vrcompositor_bindings_touch.json";

namespace detail {
inline size_t matching_brace(const std::string& s, size_t open) {
    int depth = 0;
    bool quoted = false;
    for (size_t i = open; i < s.size(); ++i) {
        const char c = s[i];
        if (quoted) {
            if (c == '\\') ++i;
            else if (c == '"') quoted = false;
        } else if (c == '"') {
            quoted = true;
        } else if (c == '{') {
            ++depth;
        } else if (c == '}' && --depth == 0) {
            return i;
        }
    }
    return std::string::npos;
}
}  // namespace detail

namespace detail {
// The position of the value string of top-level member `key` ("key": "value"): the opening and
// closing quotes. npos if not found.
inline bool string_member(const std::string& s, const std::string& key, size_t& open, size_t& close) {
    const size_t k = s.find("\"" + key + "\"");
    if (k == std::string::npos) return false;
    const size_t colon = s.find(':', k);
    open = colon == std::string::npos ? colon : s.find('"', colon);
    close = open == std::string::npos ? open : s.find('"', open + 1);
    return close != std::string::npos;
}
// Erases from `from` up to just past the next ',' (and the whitespace after it).
inline void erase_through_comma(std::string& s, size_t from, size_t limit) {
    size_t end = s.find(',', from);
    if (end == std::string::npos || end > limit) return;
    ++end;
    while (end < limit && (s[end] == ' ' || s[end] == '\t' || s[end] == '\n' || s[end] == '\r')) ++end;
    s.erase(from, end - from);
}
}  // namespace detail

// The controller type the driver's controllers present. Games' Touch bindings still apply
// ("compatibility_mode_controller_type"), and its own compositor bindings take effect, which
// SteamVR's single profile per type would not allow under "oculus_touch".
inline constexpr const char* kControllerType = "openlink_touch";

// SteamVR's Touch profile turned into kControllerType's: the "side" of "/input/system" removed (so
// it exists on both hands), compatibility mode with "oculus_touch" instead of the "remapping"
// (SteamVR ignores compatibility mode when both are present), and the compositor bindings at
// `bindings_path`. Empty if the text is not as expected.
inline std::string profile_for_meta(std::string s, const std::string& bindings_path) {
    const size_t key = s.find("\"/input/system\"");
    if (key == std::string::npos) return {};
    const size_t open = s.find('{', key);
    const size_t close = open == std::string::npos ? open : detail::matching_brace(s, open);
    if (close == std::string::npos) return {};
    const size_t side = s.find("\"side\"", open);
    if (side == std::string::npos || side > close) return {};
    detail::erase_through_comma(s, side, close);

    const std::string from = "\"vrcompositor_bindings_touch.json\"";
    const size_t binding = s.find(from);
    if (binding == std::string::npos) return {};
    s.replace(binding, from.size(), "\"" + bindings_path + "\"");

    size_t a, b;

    if (!detail::string_member(s, "remapping", a, b)) return {};
    detail::erase_through_comma(s, s.find("\"remapping\""), s.size());
    if (!detail::string_member(s, "driver_name", a, b)) return {};
    s.replace(a + 1, b - a - 1, "openlink");
    if (!detail::string_member(s, "controller_type", a, b) || s.compare(a + 1, b - a - 1, "oculus_touch") != 0) return {};
    s.replace(a + 1, b - a - 1, kControllerType);
    const size_t after = s.find(',', a) + 1;
    s.insert(after, "\n  \"compatibility_mode_controller_type\": \"oculus_touch\",");
    return s;
}

// The compositor's Touch bindings with the left and right system buttons exchanged, so the right
// one (Meta) toggles the dashboard. Empty if either is missing.
inline std::string compositor_for_meta(const std::string& s) {
    const std::string left = "/user/hand/left/input/system", right = "/user/hand/right/input/system";
    if (s.find(left) == std::string::npos || s.find(right) == std::string::npos) return {};
    std::string out;
    out.reserve(s.size());
    for (size_t i = 0; i < s.size();) {
        if (s.compare(i, left.size(), left) == 0) {
            out += right;
            i += left.size();
        } else if (s.compare(i, right.size(), right) == 0) {
            out += left;
            i += right.size();
        } else {
            out += s[i++];
        }
    }
    return out;
}

}  // namespace openlink::device
