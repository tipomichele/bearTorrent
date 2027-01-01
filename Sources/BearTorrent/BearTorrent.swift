import AppKit
import SwiftUI
import UniformTypeIdentifiers

@MainActor
final class Library: ObservableObject {
    @Published var transfers: [Transfer] = [] {
        didSet { reconcileSelection() }
    }
    @Published var search = "" { didSet { reconcileSelection() } }
    @Published var filter = TransferFilter.all { didSet { reconcileSelection() } }
    @Published var sortOrder = [KeyPathComparator(\Transfer.title)]
    @Published var ready = false
    @Published var adding = false
    @Published var connectionError: String?
    @Published var actionError: String?
    @Published var selectedHash: String?
    @Published private(set) var busyTransfers: Set<String> = []
    @Published var fileSelection: FileSelection?
    @Published var limitDrafts: [String: String] = [:]
    private var queuedFiles: [URL] = []
    private var refreshNumber = 0
    let engine: Engine

    init() {
        #if BEAR_NATIVE
        engine = Engine()
        #else
        let support = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        engine = Engine(helper: Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers/rqbit"),
                        stateDirectory: support.appendingPathComponent("Bear Torrent/Session"))
        #endif
    }

    private func matches(_ transfer: Transfer) -> Bool {
        let query = search.trimmingCharacters(in: .whitespacesAndNewlines)
        return filter.includes(transfer) && (query.isEmpty || transfer.title.localizedStandardContains(query))
    }

    var visibleTransfers: [Transfer] { transfers.filter(matches).sorted(using: sortOrder) }
    var selected: Transfer? { transfers.first { $0.infoHash == selectedHash && matches($0) } }

    private func reconcileSelection() {
        if selectedHash != nil && selected == nil { selectedHash = nil }
    }

    func monitor() async {
        defer { ready = false; engine.stop() }
        do {
            try await engine.start()
            ready = true
            nextFile()
            while !Task.isCancelled {
                do {
                    try await refresh()
                    connectionError = nil
                } catch {
                    if Task.isCancelled { return }
                    connectionError = error.localizedDescription
                }
                try await Task.sleep(for: .seconds(1))
            }
        } catch {
            if !Task.isCancelled { connectionError = error.localizedDescription }
        }
    }

    private func refresh() async throws {
        refreshNumber += 1
        let number = refreshNumber
        let result = try await engine.transfers()
        guard number == refreshNumber else { return }
        transfers = result
        let hashes = Set(result.map(\.infoHash))
        if !limitDrafts.keys.allSatisfy(hashes.contains) {
            limitDrafts = limitDrafts.filter { hashes.contains($0.key) }
        }
    }

    func perform(_ action: Engine.Action, on transfer: Transfer) {
        let hash = transfer.infoHash
        guard ready, busyTransfers.insert(hash).inserted else { return }
        Task {
            defer { busyTransfers.remove(hash) }
            do {
                try await engine.perform(action, on: hash)
                try await refresh()
            } catch { actionError = error.localizedDescription }
        }
    }

    func confirmRemoval(of transfer: Transfer) {
        let alert = NSAlert()
        alert.messageText = "Удалить «\(transfer.name ?? transfer.infoHash)»?"
        #if BEAR_NATIVE
        alert.informativeText = "Файлы останутся в папке загрузки."
        alert.addButton(withTitle: "Удалить из списка").hasDestructiveAction = true
        alert.addButton(withTitle: "Отмена").keyEquivalent = "\u{1b}"
        if alert.runModal() == .alertFirstButtonReturn { perform(.removeKeepingFiles, on: transfer) }
        #else
        alert.informativeText = "Можно оставить файлы в папке «\(transfer.outputFolder)» или удалить файлы этой раздачи с диска без возможности восстановления."
        alert.addButton(withTitle: "Оставить файлы")
        alert.addButton(withTitle: "Удалить с файлами").hasDestructiveAction = true
        alert.addButton(withTitle: "Отмена").keyEquivalent = "\u{1b}"
        switch alert.runModal() {
        case .alertFirstButtonReturn: perform(.removeKeepingFiles, on: transfer)
        case .alertSecondButtonReturn: perform(.removeWithFiles, on: transfer)
        default: break
        }
        #endif
    }

    func selectTorrent() {
        let files = NSOpenPanel()
        files.allowedContentTypes = [UTType(filenameExtension: "torrent") ?? .data]
        files.prompt = "Открыть"
        files.allowsMultipleSelection = true
        guard files.runModal() == .OK else { return }
        enqueue(files.urls)
    }

    @discardableResult
    func enqueue(_ urls: [URL]) -> Bool {
        let torrents = urls.filter { $0.isFileURL && $0.pathExtension.lowercased() == "torrent" }
        guard !torrents.isEmpty else { return false }
        queuedFiles.append(contentsOf: torrents)
        nextFile()
        return true
    }

    func nextFile() {
        guard ready, !adding, fileSelection == nil, actionError == nil, !queuedFiles.isEmpty else { return }
        let url = queuedFiles.removeFirst()
        adding = true
        Task {
            defer { adding = false; nextFile() }
            do {
                let preview = try await engine.preview(file: url)
                let current = try await engine.transfers()
                if current.contains(where: { $0.infoHash == preview.contents.infoHash }) {
                    let contents = try await engine.contents(of: preview.contents.infoHash)
                    fileSelection = FileSelection(contents: contents, source: .existing)
                    return
                }
                let folders = NSOpenPanel()
                folders.canChooseDirectories = true
                folders.canChooseFiles = false
                folders.canCreateDirectories = true
                folders.prompt = "Выбрать папку"
                folders.message = url.lastPathComponent
                folders.directoryURL = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first
                guard folders.runModal() == .OK, let folder = folders.url else { return }
                fileSelection = FileSelection(contents: preview.contents, source: .new(data: preview.data, folder: folder))
            } catch { actionError = error.localizedDescription }
        }
    }

    func editFiles(of transfer: Transfer) {
        guard !adding, fileSelection == nil else { return }
        adding = true
        Task {
            defer { adding = false; nextFile() }
            do {
                let files = try await engine.contents(of: transfer.infoHash)
                fileSelection = FileSelection(contents: files, source: .existing)
            } catch { actionError = error.localizedDescription }
        }
    }

    func save(_ selection: FileSelection) {
        guard !selection.saving else { return }
        selection.saving = true
        Task {
            defer { selection.saving = false }
            do {
                try await selection.save(to: engine)
                fileSelection = nil
                do { try await refresh() }
                catch { actionError = error.localizedDescription }
            } catch { selection.error = error.localizedDescription }
        }
    }

    func setLimit(_ value: Int, on transfer: Transfer) {
        let hash = transfer.infoHash
        guard busyTransfers.insert(hash).inserted else { return }
        Task {
            defer { busyTransfers.remove(hash) }
            do {
                try await engine.setLimit(value, for: hash)
                try await refresh()
                limitDrafts.removeValue(forKey: hash)
            } catch { actionError = error.localizedDescription }
        }
    }

}

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    let library = Library()
    func application(_ application: NSApplication, open urls: [URL]) { library.enqueue(urls) }
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
    func applicationWillTerminate(_ notification: Notification) { library.engine.stop() }
}

@main
struct BearTorrentApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) var delegate
    var body: some Scene {
        Window("bearTorrent", id: "library") {
            LibraryView(library: delegate.library)
        }.defaultSize(width: 1240, height: 650)
    }
}
