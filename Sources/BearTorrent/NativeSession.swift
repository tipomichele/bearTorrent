#if BEAR_NATIVE
import Foundation

// One atomic record per torrent. A failed write leaves the previous selection
// and pause state intact. Payloads stay in the user's download folder.
struct NativeSession {
    struct Record: Codable {
        let data: Data
        let folder: URL
        var selected: [Int]
        var paused: Bool
        var limit: Int
        var verified: Int64? = nil
    }

    let directory: URL

    private func file(_ hash: String) -> URL {
        directory.appendingPathComponent(hash + ".json")
    }

    func save(_ record: Record, hash: String) throws {
        let data = try JSONEncoder().encode(record)
        try data.write(to: file(hash), options: [.atomic])
    }

    func remove(_ hash: String) throws {
        try FileManager.default.removeItem(at: file(hash))
    }

    func load() throws -> [(String, Record)] {
        let manager = FileManager.default
        try manager.createDirectory(at: directory, withIntermediateDirectories: true,
                                    attributes: [.posixPermissions: 0o700])
        let files = try manager.contentsOfDirectory(at: directory, includingPropertiesForKeys: [.fileSizeKey])
        return files.sorted { $0.lastPathComponent < $1.lastPathComponent }.compactMap { url in
            guard url.pathExtension == "json",
                  let size = try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize,
                  size <= 16 * 1024 * 1024,
                  let bytes = try? Data(contentsOf: url),
                  let record = try? JSONDecoder().decode(Record.self, from: bytes),
                  record.folder.isFileURL, (0...4_194_303).contains(record.limit) else { return nil }
            return (url.deletingPathExtension().lastPathComponent, record)
        }
    }
}
#endif
