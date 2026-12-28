#pragma once
// The play-space setup the headset gives SteamVR (Valve's driver API, "Chaperone": a version-5
// chaperone_info document in Prop_DriverProvidedChaperoneJson_String and the universe it names in
// Prop_CurrentUniverseId_Uint64). Without one SteamVR asks the user to run Room Setup.
//
// The driver's raw tracking space already has the floor at y = 0 (floor offset applied), so the
// standing origin is the raw origin. The seated origin is the head's position and yaw when it is
// first tracked. The play area is a default square (kPlayArea): SteamVR derives the perimeter
// from its walls and cannot apply a change to the setup without one ("Unable to parse perimeter"
// when an app moves the floor). The headset keeps its own boundary; the driver asks SteamVR not to
// draw this one (Prop_DriverProvidedChaperoneVisibility_Bool).
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <string>

namespace openlink::device {

// Side of the default square play area, metres, centred on the standing origin.
inline constexpr double kPlayArea = 3.0;
inline constexpr double kWallHeight = 2.43;

// Any fixed id: SteamVR keeps per-universe settings under it. Must fit in a uint32.
inline constexpr uint64_t kUniverseId = 0x4F4C4B31;

struct UniverseOrigin {
    double yaw;             // radians about +Y
    double translation[3];  // metres
};

// The relation SteamVR expects for an origin at `position` facing `orientation`'s yaw
// (quaternion x, y, z, w): universe = rotate_y(yaw) * raw + translation.
inline UniverseOrigin origin_at(const double position[3], const double orientation[4]) {
    const double x = orientation[0], y = orientation[1], z = orientation[2], w = orientation[3];
    const double heading = std::atan2(2.0 * (x * z + w * y), 1.0 - 2.0 * (x * x + y * y));
    const double c = std::cos(heading), s = std::sin(heading);
    return {-heading,
            {-c * position[0] + s * position[2], -position[1], -s * position[0] - c * position[2]}};
}

// `time` is an ISO 8601 UTC timestamp. Numbers are written with '.' whatever the locale.
inline std::string chaperone_json(const UniverseOrigin& seated, const char* time) {
    auto num = [](double v) {
        if (!std::isfinite(v)) v = 0.0;
        char b[32];
        std::snprintf(b, sizeof(b), "%.6f", v);
        for (char* p = b; *p; ++p)
            if (*p == ',') *p = '.';
        return std::string(b);
    };
    std::string j = "{\"jsonid\":\"chaperone_info\",\"version\":5,\"time\":\"";
    j += time;
    j += "\",\"universes\":[{\"universeID\":\"" + std::to_string(kUniverseId) + "\",";
    j += "\"standing\":{\"translation\":[0,0,0],\"yaw\":0},";
    j += "\"seated\":{\"translation\":[" + num(seated.translation[0]) + "," + num(seated.translation[1]) + "," +
         num(seated.translation[2]) + "],\"yaw\":" + num(seated.yaw) + "},";
    const std::string h = num(kPlayArea / 2), top = num(kWallHeight), size = num(kPlayArea);
    // Four walls, each four corners on one vertical plane, going round the square.
    const std::string c[4][2] = {{"-" + h, "-" + h}, {h, "-" + h}, {h, h}, {"-" + h, h}};
    j += "\"play_area\":[" + size + "," + size + "],\"collision_bounds\":[";
    for (int i = 0; i < 4; ++i) {
        const auto& a = c[i];
        const auto& b = c[(i + 1) % 4];
        if (i) j += ",";
        j += "[[" + a[0] + ",0," + a[1] + "],[" + a[0] + "," + top + "," + a[1] + "],[" + b[0] + "," + top + "," + b[1] +
             "],[" + b[0] + ",0," + b[1] + "]]";
    }
    j += "]}]}";
    return j;
}

}  // namespace openlink::device
