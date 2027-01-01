#if BEAR_NATIVE
import Foundation
import BearEngine

// Rust owns the listener and synchronizes counters and limits across its workers.
// The immutable handle is freed only when the last Swift owner releases it.
private final class NativeSeeder: @unchecked Sendable {
    private let handle: OpaquePointer
    init(_ handle: OpaquePointer) { self.handle = handle }
    deinit { bear_seed_free(handle) }
    var uploaded: UInt64 { bear_seed_uploaded(handle) }
    var peers: Int { bear_seed_peers(handle) }
    func limit(_ kib: Int) { bear_seed_limit(handle, UInt64(kib) * 1024) }
}

// Rust's cancellation token has independent ownership and can be signalled
// concurrently with a blocking read. The download itself stays on its worker.
private final class NativeCancellation: @unchecked Sendable {
    private let token: OpaquePointer
    init(_ token: OpaquePointer) { self.token = token }
    deinit { bear_cancel_free(token) }
    func cancel() { bear_cancel(token) }
}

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

    private func addresses(_ query: (UnsafeMutablePointer<BearAddress>, Int) -> Int) -> [BearAddress] {
        var addresses = [BearAddress](repeating: BearAddress(), count: 40)
        let capacity = addresses.count
        let count = query(&addresses, capacity)
        return Array(addresses.prefix(count))
    }

    private func announce(id: [UInt8], stats: BearAnnounce) async throws -> [BearAddress] {
        let session = URLSession(configuration: .ephemeral)
        defer { session.invalidateAndCancel() }
        for index in 0..<bear_tracker_count(handle) {
            try Task.checkCancellation()
            guard let raw = bear_announce(handle, index, id, stats) else {
                let peers = addresses { bear_udp(handle, index, id, stats, $0, $1) }
                if !peers.isEmpty { return peers }
                continue
            }
            defer { bear_url_free(raw) }
            guard let url = URL(string: String(cString: raw)) else { continue }
            let request = URLRequest(url: url, timeoutInterval: 10)
            guard let (data, response) = try? await session.data(for: request),
                  (response as? HTTPURLResponse)?.statusCode == 200 else { continue }
            let peers = addresses { out, capacity in
                data.withUnsafeBytes { bear_peers($0.bindMemory(to: UInt8.self).baseAddress, $0.count, out, capacity) }
            }
            if !peers.isEmpty { return peers }
        }
        return []
    }

    func download(record: NativeSession.Record,
                  checkingFinished: @escaping @Sendable () async -> Void,
                  status: @escaping @Sendable (String?) async -> Void,
                  progress: @escaping @Sendable (BearProgress) async -> Void,
                  ready: @escaping @Sendable (NativeSeeder?) async -> Void) async throws {
        let indices = record.selected
        guard let task = bear_open(handle, record.folder.path, indices, indices.count) else {
            throw EngineError("Не удалось открыть файлы. Проверьте папку загрузки и права доступа.")
        }
        var downloadOpen = true
        defer { if downloadOpen { bear_download_free(task) } }
        guard let token = bear_download_cancel_handle(task) else {
            throw EngineError("Не удалось запустить загрузку.")
        }
        let cancellation = NativeCancellation(token)
        let id = Array("-BR0100-".utf8) + Array(UUID().uuidString.utf8.prefix(12))
        let port = bear_listen(task)
        guard port != 0 else { throw EngineError("Не удалось открыть порт для отдачи.") }
        let current = try await withTaskCancellationHandler {
            try await fetch(task, id: id, port: port, checkingFinished: checkingFinished,
                            status: status, progress: progress)
        } onCancel: {
            cancellation.cancel()
        }
        try Task.checkCancellation()
        guard current.total > 0 else { await ready(nil); return }
        guard let handle = bear_seed(task, id, UInt64(record.limit) * 1024) else {
            throw EngineError("Файлы скачаны, но запустить отдачу не удалось.")
        }
        let seed = NativeSeeder(handle)
        bear_download_free(task)
        downloadOpen = false
        await ready(seed)
        // Keep the listening port registered for the lifetime of the seed.
        while !Task.isCancelled {
            let stats = BearAnnounce(downloaded: current.received, uploaded: seed.uploaded,
                                     left: bear_total(self.handle) - current.checked, port: port)
            _ = try await announce(id: id, stats: stats)
            try await Task.sleep(for: .seconds(1800))
        }
    }

    private func fetch(_ task: OpaquePointer, id: [UInt8], port: UInt16,
                       checkingFinished: @escaping @Sendable () async -> Void,
                       status: @escaping @Sendable (String?) async -> Void,
                       progress: @escaping @Sendable (BearProgress) async -> Void) async throws -> BearProgress {
        var announced = false
        var found = Set<Data>()
        var candidates: [BearAddress] = []
        var triedDHT = false
        var current = BearProgress()
        var lastUpdate = ContinuousClock.now
        while true {
            try Task.checkCancellation()
            let result = bear_step(task, &current)
            if result == BEAR_CANCELLED { throw CancellationError() }
            if result == BEAR_OK {
                if current.verified == current.total || lastUpdate.duration(to: .now) >= .milliseconds(250) {
                    await progress(current)
                    lastUpdate = .now
                }
                if current.verified == current.total { break }
                continue
            }
            if result == BEAR_IO { throw EngineError("Не удалось записать файл. Проверьте свободное место и права доступа.") }
            if !announced {
                await checkingFinished()
                announced = true
                await status("Поиск пиров через трекеры")
                let stats = BearAnnounce(downloaded: current.received, uploaded: 0,
                                         left: bear_total(handle) - current.checked, port: port)
                candidates = try await announce(id: id, stats: stats)
            }
            while true {
                try Task.checkCancellation()
                if !candidates.isEmpty {
                    candidates = candidates.filter { address in
                        found.insert(withUnsafeBytes(of: address.text) { Data($0) }).inserted
                    }
                    await status("Подключение к пирам · адресов \(found.count)")
                }
                let connection = bear_next_peer(task, candidates, candidates.count, id)
                candidates.removeAll()
                if connection == BEAR_CANCELLED { throw CancellationError() }
                if connection == BEAR_OK {
                    await status(current.received == 0 ? "Ожидание первого блока" : "Ожидание следующего блока")
                    break
                }
                if connection == BEAR_NETWORK { continue }
                if connection == BEAR_NEED_PEER && !triedDHT {
                    triedDHT = true
                    await status("Поиск пиров через DHT")
                    candidates = addresses { bear_dht(handle, id, $0, $1) }
                    continue
                }
                let reason = found.isEmpty
                    ? "Не удалось найти пиры."
                    : "Проверено адресов — \(found.count). Ни один пир не передал нужный блок."
                throw EngineError(reason + " Нажмите «Продолжить», чтобы повторить поиск.")
            }
        }
        try Task.checkCancellation()
        if !announced { await checkingFinished() }
        return current
    }
}

