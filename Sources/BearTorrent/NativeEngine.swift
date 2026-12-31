#if BEAR_NATIVE
import Foundation
import BearEngine

// The opaque pointers stay on a single worker and never cross into SwiftUI.
private final class NativeTorrent {
    let handle: OpaquePointer
    let contents: TorrentContents

    init(data: Data, selection: [Int]? = nil) throws {
        guard let meta = data.withUnsafeBytes({ bear_parse($0.bindMemory(to: UInt8.self).baseAddress, $0.count) }) else {
            throw EngineError("Не удалось прочитать файл .torrent. Поддерживаются раздачи BitTorrent v1.")
        }
        handle = meta
        var length = 0
        let name = bear_name(meta, &length)!
        let title = String(decoding: UnsafeBufferPointer(start: name, count: length), as: UTF8.self)
        let hash = UnsafeBufferPointer(start: bear_info_hash(meta), count: 20)
        let selected = selection.map(Set.init)
        let files = (0..<bear_file_count(meta)).map { index in
            var file = BearFile()
            precondition(bear_file(meta, index, &file) == BEAR_OK)
            let path = String(decoding: UnsafeBufferPointer(start: file.path, count: file.path_len), as: UTF8.self)
            return TorrentContents.File(name: path, length: Int64(file.length),
                                        included: !file.padding && (selected?.contains(index) ?? true),
                                        attributes: .init(padding: file.padding))
        }
        contents = TorrentContents(infoHash: hash.map { String(format: "%02x", $0) }.joined(),
                                    name: title, files: files)
    }

    deinit { bear_meta_free(handle) }

    func peers(id: [UInt8]) async throws -> [String] {
        let session = URLSession(configuration: .ephemeral)
        defer { session.invalidateAndCancel() }
        for index in 0..<bear_tracker_count(handle) {
            try Task.checkCancellation()
            guard let raw = bear_announce(handle, index, id) else { continue }
            defer { bear_url_free(raw) }
            guard let url = URL(string: String(cString: raw)) else { continue }
            let request = URLRequest(url: url, timeoutInterval: 10)
            guard let (data, response) = try? await session.data(for: request),
                  (response as? HTTPURLResponse)?.statusCode == 200 else { continue }
            var addresses = [BearAddress](repeating: BearAddress(), count: 40)
            let capacity = addresses.count
            let count = data.withUnsafeBytes {
                bear_peers($0.bindMemory(to: UInt8.self).baseAddress, $0.count, &addresses, capacity)
            }
            if count > 0 {
                return addresses.prefix(count).map { address in
                    withUnsafeBytes(of: address.text) { String(decoding: $0.prefix { $0 != 0 }, as: UTF8.self) }
                }
            }
        }
        throw EngineError("Не удалось найти пиры. Проверьте адрес трекера HTTP или HTTPS.")
    }

    func download(folder: URL, progress: @escaping @Sendable (BearProgress) async -> Void) async throws {
        let indices = contents.selectable.filter { contents.files[$0].included }
        guard let task = bear_open(handle, folder.path, indices, indices.count) else {
            throw EngineError("Не удалось открыть файлы. Проверьте папку загрузки и права доступа.")
        }
        defer { bear_download_free(task) }
        let id = Array("-BR0100-".utf8) + Array(UUID().uuidString.utf8.prefix(12))
        var candidates: [String]?
        var current = BearProgress()
        var lastUpdate = ContinuousClock.now
        while true {
            try Task.checkCancellation()
            let result = bear_step(task, &current)
            if result == BEAR_OK {
                if current.verified == current.total || lastUpdate.duration(to: .now) >= .milliseconds(250) {
                    await progress(current)
                    lastUpdate = .now
                }
                if current.verified == current.total { return }
                continue
            }
            if result == BEAR_IO { throw EngineError("Не удалось записать файл. Проверьте свободное место и права доступа.") }
            if candidates == nil { candidates = try await peers(id: id) }
            var connected = false
            while let address = candidates?.popLast() {
                try Task.checkCancellation()
                if bear_connect(task, address, id) == BEAR_OK {
                    connected = true
                    break
                }
            }
            if !connected { throw EngineError("Нет доступных пиров для продолжения загрузки.") }
        }
    }
}

@MainActor
final class Engine {
    enum Action { case pause, resume, removeKeepingFiles, removeWithFiles }
    private final class Job {
        let data: Data
        let contents: TorrentContents
        let folder: URL
        let id: Int
        var state = "live"
        var error: String?
        var verified: Int64 = 0
        var received: UInt64 = 0
        var lastUpdate = Date()
        var rate: Double = 0
        let total: Int64
        var task: Task<Void, Never>?

