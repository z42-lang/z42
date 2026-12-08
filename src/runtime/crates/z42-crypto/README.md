# z42-crypto

## 职责

crate 类型：Tier 3 独立原生模块（对标 .NET `System.Security.Cryptography.Native`）。统一承载 TLS、X.509 证书校验及后续原生密码学后端（默认基于 `rustls` + `ring` + `webpki-roots`，未来可按平台切换 OS 原生 TLS / OpenSSL 而不影响 Core），通过通用 C ABI（`z42_native.h`）接入 VM，严禁依赖 `z42` Core、host 或具体执行引擎。

## 功能索引

- `src/registration.rs`：从同一份签名表生成声明与实现描述符，导出单一自注册 C 入口 `z42_crypto_module`。
- `src/tls.rs`：每 VM 隔离的 TLS 连接句柄表（`TlsState`）、`rustls::ClientConfig` 根证书初始化以及阻塞式连接/读写/关闭/超时实现。
- `src/error.rs`：跨平台 OS errno ↔ Winsock `SocketError` 码映射与 `.NET SslStream` 对齐的异常文案。

## 基础用法

`backend` feature 默认开启，启用完整的 `rustls` + `ring` + `webpki-roots` 实现；关闭时仅保留接口声明描述符。脚本侧通过 `[Native(lib = "z42_crypto", entry = "__tls_*")]` 调用；静态宿主通过 `z42_native_register_static("z42_crypto", z42_crypto_module)` 登记入口，动态宿主在首次调用时按统一命名 `z42_crypto_module` 懒加载 `libz42_crypto.{so,dylib,dll}`。

## 如何测试验证

在 `src/runtime` 运行：

```bash
cargo test --locked -p z42-crypto
cargo test --locked -p z42-crypto --no-default-features
```

## 关联文档

[原生模块机制](../../../../docs/internals/src/runtime/native-extensions.md) · [运行时模块边界](../../../../docs/internals/src/runtime/module-boundaries.md)