@MainActor
final class Engine {
    enum Action { case pause, resume, removeKeepingFiles, removeWithFiles }
    private final class Job {
        var record: NativeSession.Record
        let contents: TorrentContents
        let id: Int
        var state = "live"
        var error: String?
        var detail: String?
        var verified: Int64 = 0
        var received: UInt64 = 0
        var lastUpdate = Date()
        var rate: Double = 0
        let total: Int64
        var task: Task<Void, Never>?
        var seed: NativeSeeder?
        var uploaded: UInt64 = 0
        var uploadTime = Date()

        init(record: NativeSession.Record, contents: TorrentContents, id: Int) {
            self.record = record
            self.contents = contents
            self.id = id
            total = contents.files.filter(\.included).reduce(0) { $0 + $1.length }
            verified = min(total, max(0, record.verified ?? 0))
        }

        var transfer: Transfer {
            let live: Transfer.Live?
            if let seed {
                let now = Date()
                let bytes = seed.uploaded
                let speed = Double(bytes - uploaded) / max(0.001, now.timeIntervalSince(uploadTime)) / 1_048_576
                uploaded = bytes
                uploadTime = now
                live = .init(snapshot: .init(peerStats: .init(live: seed.peers, liveSeeders: 0)),
                             downloadSpeed: .init(mbps: 0), uploadSpeed: .init(mbps: speed))
            } else if state == "live" && received > 0 && detail == nil {
                live = .init(snapshot: .init(peerStats: .init(live: 1, liveSeeders: 1)),
                             downloadSpeed: .init(mbps: Date().timeIntervalSince(lastUpdate) > 2 ? 0 : rate),
                             uploadSpeed: .init(mbps: 0))
            } else { live = nil }
            var transfer = Transfer(sessionID: id, name: contents.name, infoHash: contents.infoHash, outputFolder: record.folder.path,
                     stats: .init(state: state, error: error,
                                  finished: state == "complete" || seed != nil || (state == "paused" && verified == total),
                                  uploadLimitBps: record.limit == 0 ? nil : record.limit * 1024,
                                  progressBytes: verified, totalBytes: total, live: live))
            transfer.detail = state == "live" ? detail : nil
            return transfer
        }
    }

