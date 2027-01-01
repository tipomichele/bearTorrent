#if BEAR_NATIVE
import CryptoKit
import Foundation

// Each torrent has an atomic primary record and a recovery copy. Payloads
// remain in the user's download directory.
struct NativeSession {
    struct Record: Codable {
        let data: Data
        let folder: URL
        var selected: [Int]
        var paused: Bool
        var limit: Int
        var verified: Int64? = nil
        // Versions through 0.1.2 stored plain JSON without an integrity field.
        var checksum: Data? = nil

        var isValid: Bool {
            guard !data.isEmpty, data.count <= 10 * 1024 * 1024,
                  folder.isFileURL, folder.path.hasPrefix("/"),
                  folder.host == nil || folder.host == "" || folder.host == "localhost",
                  !folder.path.contains("\0"), !folder.pathComponents.contains(".."),
                  (0...4_194_303).contains(limit), (verified ?? 0) >= 0,
                  !selected.isEmpty, selected.count <= 100_000,
                  let first = selected.first, first >= 0,
                  let last = selected.last, last < 100_000 else { return false }
            return zip(selected, selected.dropFirst()).allSatisfy { $0 < $1 }
        }

        func digest(hash: String) throws -> Data {
            let encoder = JSONEncoder()
            encoder.outputFormatting = [.sortedKeys]
            var record = self
            record.checksum = nil
            var digest = SHA256()
            digest.update(data: Data(hash.utf8))
            digest.update(data: try encoder.encode(record))
            return Data(digest.finalize())
        }

        func encoded(hash: String) throws -> Data {
            var record = self
            record.checksum = try digest(hash: hash)
            return try JSONEncoder().encode(record)
        }
    }

    let directory: URL

    private static func validHash(_ hash: String) -> Bool {
        hash.utf8.count == 40 && hash.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }

    private func file(_ hash: String, backup: Bool = false) -> URL {
        directory.appendingPathComponent(hash + (backup ? ".backup" : ".json"))
    }

    private func read(_ url: URL, hash: String) -> Record? {
        guard let values = try? url.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey]),
              values.isRegularFile == true, values.isSymbolicLink != true,
              let size = values.fileSize, size <= 16 * 1024 * 1024,
              let data = try? Data(contentsOf: url),
              let record = try? JSONDecoder().decode(Record.self, from: data),
              record.isValid else { return nil }
        if let checksum = record.checksum, (try? record.digest(hash: hash)) != checksum { return nil }
        return record
    }

    func save(_ record: Record, hash: String) throws {
        guard Self.validHash(hash), record.isValid else { throw CocoaError(.fileWriteInvalidFileName) }
        let data = try record.encoded(hash: hash)
        let primary = file(hash)
        let backup = file(hash, backup: true)
        // The primary is authoritative. A failed replacement must leave the
        // old primary readable even if the backup has already been written.
        try data.write(to: backup, options: [.atomic])
        try data.write(to: primary, options: [.atomic])
    }

    func remove(_ hash: String) throws {
        guard Self.validHash(hash) else { throw CocoaError(.fileWriteInvalidFileName) }
        // Remove the recovery copy first so an interrupted removal cannot
        // resurrect a torrent after its primary record has been deleted.
        for url in [file(hash, backup: true), file(hash)] {
            // Never recursively remove a directory masquerading as a record.
            if unlink(url.path) != 0, errno != ENOENT {
                throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
            }
        }
    }

    func load(validate: (String, Record) -> Bool = { _, _ in true }) throws -> [(String, Record)] {
        let manager = FileManager.default
        try manager.createDirectory(at: directory, withIntermediateDirectories: true,
                                    attributes: [.posixPermissions: 0o700])
        let files = try manager.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil)
        let hashes = Set(files.compactMap { url -> String? in
            guard ["json", "backup"].contains(url.pathExtension) else { return nil }
            let hash = url.deletingPathExtension().lastPathComponent
            return Self.validHash(hash) ? hash : nil
        })
        return hashes.sorted().compactMap { hash in
            let primary = file(hash)
            let backup = file(hash, backup: true)
            if let record = read(primary, hash: hash), validate(hash, record) {
                // Older sessions have no recovery copy. Keep the original JSON
                // intact and create its backup only after it has been validated.
                if !manager.fileExists(atPath: backup.path) {
                    try? record.encoded(hash: hash).write(to: backup, options: [.atomic])
                }
                return (hash, record)
            }
            guard let record = read(backup, hash: hash), validate(hash, record) else { return nil }
            return (hash, record)
        }
    }
}
#endif
