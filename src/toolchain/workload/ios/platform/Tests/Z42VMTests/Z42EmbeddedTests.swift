// Z42EmbeddedTests.swift — embedded test-host (add-wasm-testhost G6).
//
// Runs the bundled test corpus THROUGH the embedded VM, exactly as desktop /
// wasm do: Z42TestHost.runApp → z42_host_run_app → the shared
// z42 test-agent → a JSON report file. Proves the SAME agent + bundle run on
// iOS with a real filesystem (no VFS): the agent + stdlib + bundle are copied
// into the test bundle under Resources/embedded/ by `xtask test app desktop
// --platform ios`.
//
//   Resources/embedded/app/z42.testagent.zbin
//   Resources/embedded/libs/*.zbin
//   Resources/embedded/bundle/manifest.json + *.zbc

import XCTest
import Foundation
@testable import Z42VM

final class Z42EmbeddedTests: XCTestCase {
    private struct EmbeddedReport: Decodable {
        struct Summary: Decodable {
            let total: Int
            let failed: Int
        }

        struct Result: Decodable {
            let name: String
            let status: String
            let reason: String?
        }

        let summary: Summary
        let results: [Result]
    }

    /// Absolute path of a subdir under the bundled `embedded/` resources.
    private func embeddedDir(_ sub: String) throws -> String {
        guard let base = Bundle.module.resourceURL?
                .appendingPathComponent("embedded/\(sub)"),
              FileManager.default.fileExists(atPath: base.path) else {
            throw Z42VMError.internal("embedded resource missing: embedded/\(sub)")
        }
        return base.path
    }

    func testEmbeddedBundle() throws {
        let app = try embeddedDir("app") + "/z42.testagent.zbin"
        let libs = try embeddedDir("libs")
        let manifest = try embeddedDir("bundle") + "/manifest.json"
        // Report goes to a writable temp file (an app has no useful stdout).
        let outPath = NSTemporaryDirectory() + "z42-report-\(UUID().uuidString).json"

        defer { try? FileManager.default.removeItem(atPath: outPath) }
        let code = Z42TestHost.runApp(
            appPath: app, entry: nil, libsDir: libs,
            args: [manifest, "json", outPath]
        )
        XCTAssertEqual(code, 0, "embedded run exited non-zero (\(code))")

        let data = try Data(contentsOf: URL(fileURLWithPath: outPath))
        // Preserve method-level results even for passing shards and failed assertions.
        let attachment = XCTAttachment(data: data, uniformTypeIdentifier: "public.json")
        attachment.name = "z42-embedded.json"
        attachment.lifetime = .keepAlways
        add(attachment)
        let report = try JSONDecoder().decode(EmbeddedReport.self, from: data)
        XCTAssertGreaterThan(report.summary.total, 0, "embedded report contains no cases")
        // The xcodebuild driver retains only XCTest error lines.
        let failures = report.results.filter { $0.status == "failed" }.map { result in
            let reason = (result.reason ?? "failed").split(whereSeparator: \.isNewline).joined(separator: " ")
            return "\(result.name): \(reason)"
        }.joined(separator: " | ")
        XCTAssertEqual(report.summary.failed, 0, "embedded failures: \(failures)")
    }
}