    private var jobs: [String: Job] = [:]
    private var nextID = 0

    private let session: NativeSession

    init(directory: URL = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        .appendingPathComponent("Bear Torrent/Native")) {
        session = NativeSession(directory: directory)
    }

    func start() async throws {
        guard jobs.isEmpty else { return }
        let saved = try await Task.detached { [session] in
            var parsed: [String: TorrentContents] = [:]
            let records = try session.load { hash, record in
                guard let torrent = try? NativeTorrent(data: record.data, selection: record.selected),
                      hash == torrent.contents.infoHash, !record.selected.isEmpty,
                      record.selected == torrent.contents.selectable.filter({ torrent.contents.files[$0].included })
                else { return false }
                parsed[hash] = torrent.contents
                return true
            }
            return records.compactMap { hash, record in parsed[hash].map { (record, $0) } }
        }.value
        // Verify one restored download at a time. Once it needs a peer, let
        // the next torrent check its local files while this one uses the network.
        for (record, contents) in saved {
            let job = Job(record: record, contents: contents, id: nextID)
            nextID += 1
            jobs[contents.infoHash] = job
            if record.paused { job.state = "paused" }
            else { job.state = "initializing" }
        }
        restoreNext()
    }

    private var checkingHash: String?

    private func restoreNext() {
        guard checkingHash == nil else { return }
        if let job = jobs.values.filter({ $0.state == "initializing" }).min(by: { $0.id < $1.id }) {
            checkingHash = job.contents.infoHash
            run(job)
        }
    }

    private func checked(_ hash: String) {
        if checkingHash == hash {
            if let job = jobs[hash], job.state == "initializing" { job.state = "live" }
            checkingHash = nil
            restoreNext()
        }
    }

