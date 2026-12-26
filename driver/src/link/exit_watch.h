#pragma once
// Decides when the driver should close SteamVR because the headset ended its session (the
// headset's own Disconnect button). Pure, so it is tested without SteamVR.
//
// Only an end that follows a session this driver saw start counts: a driver that arrives after
// the headset left, or a dropped connection (state Disconnected), never closes SteamVR. If a new
// session starts within the delay, nothing happens.
#include <cstdint>

#include "link/link_codec.h"

namespace openlink::link {

class ExitWatch {
public:
    // `delay_s`: seconds to wait after the end; negative turns this off.
    explicit ExitWatch(double delay_s) : delay_s_(delay_s) {}

    // Feed the current server state; true once, when SteamVR should be closed.
    bool observe(LinkState state, uint64_t now_ns) {
        if (delay_s_ < 0 || fired_) return false;
        switch (state) {
        case LinkState::Starting:
        case LinkState::Streaming:
            seen_session_ = true;
            ended_ = false;
            return false;
        case LinkState::Ended:
            if (!seen_session_) return false;
            if (!ended_) {
                ended_ = true;
                ended_at_ns_ = now_ns;
            }
            if (now_ns - ended_at_ns_ < uint64_t(delay_s_ * 1e9)) return false;
            fired_ = true;
            return true;
        default:
            ended_ = false;
            return false;
        }
    }

private:
    double delay_s_;
    bool seen_session_ = false;
    bool ended_ = false;
    bool fired_ = false;
    uint64_t ended_at_ns_ = 0;
};

}  // namespace openlink::link
