# z42.net — 网络库

## 职责

异步非阻塞的网络类型：基于跨平台 PAL `IoReactor` 的非阻塞 TCP / UDP、基于弹性阻塞池的 DNS / TLS 客户端、异步 HTTP/1.1 客户端（线程安全多连接 keep-alive 池，支持 `http://` 与 `https://` 流式响应）与结构化并发服务端（`Task.Scope` + `Semaphore`）、异步 WebSocket 客户端（支持 `ws://` 与 `wss://`）与服务端（支持 RFC 6455 客户端掩码帧）。
全部 I/O 入口均为 `async` 方法并响应 `Cancellation`；同步调用方可用 `sync` 桥接。

## 功能索引
公开 API 的完整签名见 [reference 包页](../../../docs/reference/src/stdlib/net.md)（由源码 doc 注释生成）。

## 核心文件

| 文件 | 类型 | 职责 |
|------|------|------|
| `src/TcpClient.z42` | `TcpClient` | 异步非阻塞 TCP 客户端（`async Connect` / `ConnectTo` / `GetStream` / 读写与连接超时 / `Close`） |
| `src/TcpListener.z42` | `TcpListener` | 异步非阻塞 TCP 服务端（`Create` / `Bind` / `Start` / `async AcceptTcpClient` / `Stop`） |
| `src/NetworkStream.z42` | `NetworkStream` | `Std.IO.Stream` 子类，基于 `IoReactor` 的异步非阻塞字节读写 |
| `src/UdpClient.z42` / `src/UdpReceiveResult.z42` | `UdpClient` / `UdpReceiveResult` | 异步非阻塞 UDP socket（首次 Send 自动 bind）/ `async Receive()` 结果 `{ Buffer, RemoteHost, RemotePort }` |
| `src/IPAddress.z42` / `src/IPEndPoint.z42` | `IPAddress` / `IPEndPoint` | v4 / v6 地址与端点值类型（`Parse` / `ToString`） |
| `src/Dns.z42` | `static class Dns` | 基于弹性阻塞池的异步 DNS 解析 |
| `src/TlsClient.z42` | `TlsClient` / `TlsStream` | 异步 TLS 客户端与流（`TlsSocketNative` 经 `Task.RunBlocking` 卸载） |
| `src/SocketError.z42` | `enum SocketError` | `SocketException.SocketErrorCode` 的取值（.NET 同名枚举，Winsock 码） |
| `src/Exceptions/` | 异常 | `NetException` → `SocketException`（`SocketErrorCode` / `ErrorCode`）；`SocketClosedException : ObjectDisposedException`；`NetUnsupportedException : PlatformNotSupportedException`（wasm32） |
| `src/Security/AuthenticationException.z42` | 异常 | `Std.Security.Authentication.AuthenticationException`：TLS 握手 / 证书失败 |
| `src/Http/HttpClient.z42` | `HttpClient` | 异步 Get / Post / PostString / Send / SendStreaming；多连接 keep-alive 池、超时、重定向、cookie jar、自动解压；http 与 https |
| `src/Http/HttpRequest.z42` / `HttpResponse.z42` / `HttpHeaders.z42` | 请求 / 响应 / 大小写不敏感 header | builder 风格请求；`IsSuccess()` / `BodyAsString()` |
| `src/Http/HttpMethod.z42` / `HttpStatusCode.z42` / `HttpUrl.z42` | 常量 / URL 解析 | method 与常见状态码常量；scheme / host / port / path / query 解析 |
| `src/Http/Cookie.z42` / `CookieJar.z42` | `Cookie` / `CookieJar` | RFC 6265 子集的 cookie 记录、存储与匹配 |
| `src/Http/HttpServer.z42` / `HttpServerContext.z42` | `HttpServer` / `HttpServerContext` | 基于 `Task.Scope` + `Semaphore` 的异步并发 HTTP/1.1 服务端（`async HandleNext` / `Serve`）与异步 per-request 上下文 |
| `src/Http/_HttpRedirect.z42` / `_HttpRequestParser.z42` / `_HttpBodyStream.z42` | internal | 客户端单跳请求构造；异步服务端请求解析；异步流式 body 的 framing 感知 Stream |
| `src/Http/HttpException.z42` / `HttpProtocolException.z42` | 异常 | HTTP 基类异常 / wire format 违规 |
| `src/WebSockets/WebSocketClient.z42` / `WebSocketServer.z42` / `WebSocketConnection.z42` | RFC 6455 异步客户端 / 服务端 / 连接句柄 | `async Connect`（`ws://` 与 `wss://`）· `Accept` · `Upgrade`（可校验 Origin） / `SendText` / `SendBinary` / `SendPing` / `Receive` / `Close` |
| `src/WebSockets/WebSocketMessage.z42` / `WebSocketMessageType.z42` / `WebSocketState.z42` | 消息 / opcode 常量 / 状态常量 | `IsText` / `IsBinary` / `IsClose` / `AsString` 等 |
| `src/WebSockets/_FrameCodec.z42` | internal | 异步 RFC 6455 §5 帧编解码（支持服务端解掩码客户端帧） |
| `src/WebSockets/WebSocketException.z42` / `WebSocketProtocolException.z42` | 异常 | WS 基类异常 / 协议违规 |

## 如何测试验证

```bash
xtask test stdlib z42.net    # 本库全部 [Test]（本机 loopback，无外网依赖）
```

## 关联文档

- 用法与规则（参考手册）：[z42.net](../../../docs/reference/src/stdlib/net.md)
- 设计 / 机制（实现内幕）：[标准库三层架构](../../../docs/internals/src/stdlib/architecture.md) · [包划分与 interop 归属](../../../docs/internals/src/stdlib/organization.md)

## 依赖关系

- `z42.core`：基础类型 / 异常基类与 `*Native` 非阻塞 / 反应器原语
- `z42.io`：`Std.IO.Stream`（`NetworkStream` / `TlsStream` 继承）与 `BufferedStream`（WebSocket 缓冲握手与帧读写）
- `z42.encoding` / `z42.random` / `z42.crypto`：WebSocket 握手（Base64 key、frame mask、Sha1 accept 校验）
- `z42.core`：含 `Std.Threading`（`Cancellation`、`Task.Scope`、`Task.RunBlocking`、`Semaphore`、`Mutex<T>`）
- `z42.compression`：`HttpClient` 自动解压（Gzip / Brotli）

native 后端：TCP / UDP / DNS op 走 z42.core 的 `TcpSocketNative` / `UdpSocketNative` /
`DnsNative.Resolve`（`__tcp_*` / `__udp_*` / `__dns_lookup`，VM 侧实现在 `src/runtime/src/corelib/net/mod.rs` 与 `src/runtime/src/exec/io_reactor.rs`）；
TLS 客户端走 `TlsSocketNative`（`[Native(lib = "z42_crypto", entry = "__tls_*")]`，由独立原生模块 `src/runtime/crates/z42-crypto/` 提供）。
`NetworkStream` 把 `SocketException` 包成 `IOException`（`InnerException` 是原异常），同 .NET；`TlsStream` 的读写失败由原生模块直接抛 `IOException`。
