// Linux, needs a GPU with VA-API HEVC encoding: allocates two eye images the way the driver does
// for SteamVR (linear DMA-BUFs), draws a moving pattern into them, encodes a short stream with
// VaapiEncoder and writes it as Annex B HEVC for decoding with ffmpeg. Not a ctest; run by hand:
//   vaapi_encoder_probe <out.hevc> [frames] [intra|p] [linear|tiled] [render node]
#include <algorithm>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

#include "linux/vaapi_encoder.h"

using namespace openlink::linux_vr;

static void draw(std::vector<uint8_t>& px, uint32_t w, uint32_t h, int frame, int eye) {
    px.resize(size_t(w) * h * 4);
    const uint32_t box = w / 8, bx = (frame * 16) % (w - box), by = h / 2 - box / 2;
    for (uint32_t y = 0; y < h; ++y)
        for (uint32_t x = 0; x < w; ++x) {
            uint8_t* p = &px[(size_t(y) * w + x) * 4];
            const bool in_box = x >= bx && x < bx + box && y >= by && y < by + box;
            p[0] = in_box ? 255 : uint8_t(x * 255 / w);   // R: gradient
            p[1] = in_box ? 255 : uint8_t(y * 255 / h);   // G: gradient
            p[2] = in_box ? 255 : uint8_t(eye ? 200 : 40);  // B: tells the eyes apart
            p[3] = 255;
        }
}

int main(int argc, char** argv) {
    if (argc < 2) {
        std::printf("usage: %s <out.hevc> [frames] [intra|p] [linear|tiled] [render node]\n", argv[0]);
        return 1;
    }
    const int frames = argc > 2 ? std::atoi(argv[2]) : 60;
    const bool intra = argc > 3 ? std::string(argv[3]) != "p" : true;
    const bool tiled = argc > 4 && std::string(argv[4]) == "tiled";
    const char* node = argc > 5 ? argv[5] : "/dev/dri/renderD128";
    const uint32_t eye_w = 1832, eye_h = 1920;  // a Quest 3-like eye, not a multiple of 32

    DmabufAllocator alloc;
    if (!alloc.init([](const std::string& m) { std::printf("%s\n", m.c_str()); })) return 2;
    DmabufImage eyes[2];
    // Tiled: any layout Vulkan can export, as SteamVR's own list allows several.
    const auto mods = tiled ? alloc.supported_modifiers(VK_FORMAT_R8G8B8A8_SRGB) : std::vector<uint64_t>{};
    for (auto& e : eyes)
        if (!alloc.create(eye_w, eye_h, VK_FORMAT_R8G8B8A8_SRGB, mods, e)) return 3;

    openlink::video::EncoderParams params;
    params.width = eye_w * 2;
    params.height = eye_h;
    params.fps = 72;
    params.bitrate_kbps = 100000;
    params.intra_only = intra;
    params.min_qp = 20;
    std::string reason;
    auto enc = VaapiEncoder::create(node, params, reason);
    if (!enc) {
        std::printf("no encoder: %s\n", reason.c_str());
        return 4;
    }
    std::printf("%s, %ux%u, %s\n", enc->name(), params.width, params.height, intra ? "intra only" : "IDR + P");
    FILE* out = std::fopen(argv[1], "wb");
    if (!out) return 5;
    std::vector<uint8_t> px;
    size_t largest = 0, total = 0;
    double encode_ms = 0, worst_ms = 0;
    for (int f = 0; f < frames; ++f) {
        for (int e = 0; e < 2; ++e) {
            draw(px, eye_w, eye_h, f, e);
            if (!alloc.upload(eyes[e], px)) return 6;
        }
        openlink::video::EncodedFrame frame;
        std::string error;
        const auto t0 = std::chrono::steady_clock::now();
        const EyeSource left{&eyes[0]}, right{&eyes[1]};
        if (!enc->encode(left, right, f == 30, frame, error)) {
            std::printf("frame %d: %s\n", f, error.c_str());
            return 7;
        }
        const double ms = std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - t0).count();
        encode_ms += ms;
        if (ms > worst_ms) worst_ms = ms;
        largest = std::max(largest, frame.data.size());
        total += frame.data.size();
        std::fwrite(frame.data.data(), 1, frame.data.size(), out);
        if (f < 3 || f == 30) std::printf("frame %d: %zu bytes%s\n", f, frame.data.size(), frame.keyframe ? " (key)" : "");
    }
    std::fclose(out);
    std::printf("%d frames, average %zu bytes, largest %zu, encode average %.2f ms, worst %.2f ms\n", frames,
                total / size_t(frames), largest, encode_ms / frames, worst_ms);
    enc.reset();
    for (auto& e : eyes) alloc.destroy(e);
    return 0;
}
