import SwiftUI

@MainActor
final class FileSelection: ObservableObject, Identifiable {
    enum Source {
        case new(data: Data, folder: URL)
        case existing
    }

    let source: Source
    let contents: TorrentContents
    struct Row: Identifiable {
        // rqbit expects the original index, including gaps left by padding files.
        let id: Int
        let path: String
        let length: Int64
    }

    private(set) var rows: [Row]
    @Published var sortOrder: [KeyPathComparator<Row>] = [] {
        didSet { rows.sort(using: sortOrder) }
    }
    @Published var selected: Set<Int>
    @Published var saving = false
    @Published var error: String?

    init(contents: TorrentContents, source: Source) {
        self.contents = contents
        self.source = source
        let indices = contents.selectable
        self.rows = indices.map { index in
            let file = contents.files[index]
            return Row(id: index, path: file.name, length: file.length)
        }
        self.selected = Set(indices.filter { contents.files[$0].included })
    }

    var buttonTitle: String {
        if case .existing = source { return "Сохранить" }
        return "Скачать"
    }

    func save(to engine: Engine) async throws {
        let ids = selected.sorted()
        guard !ids.isEmpty else { throw EngineError("Выберите хотя бы один файл.") }
        switch source {
        case let .new(data, folder):
            try await engine.add(data: data, folder: folder, onlyFiles: ids.count == rows.count ? nil : ids)
        case .existing:
            try await engine.updateFiles(ids, for: contents.infoHash)
        }
    }
}

struct FileSelectionView: View {
    @ObservedObject var selection: FileSelection
    let cancel: () -> Void
    let save: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 4) {
                Text("Файлы для загрузки").font(.title2.bold())
                Text(selection.contents.name ?? selection.contents.infoHash)
                    .foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle)
            }.padding(16)
            Divider()
            Table(selection.rows, sortOrder: $selection.sortOrder) {
                TableColumn("Скачать") { file in
                    Toggle(file.path, isOn: Binding(
                        get: { selection.selected.contains(file.id) },
                        set: { checked in
                            if checked { selection.selected.insert(file.id) }
                            else { selection.selected.remove(file.id) }
                        }
                    ))
                    .labelsHidden().toggleStyle(.checkbox)
                    .frame(maxWidth: .infinity)
                }.width(60)
                TableColumn("Имя файла", value: \.path) { file in
                    Text(file.path).lineLimit(1).truncationMode(.middle).help(file.path)
                }.width(min: 180, ideal: 260)
                TableColumn("Размер", value: \.length) { file in
                    Text(Transfer.bytes(file.length)).monospacedDigit()
                        .frame(maxWidth: .infinity, alignment: .trailing)
                }.width(min: 72, ideal: 86, max: 110).alignment(.trailing)
            }
            .tableStyle(.inset(alternatesRowBackgrounds: false))
            Divider()
            HStack {
                Button("Выбрать все") { selection.selected = Set(selection.rows.map(\.id)) }
                    .disabled(selection.selected.count == selection.rows.count)
                Button("Снять выбор") { selection.selected.removeAll() }
                    .disabled(selection.selected.isEmpty)
                Spacer()
                let bytes = selection.selected.reduce(Int64(0)) { $0 + selection.contents.files[$1].length }
                Text("Выбрано \(selection.selected.count) из \(selection.rows.count) · \(Transfer.bytes(bytes))")
                    .foregroundStyle(.secondary).monospacedDigit()
            }.controlSize(.small).padding(.horizontal, 16).padding(.vertical, 10)
            Divider()
            if let error = selection.error {
                Text(error).foregroundStyle(.red).padding(.horizontal, 16).padding(.top, 8)
            }
            HStack {
                Spacer()
                Button("Отмена", action: cancel).keyboardShortcut(.cancelAction)
                Button(selection.buttonTitle, action: save)
                    .keyboardShortcut(.defaultAction).disabled(selection.selected.isEmpty)
            }.padding(14)
        }
        .frame(minWidth: 540, idealWidth: 640, minHeight: 310, idealHeight: 440)
        .disabled(selection.saving)
        .interactiveDismissDisabled(selection.saving)
    }
}
