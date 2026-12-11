import CoreGraphics
import Foundation

struct SmokeError: LocalizedError {
    let message: String
    var errorDescription: String? { message }
}

func checkDesktop(at application: URL, version: String) throws {
    guard let bundle = Bundle(url: application),
          let executable = bundle.executableURL,
          bundle.bundleIdentifier == "io.github.linkek.findwiz",
          bundle.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String == version else {
        throw SmokeError(message: "Expected the executable FindWiz \(version) bundle.")
    }

    let child = Process()
    child.executableURL = executable
    child.environment = ProcessInfo.processInfo.environment
    try child.run()
    defer {
        if child.isRunning { child.terminate() }
        child.waitUntilExit()
    }

    let deadline = ProcessInfo.processInfo.systemUptime + 45
    while ProcessInfo.processInfo.systemUptime < deadline {
        guard child.isRunning else {
            throw SmokeError(message: "FindWiz exited before displaying a window (status \(child.terminationStatus)).")
        }
        let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
        for window in windows as? [[String: Any]] ?? [] {
            guard window[kCGWindowOwnerPID as String] as? Int32 == child.processIdentifier,
                  window[kCGWindowLayer as String] as? Int == 0,
                  let bounds = window[kCGWindowBounds as String] as? [String: NSNumber],
                  let width = bounds["Width"], let height = bounds["Height"],
                  width.doubleValue > 0, height.doubleValue > 0 else { continue }
            print("FindWiz \(version) displayed a \(width) × \(height) window.")
            return
        }
        Thread.sleep(forTimeInterval: 0.25)
    }
    throw SmokeError(message: "Timed out waiting for an on-screen FindWiz window.")
}

do {
    try checkDesktop(at: URL(fileURLWithPath: CommandLine.arguments[1]), version: CommandLine.arguments[2])
} catch {
    FileHandle.standardError.write(Data("\(error.localizedDescription)\n".utf8))
    exit(1)
}
