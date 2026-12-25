// Run from the project root after cargo build --workspace.
// Measure process launch to the first visible, normal-layer window, not first paint.
import Foundation
import CoreGraphics

func visible(_ pid: pid_t) -> Bool {
    guard let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
        as? [[String: Any]] else { return false }
    return windows.contains { window in
        window[kCGWindowOwnerPID as String] as? Int32 == pid &&
        window[kCGWindowLayer as String] as? Int == 0
    }
}

for round in 1...3 {
    for app in ["bc-slint", "bc-iced"] {
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: home, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: home) }
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "target/debug/" + app)
        var env = ProcessInfo.processInfo.environment
        env["BC_HOME"] = home.path
        proc.environment = env
        let start = ProcessInfo.processInfo.systemUptime
        try proc.run()
        var appeared = false
        while proc.isRunning && ProcessInfo.processInfo.systemUptime - start < 10 {
            if visible(proc.processIdentifier) {
                let ms = (ProcessInfo.processInfo.systemUptime - start) * 1000
                print(app, round, Int(ms.rounded()), "ms")
                appeared = true
                break
            }
            Thread.sleep(forTimeInterval: 0.005)
        }
        Thread.sleep(forTimeInterval: 0.4)
        guard appeared && proc.isRunning else {
            if proc.isRunning { proc.terminate() }
            fatalError("No stable window for " + app)
        }
        proc.terminate()
        proc.waitUntilExit()
    }
}