        init(data: Data, contents: TorrentContents, folder: URL, id: Int) {
            self.data = data
            self.contents = contents
            self.folder = folder
            self.id = id
            total = contents.files.filter(\.included).reduce(0) { $0 + $1.length }
        }

        var transfer: Transfer {
            let live: Transfer.Live? = state == "live" && received > 0
                ? .init(snapshot: .init(peerStats: .init(live: 1, liveSeeders: 0)),
                        downloadSpeed: .init(mbps: Date().timeIntervalSince(lastUpdate) > 2 ? 0 : rate),
                        uploadSpeed: .init(mbps: 0))
                : nil
            return Transfer(sessionID: id, name: contents.name, infoHash: contents.infoHash, outputFolder: folder.path,
                     stats: .init(state: state, error: error, finished: state == "complete", uploadLimitBps: nil,
                                  progressBytes: verified, totalBytes: total, live: live))
        }
    }

    private var jobs: [String: Job] = [:]
    private var nextID = 0

    func start() async throws {}
    func stop() { for job in jobs.values { job.task?.cancel() } }
    func transfers() async throws -> [Transfer] { jobs.values.map(\.transfer).sorted { $0.sessionID < $1.sessionID } }

    func preview(file: URL) async throws -> (data: Data, contents: TorrentContents) {
        try await Task.detached {
            let size = try file.resourceValues(forKeys: [.fileSizeKey]).fileSize ?? 0
            guard size <= 10 * 1024 * 1024 else { throw EngineError("Максимальный размер файла .torrent — 10 МиБ.") }
            let data = try Data(contentsOf: file)
            return (data, try NativeTorrent(data: data).contents)
        }.value
    }

    func contents(of hash: String) async throws -> TorrentContents {
        guard let job = jobs[hash] else { throw EngineError("Раздача удалена.") }
        return job.contents
    }

    func add(data: Data, folder: URL, onlyFiles: [Int]?) async throws {
        let contents = try await Task.detached { try NativeTorrent(data: data, selection: onlyFiles).contents }.value
        guard jobs[contents.infoHash] == nil else { throw EngineError("Эта раздача уже есть в списке.") }
        let job = Job(data: data, contents: contents, folder: folder, id: nextID)
        nextID += 1
        jobs[contents.infoHash] = job
        run(job)
    }

    private func run(_ job: Job) {
        job.state = "live"
        job.error = nil
        job.received = 0
        job.rate = 0
        job.lastUpdate = Date()
        let data = job.data
        let folder = job.folder
        let selected = job.contents.selectable.filter { job.contents.files[$0].included }
        let hash = job.contents.infoHash
        job.task = Task.detached { [weak self] in
            do {
                let torrent = try NativeTorrent(data: data, selection: selected)
                try await torrent.download(folder: folder) { [weak self] progress in
                    await self?.update(hash, progress: progress)
                }
                await self?.finish(hash, error: nil)
            } catch {
                if !Task.isCancelled { await self?.finish(hash, error: error.localizedDescription) }
            }
        }
    }

    private func update(_ hash: String, progress: BearProgress) {
        guard let job = jobs[hash] else { return }
        let elapsed = Date().timeIntervalSince(job.lastUpdate)
        job.rate = Double(progress.received - job.received) / max(0.001, elapsed) / 1_048_576
        job.lastUpdate = Date()
        job.verified = Int64(progress.verified)
        job.received = progress.received
    }

    private func finish(_ hash: String, error: String?) {
        jobs[hash]?.state = error == nil ? "complete" : "error"
        jobs[hash]?.error = error
    }

    func perform(_ action: Action, on hash: String) async throws {
        guard let job = jobs[hash] else { return }
        switch action {
        case .pause, .removeKeepingFiles:
            job.task?.cancel()
            await job.task?.value
            job.state = "paused"
            if action == .removeKeepingFiles { jobs[hash] = nil }
        case .resume:
            if job.state == "paused" || job.state == "error" { run(job) }
        case .removeWithFiles:
            throw EngineError("Удалите файлы в Finder.")
        }
    }

    func updateFiles(_ indices: [Int], for hash: String) async throws {
        guard let job = jobs[hash] else { return }
        let contents = try await Task.detached { [data = job.data] in
            try NativeTorrent(data: data, selection: indices).contents
        }.value
        let wasPaused = job.state == "paused"
        try await perform(.removeKeepingFiles, on: hash)
        let replacement = Job(data: job.data, contents: contents, folder: job.folder, id: job.id)
        jobs[hash] = replacement
        if wasPaused { replacement.state = "paused" }
        else { run(replacement) }
    }

    func setLimit(_ kib: Int, for hash: String) async throws {
        throw EngineError("Отдача пока недоступна.")
    }
}
#endif
