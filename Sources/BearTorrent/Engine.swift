import Foundation

struct Transfer: Decodable, Identifiable {
    var id: String { infoHash }
    let sessionID: Int
    enum CodingKeys: String, CodingKey {
        case sessionID = "id", name, infoHash, outputFolder, stats
    }
    let name: String?
    let infoHash: String
    let outputFolder: String
    let stats: Stats
    var detail: String? = nil

    struct Stats: Decodable {
        let state: String
        let error: String?
        let finished: Bool
        let uploadLimitBps: Int?
        let progressBytes: Int64
        let totalBytes: Int64
        let live: Live?

        var fraction: Double {
            if finished { return 1 }
            guard totalBytes > 0 else { return 0 }
            return min(1, Double(progressBytes) / Double(totalBytes))
        }
    }

    struct Live: Decodable {
        struct Speed: Decodable { let mbps: Double }
        struct PeerStats: Decodable {
            let live: Int
            let liveSeeders: Int
            var leechers: Int { max(0, live - liveSeeders) }
        }
        struct Snapshot: Decodable { let peerStats: PeerStats }
        let snapshot: Snapshot
        let downloadSpeed: Speed
        let uploadSpeed: Speed
    }
}

struct TorrentContents: Decodable {
    struct File: Decodable {
        struct Attributes: Decodable { let padding: Bool }
        let name: String
        let length: Int64
        let included: Bool
        let attributes: Attributes
    }

    let infoHash: String
    let name: String?
    let files: [File]

    var selectable: [Int] { files.indices.filter { !files[$0].attributes.padding } }
}

struct EngineError: LocalizedError {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}

#if !BEAR_NATIVE
@MainActor
final class Engine {
    private let helper: URL
    private let stateDirectory: URL
    private let password = UUID().uuidString
    private var process: Process?
    private var endpoint: URL?
    private let http: URLSession
    private let decoder: JSONDecoder

    init(helper: URL, stateDirectory: URL) {
        self.helper = helper
        self.stateDirectory = stateDirectory
        let config = URLSessionConfiguration.ephemeral
        config.urlCredentialStorage = nil
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        config.timeoutIntervalForRequest = 15
        http = URLSession(configuration: config)
        decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
    }

    func start() async throws {
        try FileManager.default.createDirectory(at: stateDirectory, withIntermediateDirectories: true)
        let child = Process()
        child.executableURL = helper
        child.arguments = ["--http-api-listen-addr", "127.0.0.1:0", "--listen-port", "0",
                           "--disable-dht-persistence", "--concurrent-init-limit", "1"]
        child.arguments! += ["server", "start", "--fastresume", "--persistence-location", stateDirectory.path,
                             stateDirectory.path]
        var environment = ProcessInfo.processInfo.environment
        environment["RQBIT_HTTP_BASIC_AUTH_USERPASS"] = "bear:" + password
        environment.removeValue(forKey: "RQBIT_RATELIMIT_UPLOAD")
        environment["RUST_LOG"] = "rqbit=info"
        child.environment = environment
        let pipe = Pipe()
        child.standardOutput = pipe
        child.standardError = pipe
        try child.run()
        process = child

        // rqbit reports the OS-assigned port after binding the loopback socket.
        // Keep draining its output after startup so progress logs never block the child.
        let reader = pipe.fileHandleForReading
        DispatchQueue.global(qos: .utility).async { [weak self] in
            var buffer = Data()
            var found = false
            var atEOF = false
            while !atEOF {
                autoreleasepool {
                    // On macOS FileHandle returns autoreleased buffers. Release each
                    // read here, even when the helper runs for days without exiting.
                    let chunk = reader.availableData
                    guard !chunk.isEmpty else {
                        atEOF = true
                        return
                    }
                    guard !found else { return }
                    buffer.append(chunk)
                    while let newline = buffer.firstIndex(of: 10) {
                        let line = String(decoding: buffer[..<newline], as: UTF8.self)
                        buffer.removeSubrange(...newline)
                        guard let marker = line.range(of: "started HTTP API at http://127.0.0.1:") else { continue }
                        let digits = line[marker.upperBound...].prefix(while: { $0.isNumber })
                        if let port = UInt16(digits), port > 0 {
                            found = true
                            buffer = Data()
                            Task { @MainActor [weak self] in self?.didStart(child, port: port) }
                            break
                        }
                    }
                    // Keep enough of a partial line to recognize a split start message.
                    if buffer.count > 4096 { buffer = Data(buffer.suffix(4096)) }
                }
            }
        }
        for _ in 0..<200 {
            guard child.isRunning else { throw EngineError("Движок завершился при запуске (код \(child.terminationStatus)).") }
            if endpoint != nil { return }
            try await Task.sleep(for: .milliseconds(100))
        }
        stop()
        throw EngineError("Движок не успел запуститься. Откройте приложение ещё раз.")
    }

