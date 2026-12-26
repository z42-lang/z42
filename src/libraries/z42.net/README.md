# z42.net — 网络库

## 职责

异步非阻塞的网络栈：基于跨平台 PAL `IoReactor` 的非阻塞 TCP / UDP、基于纯内存 sans-I/O `rustls` 状态机 + `IoReactor` 的全双工异步 TLS 客户端与服务端（`TlsClient` / `TlsStream` / `TlsListener`）、异步 DNS 解析（IP 字面量零阻塞直返，域名卸载到弹性阻塞池）、异步 HTTP/1.1 + HTTPS 客户端（线程安全统一 keep-alive 连接池、流式上传与流式下载、自定义根证书、Digest/Basic/Bearer 认证、重定向、自动解压与线程安全 `CookieJar`）与结构化并发服务端（`Task.Scope` + `Semaphore`、HTTP/1.1 keep-alive、HTTPS `BindTls`、请求头/体限流、流式收发、WebSocket 升级与优雅关停 `Shutdown`）、全双工异步 WebSocket 客户端与服务端（`ws://` 与 `wss://`）。
全部 I/O 入口均为无染色非阻塞方法，自动响应 `Cancellation`，在顶层或并发任务内均可直接调用。

## 功能索引
公开 API 的完整签名见 [reference 包页](https://z42-lang.github.io/z42/reference/stdlib/net.html)（由源码 doc 注释生成）。

## 核心文件

| 文件 | 类型 | 职责 |
|------|------|------|
| `src/TcpClient.z42` | `TcpClient` | 异步非阻塞 TCP 客户端（多地址 DNS 回退连接、`LocalEndPoint` / `RemoteEndPoint`、读写与连接超时） |
| `src/TcpListener.z42` | `TcpListener` | 异步非阻塞 TCP 服务端（`Create` / `Bind` / `Start` / `AcceptTcpClient` / `Stop`） |
| `src/NetworkStream.z42` | `NetworkStream` | `Std.IO.Stream` 子类，基于 `IoReactor` 的异步非阻塞字节读写 |
| `src/UdpClient.z42` / `src/UdpReceiveResult.z42` | `UdpClient` / `UdpReceiveResult` | 异步非阻塞 UDP socket（按地址族线程安全自动绑定、并发安全 `ReceiveInto(..., ref host, ref port)`） |
| `src/IPAddress.z42` / `src/IPEndPoint.z42` | `IPAddress` / `IPEndPoint` | IPv4 / IPv6 地址与端点值类型（`Parse` / `TryParse` / `ToString`） |
| `src/Dns.z42` | `static class Dns` | 异步 DNS 解析（IP 字面量直接解析，域名走弹性阻塞池） |
| `src/TlsClient.z42` | `TlsClient` / `TlsStream` | 基于 sans-I/O `rustls` + `IoReactor` 的全双工异步 TLS 客户端与流（内置 Mozilla 根集 + 自定义 PEM/DER 根证书） |
| `src/TlsListener.z42` | `TlsListener` | 基于 sans-I/O `rustls` + `IoReactor` 的异步非阻塞服务端 TLS 监听器 |
| `src/SocketError.z42` | `enum SocketError` | `SocketException.SocketErrorCode` 的取值（.NET 同名枚举，Winsock 码） |
| `src/Exceptions/` | 异常 | `NetException` → `SocketException`；`SocketClosedException : ObjectDisposedException`；`NetUnsupportedException : PlatformNotSupportedException`（wasm32） |
| `src/Security/AuthenticationException.z42` | 异常 | `Std.Security.Authentication.AuthenticationException`：TLS 握手 / 证书校验失败 |
| `src/Http/HttpClient.z42` | `HttpClient` | 异步 `Get` / `Post` / `PostString` / `Send` / `SendStreaming`；统一 HTTP + HTTPS keep-alive 池、流式上传、自定义根证书、超时、重定向、cookie jar、自动解压 |
| `src/Http/HttpRequest.z42` / `HttpResponse.z42` / `HttpHeaders.z42` | 请求 / 响应 / 大小写不敏感 header | 请求体支持 `SetBody`、`SetBodyStream` 和 `SetMultipartForm`。响应支持 `IsSuccess()` / `BodyAsString()` |
| `src/Http/MultipartFormData.z42` / `_MultipartStream.z42` | `MultipartFormData` | 按顺序上传重复字段与文件，按需读取文件流。可定位时定长并支持 307 和 308 重放，否则分块上传 |
| `src/Http/MultipartReader.z42` / `_MultipartHeaders.z42` / `_MultipartInput.z42` | `MultipartReader` / `MultipartSection` | 通过 `HttpServerContext.OpenMultipartForm` 或正文流逐段接收字段与文件，限制段头字节数、段数和单段大小 |
| `src/Http/HttpMethod.z42` / `HttpStatusCode.z42` / `HttpUrl.z42` | 常量 / URL 解析 | method 与常见状态码常量；scheme / host / port / path / query 解析 |
| `src/Http/Cookie.z42` / `CookieJar.z42` | `Cookie` / `CookieJar` | 线程安全 RFC 6265 子集 cookie 记录、存储与匹配 |
| `src/Http/HttpServer.z42` / `HttpServerContext.z42` | `HttpServer` / `HttpServerContext` | 异步并发 HTTP/1.1 + HTTPS 服务端（keep-alive、431/413 限流、流式收发、`AcceptWebSocket` 升级与 `Shutdown` 优雅关停） |
| `src/Http/SseReader.z42` / `SseWriter.z42` | `SseReader` / `SseEvent` / `SseWriter` | 逐条读写服务器发送事件。服务端用 `HttpServerContext.SendEventStream`，客户端用 `SendStreaming` 和 `HttpResponse.OpenEventStream` |
| `src/Http/_HttpChunkWriter.z42` | internal | 上传、流式响应与 SSE 共用的 HTTP 分块写入器 |
| `src/Http/_HttpDigestAuth.z42` / `_HttpResponseParser.z42` / `_HttpRedirect.z42` / `_HttpRequestParser.z42` / `_HttpBodyStream.z42` | internal | Digest 认证、客户端响应解析、重定向单跳构造、服务端请求与流式 body 解析 |
| `src/Http/HttpException.z42` / `HttpProtocolException.z42` / `HttpResponseTooLargeException.z42` | 异常 | HTTP 基类、协议错误与响应正文超限。用 `SetMaxEncodedBodyBytes` 限制解压前的正文，用 `SetMaxDecompressedBodyBytes` 限制 gzip 和 br 自动解压输出。两项默认均不限，流式与未解压响应仅适用前者 |
| `src/WebSockets/WebSocketClient.z42` / `WebSocketServer.z42` / `WebSocketConnection.z42` | RFC 6455 全双工客户端 / 服务端 / 连接句柄 | 读写分离全双工收发、CSPRNG 掩码、分片重组、`ws://` 与 `wss://`（`BindTls`） |
| `src/WebSockets/WebSocketMessage.z42` / `WebSocketMessageType.z42` / `WebSocketState.z42` | 消息 / opcode 常量 / 状态常量 | `IsText` / `IsBinary` / `IsClose` / `AsString` 等 |
| `src/WebSockets/_FrameCodec.z42` | internal | 异步 RFC 6455 §5 帧编解码（支持服务端解掩码客户端帧与 per-message-deflate） |
| `src/WebSockets/WebSocketException.z42` / `WebSocketProtocolException.z42` | 异常 | WS 基类异常 / 协议违规 |

## HTTP 客户端响应限制

每次请求和重定向都使用独立的响应限额。以下三项同时适用于 `Send` 和 `SendStreaming`，默认 -1 表示不限，恰好达到上限仍可通过。

| 设置 | 计数范围 |
|---|---|
| `SetMaxResponseHeaderBytes` | 状态行、头字段、尾部字段和各段结束空行的原始字节总数，含实际行尾 |
| `SetMaxResponseLineBytes` | 上述每一行以及分块大小行（含扩展）的字节数，含行尾 |
| `SetMaxResponseHeaderCount` | 头字段和尾部字段累计出现次数，重复字段逐条计算 |

数据块及其后的 CRLF 不计入上述限额。超限抛 `HttpResponseTooLargeException`。`SendStreaming` 返回后仍使用原配置，在读取分块或尾部时超限会关闭流。若还需限制正文，请分别配置传输字节和自动解压输出上限。

## 如何测试验证

```bash
xtask test stdlib z42.net    # 本库全部 [Test]（本机 loopback，无外网依赖）
xtask bench stdlib z42.net   # 本库异步 TCP / UDP / TLS / HTTPS 与 multipart 表单编码、重放微基准
```

## 关联文档

- 用法与规则（参考手册）：[z42.net](https://z42-lang.github.io/z42/reference/stdlib/net.html)
- 设计 / 机制（实现内幕）：[标准库三层架构](../../../docs/internals/src/stdlib/architecture.md) · [包划分与 interop 归属](../../../docs/internals/src/stdlib/organization.md)

## 依赖关系

- `z42.core`：基础类型、异常基类、`Std.Threading`（`Cancellation`、`Task.Scope`、`Task.Blocking`、`Semaphore`、`Mutex<T>`）与 `*Native` 非阻塞原语
- `z42.io`：`Std.IO.Stream`（`NetworkStream` / `TlsStream` 继承）、`MemoryStream` 与 `BufferedStream`
- `z42.encoding` / `z42.crypto`：WebSocket 与 Digest 认证（Base64、`SecureRandom` CSPRNG、SHA-1 / SHA-256 / MD5）
- `z42.compression`：`HttpClient` 自动解压（Gzip / Brotli）与 WebSocket `per-message-deflate`
- `z42.uri`：解析 HTTP URL 和相对重定向，片段不进入请求行

native 后端：TCP / UDP / DNS op 走 `z42.core` 的 `TcpSocketNative` / `UdpSocketNative` / `DnsNative.Resolve`（`__tcp_*` / `__udp_*` / `__dns_lookup`，VM 侧实现在 `src/runtime/src/corelib/net/mod.rs` 与 `src/runtime/src/tasks/io_reactor.rs`）；
TLS 编解码走 `TlsSocketNative.Codec*`（`[Native(lib = "z42_crypto", entry = "__tls_codec_*")]`，由独立原生模块 `src/runtime/crates/z42-crypto/` 提供纯内存 sans-I/O `rustls` 状态机，底层 socket I/O 复用 `NetworkStream` + `IoReactor`）。
