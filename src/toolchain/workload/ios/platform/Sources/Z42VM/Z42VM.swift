import Foundation
import Z42VMC

/// Single-instance z42 VM for iOS / macOS hosts. Mirror of the Tier 2
/// `z42_host::Host` Rust API. Construct with an optional
/// `FileResolver`; `deinit` runs `z42_host_shutdown` automatically.
///
/// Spec: 变更 add-platform-ios/
///       docs/design/runtime/embedding.md §6.2 (Tier 3 iOS)
///
/// **Thread safety**: v0.1 the runtime is a process singleton and
/// callers must serialise their own calls. UI hosts dispatch `invoke`
/// off the main thread (e.g. `DispatchQueue.global().async`) and route
/// stdout back via the handler.
public final class Z42VM {
    public enum ExecMode {
        case interp, jit, aot, aotJit, aotInterp
        var native: Z42ExecMode {
            switch self {
            case .interp: return Z42_EXEC_MODE_INTERP
            case .jit: return Z42_EXEC_MODE_JIT
            case .aot: return Z42_EXEC_MODE_AOT
            case .aotJit: return Z42_EXEC_MODE_AOT_JIT
            case .aotInterp: return Z42_EXEC_MODE_AOT_INTERP
            }
        }
    }

    static func registerLinkedComponents() throws {
        guard z42_component_register_static(Z42_COMPONENT_ID_INTERP, z42_interp_init) == Z42_COMPONENT_STATUS_OK else {
            throw Self.lastError(prefix: "register interp component")
        }
        #if !os(iOS) || targetEnvironment(simulator)
        guard z42_component_register_static(Z42_COMPONENT_ID_JIT, z42_jit_init) == Z42_COMPONENT_STATUS_OK else {
            throw Self.lastError(prefix: "register jit component")
        }
        #endif
        guard z42_component_register_static(Z42_COMPONENT_ID_AOT, z42_aot_init) == Z42_COMPONENT_STATUS_OK else {
            throw Self.lastError(prefix: "register aot component")
        }
        #if !Z42_NO_COMPRESSION
        let status = "z42_compression".withCString {
            z42_native_register_static($0, z42_compression_module)
        }
        guard status == Z42_NATIVE_STATUS_OK else {
            throw Z42VMError.internal("register compression provider failed: \(status)")
        }
        #endif
        #if !Z42_NO_CRYPTO
        let cryptoStatus = "z42_crypto".withCString {
            z42_native_register_static($0, z42_crypto_module)
        }
        guard cryptoStatus == Z42_NATIVE_STATUS_OK else {
            throw Z42VMError.internal("register crypto provider failed: \(cryptoStatus)")
        }
        #endif
    }

    /// User-supplied stdout sink. Called once per `Console.WriteLine`
    /// (or `Print`) with raw UTF-8 bytes.
    public var stdoutHandler: ((Data) -> Void)?
    public var stderrHandler: ((Data) -> Void)?

    /// Strong reference to the resolver so the C trampoline's
    /// `user_data` pointer stays valid for the VM's lifetime.
    private let resolverBox: ResolverBox?
    private var handle: OpaquePointer?