    private func didStart(_ child: Process, port: UInt16) {
        guard process === child else { return }
        endpoint = URL(string: "http://127.0.0.1:\(port)")
    }

    func stop() {
        endpoint = nil
        if let process, process.isRunning { process.terminate() }
        process = nil
    }

    func transfers() async throws -> [Transfer] {
        struct ListResponse: Decodable { let torrents: [Transfer] }
        let data = try await request("/torrents", query: [.init(name: "with_stats", value: "true")])
        return try decoder.decode(ListResponse.self, from: data).torrents.sorted { $0.sessionID < $1.sessionID }
    }

    func preview(file: URL) async throws -> (data: Data, contents: TorrentContents) {
        struct Preview: Decodable { let details: TorrentContents }
        let size = try file.resourceValues(forKeys: [.fileSizeKey]).fileSize ?? 0
        guard size <= 10 * 1024 * 1024 else { throw EngineError("Максимальный размер файла .torrent — 10 МиБ.") }
        let bytes = try Data(contentsOf: file)
        let reply = try await request("/torrents", query: [.init(name: "list_only", value: "true"),
                                                           .init(name: "is_url", value: "false")],
                                      body: bytes, type: "application/octet-stream")
        return (bytes, try decoder.decode(Preview.self, from: reply).details)
    }

    func contents(of hash: String) async throws -> TorrentContents {
        let reply = try await request("/torrents/\(hash)")
        return try decoder.decode(TorrentContents.self, from: reply)
    }

    func add(data: Data, folder: URL, onlyFiles: [Int]?) async throws {
        var query = [URLQueryItem(name: "output_folder", value: folder.path),
                     URLQueryItem(name: "is_url", value: "false")]
        if let onlyFiles {
            guard !onlyFiles.isEmpty else { throw EngineError("Выберите хотя бы один файл.") }
            query.append(.init(name: "only_files", value: onlyFiles.map(String.init).joined(separator: ",")))
        }
        _ = try await request("/torrents", query: query, body: data, type: "application/octet-stream")
    }

    func updateFiles(_ indices: [Int], for hash: String) async throws {
        guard !indices.isEmpty else { throw EngineError("Выберите хотя бы один файл.") }
        let body = try JSONSerialization.data(withJSONObject: ["only_files": indices])
        _ = try await request("/torrents/\(hash)/update_only_files", body: body, type: "application/json")
    }

    enum Action: String {
        case pause, resume = "start", removeKeepingFiles = "forget", removeWithFiles = "delete"
    }

    func perform(_ action: Action, on infoHash: String) async throws {
        _ = try await request("/torrents/\(infoHash)/\(action.rawValue)", body: Data())
    }

    func setLimit(_ kib: Int, for hash: String) async throws {
        let body = try JSONSerialization.data(withJSONObject: ["upload_bps": kib == 0 ? NSNull() as Any : kib * 1024])
        _ = try await request("/torrents/\(hash)/limits", body: body, type: "application/json")
    }

    private func request(_ path: String, query: [URLQueryItem] = [], body: Data? = nil,
                         type: String? = nil) async throws -> Data {
        guard let endpoint, process?.isRunning == true else { throw EngineError("Движок остановился.") }
        var url = URLComponents(url: endpoint, resolvingAgainstBaseURL: false)!
        url.path = path
        url.queryItems = query.isEmpty ? nil : query
        // Form-style query parsers treat a literal plus as a space.
        url.percentEncodedQuery = url.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%2B")
        var request = URLRequest(url: url.url!)
        request.httpMethod = body == nil ? "GET" : "POST"
        request.httpBody = body
        request.setValue(type, forHTTPHeaderField: "Content-Type")
        let credentials = Data(("bear:" + password).utf8).base64EncodedString()
        request.setValue("Basic " + credentials, forHTTPHeaderField: "Authorization")
        let (data, response) = try await http.data(for: request)
        guard let status = (response as? HTTPURLResponse)?.statusCode, (200..<300).contains(status) else {
            struct Failure: Decodable { let humanReadable: String? }
            let reason = try? decoder.decode(Failure.self, from: data)
            throw EngineError(reason?.humanReadable ?? "Движок вернул ошибку \((response as? HTTPURLResponse)?.statusCode ?? 0).")
        }
        return data
    }
}
#endif
