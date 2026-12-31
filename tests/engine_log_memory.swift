// Build on macOS with Engine.swift and run the executable without arguments.
// The executable also acts as the helper, so this test needs no network or torrents.
import Darwin
import Foundation

@main
struct EngineLogMemoryTest {
    static func peakResidentBytes() -> Int {
        var usage = rusage()
        precondition(getrusage(RUSAGE_SELF, &usage) == 0)
        return usage.ru_maxrss
    }

    @MainActor static func main() async throws {
        if CommandLine.arguments.contains("--http-api-listen-addr") {
            let directory = URL(fileURLWithPath: CommandLine.arguments.last!)
            let log = FileHandle.standardError
            let block = Data(repeating: 120, count: 8192)
            try log.write(contentsOf: Data("started HTTP API at http://127.0.0.1:12345\n".utf8))
            for _ in 0..<16_384 { try log.write(contentsOf: block) }
            try Data().write(to: directory.appendingPathComponent("done"))
            sleep(30)
            return
        }

        let files = FileManager.default
        let directory = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? files.removeItem(at: directory) }
        let engine = Engine(helper: URL(fileURLWithPath: CommandLine.arguments[0]),
                            stateDirectory: directory)
        let baseline = peakResidentBytes()
        try await engine.start()
        defer { engine.stop() }

        let done = directory.appendingPathComponent("done").path
        let deadline = ContinuousClock.now + .seconds(15)
        while !files.fileExists(atPath: done) {
            guard ContinuousClock.now < deadline else { throw EngineError("Timed out draining helper log") }
            try await Task.sleep(for: .milliseconds(25))
        }
        let growth = peakResidentBytes() - baseline
        precondition(growth < 32 * 1024 * 1024, "Helper log retained \(growth) bytes")
        print("128 MiB of logs drained. Peak RSS grew by \(growth / 1024) KiB.")
    }
}