    func stop() {
        for job in jobs.values { job.task?.cancel() }
        jobs.removeAll()
        checkingHash = nil
    }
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
        let record = NativeSession.Record(data: data, folder: folder, selected: onlyFiles ?? contents.selectable,
                                          paused: false, limit: 0)
        guard !record.selected.isEmpty, record.selected == contents.selectable.filter({ contents.files[$0].included })
        else { throw EngineError("Проверьте выбор файлов.") }
        try session.save(record, hash: contents.infoHash)
        let job = Job(record: record, contents: contents, id: nextID)
        nextID += 1
        jobs[contents.infoHash] = job
        run(job)
    }

    private func run(_ job: Job) {
        job.error = nil
        job.detail = nil
        job.received = 0
        job.rate = 0
        job.lastUpdate = Date()
        let record = job.record
        let hash = job.contents.infoHash
        let restoring = job.state == "initializing"
        if !restoring { job.state = "live" }
        job.task = Task.detached { [weak self] in
            do {
                let torrent = try NativeTorrent(data: record.data, selection: record.selected)
                try await torrent.download(record: record) { [weak self] in
                    if restoring { await self?.checked(hash) }
                } status: { [weak self] text in
                    await self?.setDetail(hash, text)
                } progress: { [weak self] progress in
                    await self?.update(hash, progress: progress)
                } ready: { [weak self] seed in
                    await self?.startSeed(hash, seed: seed)
                }
            } catch {
                if restoring { await self?.checked(hash) }
                if !Task.isCancelled { await self?.finish(hash, error: error.localizedDescription) }
            }
        }
    }

    private func setDetail(_ hash: String, _ text: String?) {
        guard let job = jobs[hash] else { return }
        job.detail = text
        if text != nil {
            job.rate = 0
            job.lastUpdate = Date()
        }
    }

    private func update(_ hash: String, progress: BearProgress) {
        guard let job = jobs[hash] else { return }
        let elapsed = Date().timeIntervalSince(job.lastUpdate)
        job.rate = Double(progress.received - job.received) / max(0.001, elapsed) / 1_048_576
        job.lastUpdate = Date()
        job.verified = Int64(progress.verified)
        job.received = progress.received
        job.detail = nil
    }

    private func startSeed(_ hash: String, seed: NativeSeeder?) {
        guard let job = jobs[hash], !job.record.paused else { return }
        seed?.limit(job.record.limit)
        job.seed = seed
        job.uploadTime = Date()
        job.uploaded = 0
        job.state = seed == nil ? "complete" : "live"
    }

    private func finish(_ hash: String, error: String?) {
        jobs[hash]?.state = error == nil ? "complete" : "error"
        jobs[hash]?.error = error
    }

    private func save(_ record: NativeSession.Record, for job: Job) throws {
        try session.save(record, hash: job.contents.infoHash)
        job.record = record
    }

    func perform(_ action: Action, on hash: String) async throws {
        guard let job = jobs[hash] else { return }
        switch action {
        case .pause, .removeKeepingFiles:
            if action == .pause {
                var record = job.record
                record.paused = true
                record.verified = job.verified
                try save(record, for: job)
            } else {
                try session.remove(hash)
            }
            job.task?.cancel()
            await job.task?.value
            job.seed = nil
            job.state = "paused"
            if action == .removeKeepingFiles { jobs[hash] = nil }
        case .resume:
            if job.state == "paused" || job.state == "error" {
                var record = job.record
                record.paused = false
                try save(record, for: job)
                run(job)
            }
        case .removeWithFiles:
            throw EngineError("Удалите файлы в Finder.")
        }
    }

    func updateFiles(_ indices: [Int], for hash: String) async throws {
        guard let job = jobs[hash] else { return }
        let contents = try await Task.detached { [data = job.record.data] in
            try NativeTorrent(data: data, selection: indices).contents
        }.value
        guard jobs[hash] === job else { throw EngineError("Раздача удалена.") }
        guard !indices.isEmpty, indices == contents.selectable.filter({ contents.files[$0].included })
        else { throw EngineError("Проверьте выбор файлов.") }
        var record = job.record
        record.selected = indices
        record.verified = nil
        try save(record, for: job)
        job.task?.cancel()
        await job.task?.value
        let replacement = Job(record: record, contents: contents, id: job.id)
        jobs[hash] = replacement
        if record.paused { replacement.state = "paused" }
        else { run(replacement) }
    }

    func setLimit(_ kib: Int, for hash: String) async throws {
        guard let job = jobs[hash], (0...4_194_303).contains(kib) else { throw EngineError("Проверьте лимит отдачи.") }
        var record = job.record
        record.limit = kib
        try save(record, for: job)
        job.seed?.limit(kib)
    }
}
#endif
