// Checks when the driver closes SteamVR after the headset ends its session.
#include <cstdio>

#include "link/exit_watch.h"

using namespace openlink::link;

static int failures = 0;
#define CHECK(cond)                                                          \
    do {                                                                     \
        if (!(cond)) {                                                       \
            std::fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond); \
            ++failures;                                                      \
        }                                                                    \
    } while (0)

static constexpr uint64_t S = 1'000'000'000ull;

int main() {
    {  // A session that ends closes SteamVR after the delay, once.
        ExitWatch w(10);
        CHECK(!w.observe(LinkState::Idle, 0));
        CHECK(!w.observe(LinkState::Streaming, 1 * S));
        CHECK(!w.observe(LinkState::Ended, 2 * S));
        CHECK(!w.observe(LinkState::Ended, 11 * S));
        CHECK(w.observe(LinkState::Ended, 12 * S));
        CHECK(!w.observe(LinkState::Ended, 13 * S));
    }
    {  // Zero delay acts at once.
        ExitWatch w(0);
        w.observe(LinkState::Starting, 0);
        CHECK(w.observe(LinkState::Ended, 1));
    }
    {  // A new session within the delay cancels it.
        ExitWatch w(10);
        w.observe(LinkState::Streaming, 0);
        w.observe(LinkState::Ended, 1 * S);
        CHECK(!w.observe(LinkState::Starting, 5 * S));
        CHECK(!w.observe(LinkState::Streaming, 20 * S));
        CHECK(!w.observe(LinkState::Ended, 21 * S));  // a fresh end starts a fresh wait
        CHECK(w.observe(LinkState::Ended, 31 * S));
    }
    {  // No session seen by this driver: an end is not ours to act on.
        ExitWatch w(0);
        CHECK(!w.observe(LinkState::Ended, 0));
        CHECK(!w.observe(LinkState::Ended, 100 * S));
    }
    {  // A dropped connection never closes SteamVR.
        ExitWatch w(0);
        w.observe(LinkState::Streaming, 0);
        CHECK(!w.observe(LinkState::Disconnected, 1 * S));
        CHECK(!w.observe(LinkState::Idle, 100 * S));
    }
    {  // A negative delay turns it off.
        ExitWatch w(-1);
        w.observe(LinkState::Streaming, 0);
        CHECK(!w.observe(LinkState::Ended, 100 * S));
    }
    if (failures) return 1;
    std::puts("exit_watch_test: ok");
    return 0;
}
