// Unit tests for the video bit-rate controller (no GPU).
#include <cstdio>

#include "video/rate_control.h"

using namespace openlink::video;

static int failures = 0;
#define CHECK(x) \
    do { if (!(x)) { std::fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #x); ++failures; } } while (0)

int main() {
    // The average is capped so pictures have headroom; a lower request is left alone.
    CHECK(fitting_bitrate_kbps(500000, 72) == 338688);
    CHECK(fitting_bitrate_kbps(50000, 72) == 50000);
    CHECK(fitting_bitrate_kbps(600000, 120) == 564480);
    // The buffer is in bytes and below one maximum picture.
    CHECK(vbv_buffer_bytes(72000, 72) == 175000);
    CHECK(vbv_buffer_bytes(5000000, 72) < kMaxPicture);

    {  // An oversized picture is refused and the rate drops at once.
        RateController c(100000, 72);
        const uint32_t before = c.rate(false);
        CHECK(!c.picture(kMaxPicture * 16 / 10, false));
        CHECK(c.rate(false) < before * 6 / 10);
    }
    {  // A picture close to the limit is sent, and the rate drops before one is lost.
        RateController c(100000, 72);
        const uint32_t before = c.rate(false);
        CHECK(c.picture(kMaxPicture * 97 / 100, false));
        CHECK(c.rate(false) < before);
    }
    {  // After a busy scene the rate comes all the way back, but not instantly.
        RateController c(100000, 72);
        for (int i = 0; i < 6; ++i) c.picture(kMaxPicture * 2, false);
        const uint32_t low = c.rate(false);
        CHECK(low < c.cap() / 5);
        for (int i = 0; i < 60; ++i) c.picture(kMaxPicture / 8, false);
        CHECK(c.rate(false) == low);
        for (int i = 0; i < 72 * 30; ++i) c.picture(kMaxPicture * 4 / 10, false);
        CHECK(c.rate(false) == c.cap());
    }
    {  // Pictures between comfortable and near the limit hold the rate where it is.
        RateController c(100000, 72);
        c.picture(kMaxPicture * 16 / 10, false);
        const uint32_t held = c.rate(false);
        for (int i = 0; i < 2000; ++i) c.picture(kMaxPicture * 91 / 100, false);
        CHECK(c.rate(false) == held);
    }
    {  // Repeated overshoots never take the rate to zero.
        RateController c(100000, 72);
        for (int i = 0; i < 100; ++i) c.picture(kMaxPicture * 8, false);
        CHECK(c.rate(false) == RateController::kMinKbps);
    }
    {  // Keyframes start below the cap and adapt separately from the pictures between them.
        RateController c(100000, 72);
        const uint32_t first = c.rate(true);
        CHECK(first < c.rate(false));
        CHECK(!c.picture(kMaxPicture * 2, true));
        CHECK(c.rate(true) < first);
        CHECK(c.rate(false) == c.cap());
        const uint32_t low = c.rate(true);
        CHECK(c.picture(kMaxPicture / 4, true));
        CHECK(c.rate(true) > low);
        for (int i = 0; i < 60; ++i) c.picture(kMaxPicture / 4, true);
        CHECK(c.rate(true) == c.cap());
    }
    {  // A new encoder starts from the top again.
        RateController c(100000, 72);
        c.picture(kMaxPicture * 4, false);
        c.reset();
        CHECK(c.rate(false) == c.cap());
    }
    if (!failures) std::puts("rate_control_test: ok");
    return failures ? 1 : 0;
}
