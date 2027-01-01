import SwiftUI

struct TransferInspector: View {
    @ObservedObject var library: Library
    let transfer: Transfer

    private var currentLimit: Int { (transfer.stats.uploadLimitBps ?? 0) / 1024 }
    private var draft: String {
        library.limitDrafts[transfer.infoHash] ?? (currentLimit == 0 ? "" : String(currentLimit))
    }
    private var input: Int? {
        if draft.isEmpty { return 0 }
        guard let n = Int(draft), (0...4_194_303).contains(n) else { return nil }
        return n
    }
    private func save() {
        if let input, input != currentLimit { library.setLimit(input, on: transfer) }
    }

    private func metric(_ label: String, _ value: String) -> some View {
        HStack(alignment: .firstTextBaseline) {
            Text(label).foregroundStyle(.secondary)
            Spacer(minLength: 12)
            Text(value).monospacedDigit()
        }.accessibilityElement(children: .combine)
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                HStack {
                    Text("Сведения о раздаче").font(.subheadline).foregroundStyle(.secondary)
                    Spacer()
                    Button("Закрыть сведения", systemImage: "xmark.circle.fill") { library.selectedHash = nil }
                        .labelStyle(.iconOnly).buttonStyle(.borderless)
                }
                Text(transfer.title).font(.title3.bold())
                    .lineLimit(3).truncationMode(.middle)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .clipped().help(transfer.title).textSelection(.enabled)
                Label(transfer.status.name, systemImage: transfer.status.icon)
                    .foregroundStyle(transfer.status.color)
                if let detail = transfer.detail { Text(detail).foregroundStyle(.secondary) }
                if let error = transfer.stats.error { Text(error).foregroundStyle(.red).textSelection(.enabled) }
                VStack(alignment: .leading, spacing: 8) {
                    metric("Скачано", Transfer.bytes(transfer.stats.progressBytes))
                    metric("Выбрано для загрузки", Transfer.bytes(transfer.stats.totalBytes))
                    Button("Выбрать файлы…", systemImage: "checklist") { library.editFiles(of: transfer) }
                        .disabled(library.adding || transfer.stats.state == "initializing")
                }
                Divider()
                VStack(alignment: .leading, spacing: 8) {
                    Text("Лимит отдачи").font(.headline)
                    HStack {
                        TextField("Без лимита", text: Binding(get: { draft }, set: { library.limitDrafts[transfer.infoHash] = $0 }))
                            .accessibilityLabel("Лимит отдачи в КиБ/с").onSubmit(save)
                        Text("КиБ/с").foregroundStyle(.secondary)
                    }
                    if input == nil { Text("Введите целое число от 0 до 4 194 303.").font(.subheadline) }
                    HStack {
                        Button("Применить", action: save).disabled(input == nil || input == currentLimit)
                        if currentLimit > 0 {
                            Button("Снять лимит") { library.setLimit(0, on: transfer) }
                        }
                    }
                }
                if let live = transfer.stats.live {
                    Divider()
                    VStack(spacing: 8) {
                        metric("Скачивание", Transfer.speed(live.downloadSpeed.mbps))
                        metric("Отдача", Transfer.speed(live.uploadSpeed.mbps))
                        metric("Раздают", String(live.snapshot.peerStats.liveSeeders))
                        metric("Качают", String(live.snapshot.peerStats.leechers))
                    }
                }
                Divider()
                VStack(alignment: .leading, spacing: 6) {
                    Text("Папка загрузки").font(.headline)
                    Text(transfer.outputFolder).textSelection(.enabled)
                    Text("Инфохеш").font(.headline).padding(.top, 5)
                    Text(transfer.infoHash).font(.system(.caption, design: .monospaced))
                        .textSelection(.enabled)
                }
            }.padding(18).frame(maxWidth: .infinity, alignment: .leading)
        }
        .disabled(!library.ready || library.busyTransfers.contains(transfer.infoHash))
    }
}
