import Foundation

@main
struct NativeEngineTest {
    @MainActor static func main() async throws {
        let root = URL(fileURLWithPath: CommandLine.arguments[1])
        let engine = Engine()
        try await engine.start()
        defer { engine.stop() }
        let (data, contents) = try await engine.preview(file: root.appendingPathComponent("test.torrent"))
        precondition(contents.files.count == 2)
        let folder = root.appendingPathComponent("output")
        for _ in 0..<2 {
            try await engine.add(data: data, folder: folder, onlyFiles: [1])
            for _ in 0..<300 {
                let transfers = try await engine.transfers()
                let transfer = transfers[0]
                if let error = transfer.stats.error { throw EngineError(error) }
                if transfer.stats.finished {
                    precondition(transfer.stats.progressBytes == 40_000 && transfer.stats.totalBytes == 40_000)
                    break
                }
                try await Task.sleep(for: .milliseconds(30))
            }
            let transfers = try await engine.transfers()
            precondition(transfers.first?.stats.finished == true)
            try await engine.perform(.removeKeepingFiles, on: contents.infoHash)
        }
    }
}