    /// Construct a new VM.
    ///
    /// - Parameters:
    ///   - fileResolver: handles `Console.WriteLine`-class dependency
    ///     loading. Default reads from `Bundle.main/stdlib/`.
    ///   - stdoutHandler / stderrHandler: optional output sinks. If
    ///     `nil`, output goes to the process stdout / stderr.
    public init(
        fileResolver: FileResolver = BundleZpkgResolver(),
        stdoutHandler: ((Data) -> Void)? = nil,
        stderrHandler: ((Data) -> Void)? = nil,
        execMode: ExecMode = .interp
    ) throws {
        self.stdoutHandler = stdoutHandler
        self.stderrHandler = stderrHandler
        self.resolverBox = ResolverBox(resolver: fileResolver)

        var cfg = Z42HostConfig()
        cfg.abi_version = UInt32(Z42_HOST_ABI_VERSION)
        cfg.struct_size = UInt32(MemoryLayout<Z42HostConfig>.stride)
        cfg.exec_mode = execMode.native
        cfg.file_resolver = fileResolverTrampoline
        cfg.file_resolver_user_data = UnsafeMutableRawPointer(
            Unmanaged.passUnretained(resolverBox!).toOpaque()
        )

        try Self.registerLinkedComponents()
        var raw: OpaquePointer? = nil
        let status = z42_host_initialize(&cfg, &raw)
        guard status == Z42_HOST_OK, let h = raw else {
            throw Self.lastError(prefix: "z42_host_initialize")
        }
        self.handle = h

        // Sinks installed AFTER initialize succeeds so user_data per
        // sink stays distinct from the resolver's. v0.1 wires stdout
        // only; stderr left for the unset path.
        if stdoutHandler != nil {
            let stdoutBox = SinkBox { [weak self] data in
                self?.stdoutHandler?(data)
            }
            _ = z42_host_set_stdout_sink(
                h,
                sinkTrampoline,
                UnsafeMutableRawPointer(
                    Unmanaged.passRetained(stdoutBox).toOpaque()
                )
            )
            self.stdoutBox = stdoutBox
        }
        if stderrHandler != nil {
            let stderrBox = SinkBox { [weak self] data in
                self?.stderrHandler?(data)
            }
            _ = z42_host_set_stderr_sink(
                h,
                sinkTrampoline,
                UnsafeMutableRawPointer(
                    Unmanaged.passRetained(stderrBox).toOpaque()
                )
            )
            self.stderrBox = stderrBox
        }
    }

    deinit {
        if let h = handle {
            _ = z42_host_shutdown(h)
        }
        // Release retained sink boxes (passRetained above).
        if let b = stdoutBox {
            Unmanaged.passUnretained(b).release()
        }
        if let b = stderrBox {
            Unmanaged.passUnretained(b).release()
        }
    }

    // ── load_zbc / resolve_entry / invoke ─────────────────────────────

    /// Run a packed application whose bytes are supplied by this VM's resolver.
    public func runApp(_ fileName: String, entry: String? = nil, args: [String] = []) throws {
        guard let h = handle else { throw Z42VMError.notInit("VM already disposed") }
        guard !fileName.contains("\0"), entry?.contains("\0") != true,
              !args.contains(where: { $0.contains("\0") }) else {
            throw Z42VMError.badConfig("application names and arguments must not contain NUL")
        }
        let owned = args.map { strdup($0) }
        defer { for item in owned { free(item) } }
        guard !owned.contains(where: { $0 == nil }) else {
            throw Z42VMError.internal("cannot allocate application arguments")
        }
        let argv = owned.map { $0.map { UnsafePointer($0) } }
        let status = argv.withUnsafeBufferPointer { buffer in
            fileName.withCString { name in
                if let entry {
                    return entry.withCString { z42_host_run_app(h, name, $0, buffer.count, buffer.baseAddress) }
                }
                return z42_host_run_app(h, name, nil, buffer.count, buffer.baseAddress)
            }
        }
        guard status == Z42_HOST_OK else { throw Self.lastError(prefix: "z42_host_run_app") }
    }

    public func loadZbc(_ bytes: Data) throws -> Z42VMModule {
        try loadBytes(bytes)
    }

