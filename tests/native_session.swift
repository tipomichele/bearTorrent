import Foundation

@main
struct SessionTest {
    static func main() throws {
        let manager = FileManager.default
        let root = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? manager.removeItem(at: root) }
        let session = NativeSession(directory: root)
        let hash = String(repeating: "a", count: 40)
        let legacy = String(repeating: "b", count: 40)
        let primary = root.appendingPathComponent(hash + ".json")
        let backup = root.appendingPathComponent(hash + ".backup")
        var record = NativeSession.Record(data: Data([1, 2, 3]), folder: root,
                                          selected: [1, 3], paused: false, limit: 0)
        let initial = try session.load()
        precondition(initial.isEmpty)
        try session.save(record, hash: hash)
        record.paused = true
        record.verified = 120
        record.limit = 64
        try session.save(record, hash: hash)
        let saved = try session.load()
        precondition(saved.count == 1 && saved[0].1.paused && saved[0].1.limit == 64)
        let valid = try Data(contentsOf: primary)

        // Corruption may still leave syntactically valid JSON.
        var changed = try JSONSerialization.jsonObject(with: valid) as! [String: Any]
        changed["limit"] = 99
        try JSONSerialization.data(withJSONObject: changed).write(to: primary)
        let recovered = try session.load()
        precondition(recovered.count == 1 && recovered[0].1.limit == 64)
        try Data("{".utf8).write(to: primary)
        let truncated = try session.load()
        precondition(truncated.count == 1 && truncated[0].1.verified == 120)
        try manager.removeItem(at: primary)
        let missing = try session.load()
        precondition(missing.count == 1 && missing[0].1.selected == [1, 3])
        try session.remove(hash)
        let deleted = try session.load()
        precondition(deleted.isEmpty && !manager.fileExists(atPath: backup.path))

        let original = try JSONEncoder().encode(record)
        let oldPath = root.appendingPathComponent(legacy + ".json")
        try original.write(to: oldPath)
        let old = try session.load()
        precondition(old.count == 1 && old[0].0 == legacy)
        let preserved = try Data(contentsOf: oldPath)
        precondition(original == preserved)
        try Data("{".utf8).write(to: oldPath)
        let migrated = try session.load()
        precondition(migrated.count == 1 && migrated[0].1.paused)

        // Reject malformed selections and never honor path components as hashes.
        record.selected = [2, 2]
        let invalid: Void? = try? session.save(record, hash: hash)
        precondition(invalid == nil)
        record.selected = [1]
        let traversal: Void? = try? session.save(record, hash: "../session")
        precondition(traversal == nil)
        let badPath = root.appendingPathComponent(hash + ".json")
        try manager.createSymbolicLink(at: badPath, withDestinationURL: oldPath)
        let visible = try session.load()
        precondition(visible.count == 1 && visible[0].0 == legacy)
        let rejected = try session.load { _, _ in false }
        precondition(rejected.isEmpty)
        print("Native session recovery, legacy compatibility, deletion and path checks passed.")
    }
}
