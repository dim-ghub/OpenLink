// Checks the play-space document the headset gives SteamVR.
#include <cmath>
#include <cstdio>
#include <string>

#include "device/chaperone.h"

using namespace openlink::device;

static int failures = 0;
#define CHECK(cond)                                                          \
    do {                                                                     \
        if (!(cond)) {                                                       \
            std::fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond); \
            ++failures;                                                      \
        }                                                                    \
    } while (0)

static bool near(double a, double b) { return std::fabs(a - b) < 1e-9; }

// universe = rotate_y(yaw) * raw + translation, as SteamVR applies it.
static void apply(const UniverseOrigin& o, const double in[3], double out[3]) {
    const double c = std::cos(o.yaw), s = std::sin(o.yaw);
    out[0] = c * in[0] + s * in[2] + o.translation[0];
    out[1] = in[1] + o.translation[1];
    out[2] = -s * in[0] + c * in[2] + o.translation[2];
}

int main() {
    const double pi = 3.14159265358979323846;
    {  // The head becomes the seated origin, and its forward (-Z) becomes the universe's -Z.
        const double half = 0.5 * (pi / 3);  // facing 60 degrees to the left (about +Y)
        const double q[4] = {0, std::sin(half), 0, std::cos(half)};
        const double head[3] = {0.7, 1.5, -1.2};
        const auto o = origin_at(head, q);
        double at[3];
        apply(o, head, at);
        CHECK(near(at[0], 0) && near(at[1], 0) && near(at[2], 0));
        // Forward for a head turned 60 degrees left: (-sin, 0, -cos).
        const double ahead[3] = {head[0] - std::sin(pi / 3), head[1], head[2] - std::cos(pi / 3)};
        apply(o, ahead, at);
        CHECK(near(at[0], 0) && near(at[1], 0) && near(at[2], -1));
    }
    {  // Pitch and roll do not tilt the origin.
        const double s = std::sin(0.25), c = std::cos(0.25);
        const double q[4] = {s, 0, 0, c};
        const double head[3] = {0, 1.6, 0};
        const auto o = origin_at(head, q);
        CHECK(near(o.yaw, 0) && near(o.translation[1], -1.6));
    }
    {  // The document has the fields SteamVR requires and the universe the headset names.
        const double q[4] = {0, 0, 0, 1};
        const double head[3] = {0, 1.5, 0};
        const auto j = chaperone_json(origin_at(head, q), "2026-12-28T00:00:00Z");
        CHECK(j.find("\"jsonid\":\"chaperone_info\"") != std::string::npos);
        CHECK(j.find("\"version\":5") != std::string::npos);
        CHECK(j.find("\"time\":\"2026-12-28T00:00:00Z\"") != std::string::npos);
        CHECK(j.find("\"universeID\":\"" + std::to_string(kUniverseId) + "\"") != std::string::npos);
        CHECK(j.find("\"standing\":{\"translation\":[0,0,0],\"yaw\":0}") != std::string::npos);
        CHECK(j.find("\"seated\":{\"translation\":[") != std::string::npos);
        CHECK(j.find("-1.500000") != std::string::npos);
        CHECK(kUniverseId <= 0xFFFFFFFFull);
        CHECK(j.find("\"play_area\":[3.000000,3.000000]") != std::string::npos);
        CHECK(j.find("\"collision_bounds\":[[[-1.500000,0,-1.500000],[-1.500000,2.430000,-1.500000],"
                     "[1.500000,2.430000,-1.500000],[1.500000,0,-1.500000]],") != std::string::npos);
        size_t walls = 0;
        for (size_t at = j.find("[[", j.find("collision_bounds")); at != std::string::npos; at = j.find("[[", at + 2)) ++walls;
        CHECK(walls == 4);
        CHECK(j.size() > 2 && j.compare(j.size() - 4, 4, "]}]}") == 0);
    }
    if (failures) return 1;
    std::puts("chaperone_test ok");
    return 0;
}
