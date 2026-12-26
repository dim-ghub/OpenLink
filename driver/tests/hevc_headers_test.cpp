// Pure tests for the HEVC header writer (src/linux/hevc_headers.h). The headers' acceptance by a
// real decoder is checked by tests/vaapi_encoder_probe.cpp, which needs a GPU.
#include <cstdio>
#include <vector>

#include "linux/hevc_headers.h"

using namespace openlink::linux_vr;

static int failures = 0;
#define CHECK(c)                                                         \
    do {                                                                 \
        if (!(c)) {                                                      \
            std::printf("FAIL %s:%d: %s\n", __FILE__, __LINE__, #c);     \
            ++failures;                                                  \
        }                                                                \
    } while (0)

int main() {
    {  // ue(v): 0 -> 1, 1 -> 010, 2 -> 011, 3 -> 00100; se(v): 1 -> 010, -1 -> 011
        BitWriter w;
        w.ue(0);
        w.ue(1);
        w.ue(2);
        w.ue(3);
        CHECK(w.bit_count() == 1 + 3 + 3 + 5);
        w.rbsp_trailing_bits();
        // 1 010 011 0 | 0100 1000 -> 0xA6 0x48
        CHECK(w.bytes().size() == 2 && w.bytes()[0] == 0xA6 && w.bytes()[1] == 0x48);
        BitWriter s;
        s.se(1);
        s.se(-1);
        s.se(0);
        s.rbsp_trailing_bits();  // 010 011 1 1 -> 0x4F
        CHECK(s.bytes().size() == 1 && s.bytes()[0] == 0x4F);
    }
    {  // emulation prevention: 00 00 0x (x <= 3) gets a 03 inserted
        std::vector<uint8_t> out;
        append_nal(out, kNalSps, {0x00, 0x00, 0x01, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00});
        const std::vector<uint8_t> want = {0, 0, 0, 1, 0x42, 0x01, 0x00, 0x00, 0x03, 0x01,
                                           0x00, 0x00, 0x04, 0x00, 0x00, 0x03, 0x00};
        CHECK(out == want);
    }
    {  // parameter sets: three NAL units in order; cropping for a size off the coding block grid
        HevcConfig c;
        c.width = 3840;
        c.height = 2066;
        c.fps = 90;
        c.finalize();
        CHECK(c.coded_width == 3840 && c.coded_height == 2072);
        CHECK(c.level_idc == 156);  // 8.0 Mpixel/frame fits 5.x; 716 Msample/s needs 5.2
        const auto ps = parameter_sets(c);
        std::vector<uint8_t> types;
        for (size_t i = 0; i + 4 < ps.size(); ++i)
            if (ps[i] == 0 && ps[i + 1] == 0 && ps[i + 2] == 0 && ps[i + 3] == 1) types.push_back(ps[i + 4] >> 1);
        CHECK((types == std::vector<uint8_t>{kNalVps, kNalSps, kNalPps}));
    }
    {  // slice headers are byte aligned and start with the right NAL type
        HevcConfig c;
        c.width = 1920;
        c.height = 1088;
        c.finalize();
        size_t bits = 0;
        const auto idr = slice_header(c, {true, 0, 0, 0}, bits);
        CHECK(bits == idr.size() * 8 && (idr[4] >> 1) == kNalIdrWRadl);
        const auto p = slice_header(c, {false, 5, 4, -2}, bits);
        CHECK((p[4] >> 1) == kNalTrailR);
    }
    if (failures) return 1;
    std::printf("hevc_headers_test: ok\n");
    return 0;
}
