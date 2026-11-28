import Foundation
import Z42VMC

/// Supply bytes for a named Z42 program, dependency, or runtimeconfig.
public protocol FileResolver {
    func resolve(fileName: String, kind: UInt32) throws -> Data?
}

/// Search application-owned directories in order.
public struct DirectoryFileResolver: FileResolver {
    public let directories: [URL]

    public init(_ directories: [URL]) {
        self.directories = directories
    }

    public func resolve(fileName: String, kind: UInt32) throws -> Data? {
        guard !fileName.contains("\\"), !fileName.contains(":"), !fileName.contains("\0"),
              !fileName.split(separator: "/", omittingEmptySubsequences: false)
                .contains(where: { $0.isEmpty || $0 == "." || $0 == ".." }) else {
            throw Z42VMError.badConfig("expected a relative file name")
        }
        for directory in directories {
            do {
                return try Data(contentsOf: directory.appendingPathComponent(fileName))
            } catch let error as CocoaError where error.code == .fileReadNoSuchFile || error.code == .fileNoSuchFile {
                continue
            }
        }
        return nil
    }
}

public struct BundleZpkgResolver: FileResolver {
    public let bundle: Bundle
    public let subdirectory: String?
    private let files: DirectoryFileResolver

    public init(bundle: Bundle = .main, subdirectory: String? = "stdlib") {
        self.bundle = bundle
        self.subdirectory = subdirectory
        var roots: [URL] = []
        if let root = bundle.resourceURL {
            roots.append(root)
            if let subdirectory { roots.append(root.appendingPathComponent(subdirectory, isDirectory: true)) }
        }
        self.files = DirectoryFileResolver(roots)
    }

    public func resolve(fileName: String, kind: UInt32) throws -> Data? {
        try files.resolve(fileName: fileName, kind: kind)
    }
}

public final class MapZpkgResolver: FileResolver {
    private let lock = NSLock()
    private var map: [String: Data]

    public init(_ files: [String: Data] = [:]) {
        self.map = files
    }

    public func set(_ name: String, _ bytes: Data) {
        lock.lock()
        defer { lock.unlock() }
        map[name] = bytes
    }

    public func resolve(fileName: String, kind: UInt32) -> Data? {
        lock.lock()
        defer { lock.unlock() }
        return map[fileName]
    }
}
