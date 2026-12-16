#pragma once
// POSIX debug hosts only. Define Z42_STATIC_DEBUG before including z42.h.
#include <z42.h>
#include <arpa/inet.h>
#include <sys/socket.h>
#include <unistd.h>
#include <cerrno>
#include <charconv>
#include <chrono>
#include <condition_variable>
#include <cstdlib>
#include <mutex>
#include <set>
#include <string>
#include <thread>

namespace z42 {
struct RemoteOptions {
    uint16_t port = 4711;
    unsigned timeout_ms = 15000;
    std::string token;

    static bool number(const std::string& s, unsigned& value) {
        auto end = s.data() + s.size();
        auto result = std::from_chars(s.data(), end, value);
        return result.ec == std::errc{} && result.ptr == end && value != 0;
    }

    // Tokens stay out of argv and process listings. Embedded hosts may pass a
    // secret directly when they have no environment or command line.
    static bool parse(int argc, const char* const argv[], RemoteOptions& out,
                      const char* secret = std::getenv("Z42_DEBUG_TOKEN")) {
        RemoteOptions options;
        if (!secret) return false;
        options.token = secret;
        for (int i = 1; i < argc; ++i) {
            std::string arg(argv[i]);
            unsigned n;
            if (arg == "--") break;
            if (arg == "--debug-port") {
                if (++i >= argc || !number(argv[i], n) || n > 65535) return false;
                options.port = static_cast<uint16_t>(n);
            } else if (arg == "--debug-timeout-ms") {
                if (++i >= argc || !number(argv[i], options.timeout_ms)) return false;
            } else if (arg.rfind("--debug-", 0) == 0) return false;
        }
        if (!options.valid()) return false;
        out = options;
        return true;
    }

    bool valid() const {
        return port && timeout_ms >= 3000 && timeout_ms <= 120000 &&
            token.size() >= 32 && token.size() <= 128 &&
            token.find_first_not_of("0123456789abcdefABCDEF") == std::string::npos;
    }
};

class RemoteDebugger {
    const RemoteOptions options;
    int fd = -1;
    std::thread reader;
    std::mutex state;
    std::condition_variable changed;
    std::set<unsigned> paused;
    unsigned next = 1;
    bool live = false;
    std::string input;

    // Only the reader receives after the handshake. Writes hold state so
    // simultaneous breakpoint callbacks cannot interleave their records.
    bool send_line(std::string line) {
        if (line.size() > 65536 || line.find_first_of("\r\n") != std::string::npos) return false;
        line += '\n';
        int flags = 0;
#ifdef MSG_NOSIGNAL
        flags = MSG_NOSIGNAL;
#endif
        for (size_t sent = 0; sent < line.size();) {
            auto n = send(fd, line.data() + sent, line.size() - sent, flags);
            if (n < 0 && errno == EINTR) continue;
            if (n <= 0) return false;
            sent += n;
        }
        return true;
    }

    bool receive(std::string& line) {
        auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(options.timeout_ms);
        while (std::chrono::steady_clock::now() < deadline) {
            auto pos = input.find('\n');
            if (pos != std::string::npos) {
                if (pos > 65536) return false;
                line = input.substr(0, pos);
                input.erase(0, pos + 1);
                return true;
            }
            if (input.size() > 65536) return false;
            char buf[4096];
            auto n = recv(fd, buf, sizeof(buf), 0);
            if (n < 0 && errno == EINTR) continue;
            if (n <= 0) return false;
            input.append(buf, n);
        }
        return false;
    }

    void release() {
        live = false;
        paused.clear();
        if (fd >= 0) shutdown(fd, SHUT_RDWR);
        changed.notify_all();
    }

    void listen_loop() noexcept {
        try {
            std::string line;
            while (receive(line)) {
                std::lock_guard<std::mutex> lock(state);
                if (!live) return;
                if (line == "PING") {
                    if (!send_line("PONG")) break;
                    continue;
                }
                unsigned id;
                if (line.rfind("CONTINUE\t", 0) != 0 ||
                    !RemoteOptions::number(line.substr(9), id) || !paused.erase(id)) break;
                changed.notify_all();
            }
        } catch (...) {}
        std::lock_guard<std::mutex> lock(state);
        release();
    }

    static void stop(uintptr_t cookie, const uint8_t* file, size_t size, uint32_t line,
                     uint32_t column, const uint8_t* name, size_t length) noexcept {
        auto& self = *reinterpret_cast<RemoteDebugger*>(cookie);
        std::unique_lock<std::mutex> lock(self.state);
        if (!self.live) return;
        try {
            unsigned id = self.next++;
            std::string row = "STOP\t" + std::to_string(id) + "\t" + std::to_string(line) +
                "\t" + std::to_string(column) + "\t";
            row.append(reinterpret_cast<const char*>(file), size);
            row += '\t';
            row.append(reinterpret_cast<const char*>(name), length);
            if (!id || !self.send_line(row)) return self.release();
            self.paused.insert(id);
            self.changed.wait(lock, [&] { return !self.paused.count(id); });
        } catch (...) {
            self.release();
        }
    }

    bool connect_host(Z42HostRef host) {
        fd = socket(AF_INET, SOCK_STREAM, 0);
        if (fd < 0) return false;
#ifdef SO_NOSIGPIPE
        int yes = 1;
        if (setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &yes, sizeof(yes))) return false;
#endif
        timeval timeout{};
        timeout.tv_sec = options.timeout_ms / 1000;
        timeout.tv_usec = options.timeout_ms % 1000 * 1000;
        if (setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout)) ||
            setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &timeout, sizeof(timeout))) return false;
        sockaddr_in address{};
        address.sin_family = AF_INET;
        address.sin_port = htons(options.port);
        address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        if (connect(fd, reinterpret_cast<sockaddr*>(&address), sizeof(address)) ||
            !send_line("Z42/1\t" + options.token)) return false;
        std::string row;
        while (receive(row)) {
            if (row == "READY") return true;
            auto sep = row.find('\t', 6);
            unsigned line;
            if (row.rfind("BREAK\t", 0) != 0 || sep == std::string::npos || sep + 1 == row.size() ||
                !RemoteOptions::number(row.substr(6, sep - 6), line)) return false;
            if (z42_host_add_breakpoint(host, row.c_str() + sep + 1, line, stop,
                    reinterpret_cast<uintptr_t>(this)) != Z42_HOST_OK) return false;
        }
        return false;
    }

public:
    explicit RemoteDebugger(const RemoteOptions& config) : options(config) {}
    RemoteDebugger(const RemoteDebugger&) = delete;
    RemoteDebugger& operator=(const RemoteDebugger&) = delete;
    ~RemoteDebugger() { finish(); }

    // Keep this object alive through host shutdown, including failed attach.
    bool attach(Z42HostRef host) {
        if (fd >= 0 || next != 1 || !options.valid()) return false;
        try {
            if (connect_host(host)) {
                live = true;
                reader = std::thread(&RemoteDebugger::listen_loop, this);
                return true;
            }
        } catch (...) {}
        finish();
        return false;
    }

    bool finish() noexcept {
        if (fd < 0) return true;
        bool sent = false;
        {
            std::lock_guard<std::mutex> lock(state);
            try { sent = live && send_line("EXIT"); } catch (...) {}
            release();
        }
        if (reader.joinable()) reader.join();
        ::close(fd);
        fd = -1;
        return sent;
    }
};
}