    public func loadBytes(_ bytes: Data, fileName: String? = nil) throws -> Z42VMModule {
        guard let h = handle else {
            throw Z42VMError.notInit("Z42VM.loadBytes: VM already disposed")
        }
        var mod: OpaquePointer? = nil
        let status = bytes.withUnsafeBytes { rawBuf -> Int32 in
            let ptr = rawBuf.baseAddress?.assumingMemoryBound(to: UInt8.self)
            if let fileName = fileName {
                return fileName.withCString {
                    Int32(z42_host_load_bytes(h, $0, ptr, bytes.count, &mod).rawValue)
                }
            }
            return Int32(z42_host_load_bytes(h, nil, ptr, bytes.count, &mod).rawValue)
        }
        guard Int(status) == Int(Z42_HOST_OK.rawValue), let m = mod else {
            throw Self.lastError(prefix: "z42_host_load_bytes")
        }
        return Z42VMModule(handle: m)
    }

    public func resolveEntry(_ module: Z42VMModule, fqn: String) throws -> Z42VMEntry {
        guard let h = handle else {
            throw Z42VMError.notInit("Z42VM.resolveEntry: VM already disposed")
        }
        var entry: OpaquePointer? = nil
        let status = fqn.withCString { cstr in
            z42_host_resolve_entry(h, module.handle, cstr, &entry)
        }
        guard status == Z42_HOST_OK, let e = entry else {
            throw Self.lastError(prefix: "z42_host_resolve_entry")
        }
        return Z42VMEntry(handle: e)
    }

    @discardableResult
    public func invoke(_ entry: Z42VMEntry, args: [Z42VMValue] = []) throws -> Z42VMValue {
        var raw = args.map { $0.toRaw() }
        var result = Z42Value(tag: 0, reserved: 0, payload: 0)
        let status = raw.withUnsafeMutableBufferPointer { buf -> Z42HostStatus in
            z42_host_invoke(entry.handle, buf.baseAddress, buf.count, &result)
        }
        guard status == Z42_HOST_OK else {
            throw Self.lastError(prefix: "z42_host_invoke")
        }
        return Z42VMValue.fromRaw(result)
    }

    // ── Internals ─────────────────────────────────────────────────────

    private var stdoutBox: SinkBox?
    private var stderrBox: SinkBox?

    private static func lastError(prefix: String) -> Z42VMError {
        let err = z42_host_last_error(nil)
        let message: String = {
            if let cstr = err.message {
                return String(cString: cstr)
            }
            return prefix
        }()
        return Z42VMError.from(status: Int32(err.code), message: message)
    }
}

/// Wraps a `FileResolver` for the C trampoline. Kept alive by the
/// `Z42VM` instance.
final class ResolverBox {
    let resolver: FileResolver

    init(resolver: FileResolver) {
        self.resolver = resolver
    }
}

/// Wraps the per-sink Swift closure for the C trampoline.
final class SinkBox {
    let invoke: (Data) -> Void
    init(_ invoke: @escaping (Data) -> Void) {
        self.invoke = invoke
    }
}

func fileResolverTrampoline(
    request: UnsafePointer<Z42FileRequest>?,
    writer: OpaquePointer?,
    userData: UnsafeMutableRawPointer?
) -> Int32 {
    guard let request = request?.pointee, let name = request.file_name,
          let writer = writer, let userData = userData else { return -1 }
    let box = Unmanaged<ResolverBox>.fromOpaque(userData).takeUnretainedValue()
    do {
        guard let data = try box.resolver.resolve(fileName: String(cString: name), kind: request.kind) else {
            return 0
        }
        return data.withUnsafeBytes { buffer in
            let bytes = buffer.bindMemory(to: UInt8.self)
            return z42_host_file_write(writer, bytes.baseAddress, bytes.count) == Z42_HOST_OK ? 1 : -1
        }
    } catch {
        return -1
    }
}

/// Trampoline matching the C `Z42WriteSinkFn` signature.
func sinkTrampoline(
    bytes: UnsafePointer<CChar>?,
    length: Int,
    userData: UnsafeMutableRawPointer?
) {
    guard let b = bytes, let ud = userData else { return }
    let box = Unmanaged<SinkBox>.fromOpaque(ud).takeUnretainedValue()
    let data = Data(bytes: b, count: length)
    box.invoke(data)
}
