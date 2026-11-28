import Foundation

/// Resolve a staged test agent and its dependencies from the test bundle.
public enum Z42TestHost {
    @discardableResult
    public static func runApp(
        appPath: String,
        entry: String? = nil,
        libsDir: String? = nil,
        args: [String]
    ) -> Int32 {
        let app = URL(fileURLWithPath: appPath)
        var roots = [app.deletingLastPathComponent()]
        if let libsDir { roots.append(URL(fileURLWithPath: libsDir, isDirectory: true)) }
        do {
            let vm = try Z42VM(fileResolver: DirectoryFileResolver(roots))
            try vm.runApp(app.lastPathComponent, entry: entry, args: args)
            return 0
        } catch {
            NSLog("z42 test app: %@", String(describing: error))
            return 1
        }
    }
}
