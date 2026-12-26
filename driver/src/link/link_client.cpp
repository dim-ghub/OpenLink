#include "link/link_client.h"

#ifdef _WIN32
#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#else
#include <arpa/inet.h>
#include <cerrno>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>
#endif

#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <string>

namespace ulnk::link {

namespace {
#ifdef _WIN32
using Socket = SOCKET;
constexpr Socket kNoSocket = INVALID_SOCKET;
void close_socket(Socket s) { closesocket(s); }
uint32_t process_id() { return uint32_t(GetCurrentProcessId()); }
void sleep_ms(unsigned ms) { Sleep(ms); }
// A receive that timed out or would block: poll again.
bool recv_timed_out() {
    const int err = WSAGetLastError();
    return err == WSAETIMEDOUT || err == WSAEWOULDBLOCK;
}
void set_timeout(Socket s, int option, unsigned ms) {
    const DWORD v = ms;
    setsockopt(s, SOL_SOCKET, option, reinterpret_cast<const char*>(&v), sizeof(v));
}
#else
using Socket = int;
constexpr Socket kNoSocket = -1;
void close_socket(Socket s) { close(s); }
uint32_t process_id() { return uint32_t(getpid()); }
void sleep_ms(unsigned ms) { usleep(useconds_t(ms) * 1000); }
bool recv_timed_out() { return errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR; }
void set_timeout(Socket s, int option, unsigned ms) {
    timeval v{};
    v.tv_sec = ms / 1000;
    v.tv_usec = suseconds_t(ms % 1000) * 1000;
    setsockopt(s, SOL_SOCKET, option, &v, sizeof(v));
}
#endif

// An environment variable, empty when unset.
std::string env(const char* name) {
    const char* v = std::getenv(name);  // NOLINT(concurrency-mt-unsafe): read-only use
    return v ? std::string(v) : std::string();
}

constexpr size_t kMaxOutbox = 64;  // queued messages; frames beyond this are dropped

uint64_t now_ns() {
    return uint64_t(std::chrono::duration_cast<std::chrono::nanoseconds>(
                        std::chrono::steady_clock::now().time_since_epoch())
                        .count());
}

int hexval(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

// Same rule as the server (`driver_link_io::default_dir`).
// Same rule as the server (driver_link_io.rs `default_dir`). On Unix it is under the home
// directory: vrserver runs in Steam's runtime container, which shares home but not /run/user.
std::string link_file_path() {
    std::string dir = env("OPENLINK_LINK_DIR");
#ifdef _WIN32
    const char sep = '\\';
    if (dir.empty()) {
        dir = env("LOCALAPPDATA");
        if (dir.empty()) return {};
        dir += "\\OpenLink";
    }
#else
    const char sep = '/';
    if (dir.empty()) {
        dir = env("XDG_STATE_HOME");
        if (dir.empty() || dir[0] != '/') {
            dir = env("HOME");
            if (dir.empty() || dir[0] != '/') return {};
            dir += "/.local/state";
        }
        dir += "/openlink";
    }
#endif
    return dir + sep + "driver-link.token";
}

bool read_file(const std::string& path, std::string& out) {
    FILE* f = std::fopen(path.c_str(), "rb");
    if (!f) return false;
    char buf[256];
    const size_t n = std::fread(buf, 1, sizeof(buf), f);
    std::fclose(f);
    out.assign(buf, n);
    return n > 0;
}

// Sends everything or fails. The socket is blocking with a send timeout.
bool send_all(Socket s, const uint8_t* p, size_t n) {
    while (n) {
#ifdef _WIN32
        const int w = send(s, reinterpret_cast<const char*>(p), int(n > 65536 ? 65536 : n), 0);
#else
        const ssize_t w = send(s, p, n > 65536 ? 65536 : n, MSG_NOSIGNAL);
        if (w < 0 && errno == EINTR) continue;
#endif
        if (w <= 0) return false;
        p += w;
        n -= size_t(w);
    }
    return true;
}
}  // namespace

bool parse_target(const char* text, size_t len, LinkTarget& out) {
    bool have_port = false, have_token = false;
    size_t i = 0;
    while (i < len) {
        size_t e = i;
        while (e < len && text[e] != '\n' && text[e] != '\r') ++e;
        const std::string line(text + i, e - i);
        i = e + 1;
        if (line.rfind("port=", 0) == 0) {
            const std::string v = line.substr(5);
            if (v.empty() || v.size() > 5) return false;
            unsigned long port = 0;
            for (char c : v) {
                if (c < '0' || c > '9') return false;
                port = port * 10 + unsigned(c - '0');
            }
            if (port == 0 || port > 65535) return false;
            out.port = uint16_t(port);
            have_port = true;
        } else if (line.rfind("token=", 0) == 0) {
            const std::string v = line.substr(6);
            if (v.size() != kTokenLen * 2) return false;
            for (size_t k = 0; k < kTokenLen; ++k) {
                const int hi = hexval(v[2 * k]), lo = hexval(v[2 * k + 1]);
                if (hi < 0 || lo < 0) return false;
                out.token[k] = uint8_t(hi * 16 + lo);
            }
            have_token = true;
        }
    }
    return have_port && have_token;
}

int parse_hint(const char* text, size_t len, const char* key) {
    const std::string prefix = std::string(key) + "=";
    size_t i = 0;
    while (i < len) {
        size_t e = i;
        while (e < len && text[e] != '\n' && text[e] != '\r') ++e;
        const std::string line(text + i, e - i);
        i = e + 1;
        if (line.rfind(prefix, 0) != 0) continue;
        const std::string v = line.substr(prefix.size());
        if (v.empty() || v.size() > 6) return -1;
        int n = 0;
        for (char c : v) {
            if (c < '0' || c > '9') return -1;
            n = n * 10 + (c - '0');
        }
        return n;
    }
    return -1;
}

int server_hint(const char* key) {
    const std::string path = link_file_path();
    std::string text;
    if (path.empty() || !read_file(path, text)) return -1;
    return parse_hint(text.data(), text.size(), key);
}

void LinkClient::start() {
    if (thread_.joinable()) return;
    stop_ = false;
    thread_ = std::thread(&LinkClient::run, this);
}

void LinkClient::stop() {
    stop_ = true;
    if (thread_.joinable()) thread_.join();
}

LinkSnapshot LinkClient::snapshot() const {
    std::lock_guard<std::mutex> lock(mutex_);
    return snapshot_;
}

bool LinkClient::enqueue(std::vector<uint8_t> bytes, bool droppable) {
    if (!connected_.load()) {
        ++dropped_;
        return false;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    if (droppable && outbox_.size() >= kMaxOutbox) {
        ++dropped_;
        return false;
    }
    outbox_.push_back(std::move(bytes));
    return true;
}

bool LinkClient::send_config(const StreamConfigMsg& config) {
    auto bytes = encode_stream_config(config);
    {
        std::lock_guard<std::mutex> lock(mutex_);
        last_config_ = bytes;  // replayed on reconnect, even if not connected now
    }
    return enqueue(std::move(bytes), false);
}

bool LinkClient::send_frame(const FrameMsg& frame) { return enqueue(encode_frame(frame), true); }
bool LinkClient::send_haptic(const HapticMsg& haptic) { return enqueue(encode_haptic(haptic), true); }

void LinkClient::run() {
#ifdef _WIN32
    WSADATA wsa{};
    if (WSAStartup(MAKEWORD(2, 2), &wsa) != 0) return;
#endif
    unsigned backoff_ms = 250;
    while (!stop_.load()) {
        bool served = false;
        const std::string path = link_file_path();
        std::string text;
        LinkTarget target;
        if (!path.empty() && read_file(path, text) && parse_target(text.data(), text.size(), target)) {
            Socket s = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
            if (s != kNoSocket) {
                sockaddr_in addr{};
                addr.sin_family = AF_INET;
                addr.sin_port = htons(target.port);
                addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
                set_timeout(s, SO_SNDTIMEO, 2000);
                set_timeout(s, SO_RCVTIMEO, 5);  // reads poll so the loop also drains the outbox
                const int nodelay = 1;
                setsockopt(s, IPPROTO_TCP, TCP_NODELAY, reinterpret_cast<const char*>(&nodelay),
                           sizeof(nodelay));
                if (connect(s, reinterpret_cast<sockaddr*>(&addr), sizeof(addr)) == 0) {
                    served = serve(uintptr_t(s), target);
                }
                close_socket(s);
            }
        }
        connected_ = false;
        state_ = uint16_t(LinkState::Disconnected);
        {
            std::lock_guard<std::mutex> lock(mutex_);
            snapshot_ = LinkSnapshot{};
            have_sequence_ = false;
            outbox_.clear();
        }
        backoff_ms = served ? 250 : (backoff_ms < 4000 ? backoff_ms * 2 : 4000);
        for (unsigned waited = 0; waited < backoff_ms && !stop_.load(); waited += 50) sleep_ms(50);
    }
#ifdef _WIN32
    WSACleanup();
#endif
}

}  // namespace ulnk::link

namespace ulnk::link {

// Runs one connection to completion. Returns true if the server accepted us (Welcome).
bool LinkClient::serve(uintptr_t sock, const LinkTarget& target) {
    const Socket s = Socket(sock);
    if (!send_all(s, encode_hello(target.token, process_id()).data(), 8 + 28)) return false;

    Decoder decoder;
    bool welcomed = false;
    uint8_t buf[4096];
    while (!stop_.load()) {
        const auto n = recv(s, reinterpret_cast<char*>(buf), int(sizeof(buf)), 0);
        if (n == 0) break;  // server closed
        if (n < 0) {
            if (!recv_timed_out()) break;
        } else {
            decoder.push(buf, size_t(n));
        }
        Message m;
        while (decoder.next(m)) {
            if (!welcomed) {
                if (m.kind != Kind::Welcome || m.welcome.version != kVersion) return false;
                welcomed = true;
                state_ = uint16_t(LinkState::Idle);
                std::vector<uint8_t> config;
                {
                    std::lock_guard<std::mutex> lock(mutex_);
                    config = last_config_;
                    if (!config.empty()) outbox_.push_back(std::move(config));
                }
                // A new connection (possibly a restarted server) has none of the pictures sent
                // before: the next one must be a keyframe, even if the encoder never saw the link drop.
                keyframe_requested_ = true;
                connected_ = true;
                continue;
            }
            switch (m.kind) {
            case Kind::Tracking: {
                std::lock_guard<std::mutex> lock(mutex_);
                // Sequence numbers restart per connection; anything not newer is stale.
                if (have_sequence_ && int32_t(m.tracking.sequence - last_sequence_) <= 0) break;
                have_sequence_ = true;
                last_sequence_ = m.tracking.sequence;
                snapshot_.have_tracking = true;
                snapshot_.tracking = m.tracking;
                snapshot_.received_ns = now_ns();
                break;
            }
            case Kind::Status:
                state_ = uint16_t(m.status);
                break;
            case Kind::KeyframeRequest:
                keyframe_requested_ = true;
                break;
            case Kind::Floor: {
                std::lock_guard<std::mutex> lock(mutex_);
                snapshot_.floor_y = m.floor_y;
                snapshot_.floor_revision += 1;
                break;
            }
            case Kind::RateScale: {
                std::lock_guard<std::mutex> lock(mutex_);
                snapshot_.rate_percent = m.rate_percent;
                break;
            }
            case Kind::Latency: {
                std::lock_guard<std::mutex> lock(mutex_);
                snapshot_.latency = m.latency;
                snapshot_.latency_revision += 1;
                break;
            }
            case Kind::Bye:
                return welcomed;
            default:
                return welcomed;  // Welcome twice or Reject after Welcome: protocol error
            }
        }
        if (decoder.failed()) return welcomed;

        std::vector<std::vector<uint8_t>> pending;
        {
            std::lock_guard<std::mutex> lock(mutex_);
            pending.swap(outbox_);
        }
        for (const auto& bytes : pending)
            if (!send_all(s, bytes.data(), bytes.size())) return welcomed;
    }
    if (welcomed) send_all(s, encode_bye().data(), 8);
    return welcomed;
}

}  // namespace ulnk::link

namespace ulnk::link {
bool server_advertised() {
    const std::string path = link_file_path();
    std::string text;
    LinkTarget target;
    return !path.empty() && read_file(path, text) && parse_target(text.data(), text.size(), target);
}
}  // namespace ulnk::link
