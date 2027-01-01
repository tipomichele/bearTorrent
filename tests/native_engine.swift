import Foundation

@main
struct NativeEngineTest {
    @MainActor static func waitForSeed(_ engine: Engine) async throws -> Transfer {
        for _ in 0..<300 {
            guard let transfer = try await engine.transfers().first else { throw EngineError("missing transfer") }
            if let error = transfer.stats.error { throw EngineError(error) }
            if transfer.stats.finished {
                precondition(transfer.stats.progressBytes == 40_000 && transfer.stats.totalBytes == 40_000)
                return transfer
            }
            try await Task.sleep(for: .milliseconds(30))
        }
        throw EngineError("seed timed out")
    }

    @MainActor static func main() async throws {
        let root = URL(fileURLWithPath: CommandLine.arguments[1])
        let engine = Engine(directory: root.appendingPathComponent("session"))
        try await engine.start()
        defer { engine.stop() }
        let folder = root.appendingPathComponent("output")
        switch CommandLine.arguments[2] {
        case "cancel":
            let (data, contents) = try await engine.preview(file: root.appendingPathComponent("test.torrent"))
            try await engine.add(data: data, folder: folder, onlyFiles: [1])
            let marker = root.appendingPathComponent("stalled").path
            for _ in 0..<100 {
                if FileManager.default.fileExists(atPath: marker) { break }
                try await Task.sleep(for: .milliseconds(20))
            }
            precondition(FileManager.default.fileExists(atPath: marker))
            let start = ContinuousClock.now
            try await engine.perform(.pause, on: contents.infoHash)
            precondition(start.duration(to: .now) < .seconds(1))
            let transfers = try await engine.transfers()
            precondition(transfers.first?.stats.state == "paused")
            precondition(transfers.first?.stats.progressBytes == 0)
        case "add":
            let (data, contents) = try await engine.preview(file: root.appendingPathComponent("test.torrent"))
            precondition(contents.files.count == 2)
            try await engine.add(data: data, folder: folder, onlyFiles: [1])
            try await engine.setLimit(64, for: contents.infoHash)
            _ = try await waitForSeed(engine)
        case "restore":
            let transfer = try await waitForSeed(engine)
            precondition(transfer.stats.uploadLimitBps == 65536 && transfer.outputFolder == folder.path)
            let contents = try await engine.contents(of: transfer.infoHash)
            precondition(!contents.files[0].included && contents.files[1].included)
            for _ in 0..<200 {
                if FileManager.default.fileExists(atPath: root.appendingPathComponent("done").path) { break }
                try await Task.sleep(for: .milliseconds(30))
            }
            try await engine.perform(.pause, on: transfer.infoHash)
        case "paused":
            let transfers = try await engine.transfers()
            precondition(transfers.count == 1 && transfers[0].stats.state == "paused")
            precondition(transfers[0].stats.progressBytes == 40_000)
            let hash = transfers[0].infoHash
            try await engine.perform(.resume, on: hash)
            _ = try await waitForSeed(engine)
            try await engine.perform(.removeKeepingFiles, on: hash)
        case "removed":
            let transfers = try await engine.transfers()
            precondition(transfers.isEmpty)
        default: fatalError("invalid mode")
        }
    }
}
