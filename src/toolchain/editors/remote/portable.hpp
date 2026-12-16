#pragma once
// Debug-only POSIX hosts. Define Z42_STATIC_DEBUG before including z42.h.
// Forward device loopback to the adapter via a trusted tunnel.
#include <z42.h>
#include <arpa/inet.h>
#include <sys/socket.h>
#include <unistd.h>
#include <cerrno>
#include <sstream>
#include <string>

namespace z42 {
class RemoteDebugger {
    const uint16_t port;
    const std::string token;

    struct Socket {
        int fd = socket(AF_INET, SOCK_STREAM, 0);
        ~Socket() { if (fd >= 0) ::close(fd); }
    };

    // One request per connection. The adapter closes each response, including
    // the suspended /stop response after the IDE issues continue.
    bool post(const char* route, const std::string& body, std::string& result) const {
        Socket connection;
        if (connection.fd < 0 || !port || token.size() < 32 || token.size() > 128 ||
            token.find_first_not_of("0123456789abcdefABCDEF") != std::string::npos) return false;
        int fd = connection.fd;
        int flags = 0;
#ifdef SO_NOSIGPIPE
        int yes = 1;
        if (setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &yes, sizeof(yes))) return false;
#else
        flags = MSG_NOSIGNAL;
#endif
        sockaddr_in address{};
        address.sin_family = AF_INET;
        address.sin_port = htons(port);
        address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        if (connect(fd, reinterpret_cast<sockaddr*>(&address), sizeof(address))) return false;
        std::string request = std::string("POST /") + route + " HTTP/1.1\r\nHost: 127.0.0.1:" +
            std::to_string(port) + "\r\nAuthorization: Bearer " + token +
            "\r\nConnection: close\r\nContent-Length: " + std::to_string(body.size()) + "\r\n\r\n" + body;
        for (size_t sent = 0; sent < request.size();) {
            auto n = send(fd, request.data() + sent, request.size() - sent, flags);
            if (n < 0 && errno == EINTR) continue;
            if (n <= 0) return false;
            sent += n;
        }
        char buf[4096];
        std::string response;
        for (;;) {
            auto n = recv(fd, buf, sizeof(buf), 0);
            if (n < 0 && errno == EINTR) continue;
            if (n < 0 || response.size() > 1024 * 1024) return false;
            if (!n) break;
            response.append(buf, n);
        }
        auto split = response.find("\r\n\r\n");
        if (split == std::string::npos || response.find("HTTP/1.1 200 ") != 0) return false;
        result = response.substr(split + 4);
        return true;
    }

    static void stop(uintptr_t cookie, const uint8_t* file, size_t size, uint32_t line,
                     uint32_t column, const uint8_t* name, size_t length) noexcept {
        try {
            std::string body = std::to_string(line) + "\t" + std::to_string(column) + "\t";
            body.append(reinterpret_cast<const char*>(file), size);
            body += '\t';
            body.append(reinterpret_cast<const char*>(name), length);
            std::string result;
            reinterpret_cast<const RemoteDebugger*>(cookie)->post("stop", body, result);
        } catch (...) {
            // A failed transport must release the mutator and never unwind into Rust.
        }
    }

public:
    RemoteDebugger(uint16_t port, const std::string& token) : port(port), token(token) {}
    RemoteDebugger(const RemoteDebugger&) = delete;
    RemoteDebugger& operator=(const RemoteDebugger&) = delete;

    // Keep this object alive until host shutdown and all callbacks finish.
    bool attach(Z42HostRef host) const {
        std::string body;
        if (!post("breakpoints", "", body)) return false;
        std::istringstream rows(body);
        std::string row;
        while (std::getline(rows, row)) {
            std::istringstream item(row);
            uint32_t line;
            std::string file;
            if (!(item >> line) || item.get() != '\t' || !std::getline(item, file)) return false;
            if (z42_host_add_breakpoint(host, file.c_str(), line, stop,
                    reinterpret_cast<uintptr_t>(this)) != Z42_HOST_OK) return false;
        }
        return true;
    }

    bool finish() const {
        std::string result;
        return post("exit", "", result);
    }
};
}
