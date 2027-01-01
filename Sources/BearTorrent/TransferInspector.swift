import AppKit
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

    private var remainingTime: String? {
        let rate = transfer.downloadRate * 1_048_576
        guard rate > 0, !transfer.stats.finished else { return nil }
        let seconds = Double(transfer.stats.totalBytes - transfer.stats.progressBytes) / rate
        guard seconds >= 1, seconds < 86400 * 30 else { return nil }
        return Duration.seconds(seconds).formatted(.units(
            allowed: [.days, .hours, .minutes, .seconds], width: .abbreviated, maximumUnitCount: 2
        ).locale(Locale(identifier: "ru_RU")))
    }

    private var progress: some View {
        VStack(alignment: .leading, spacing: 7) {
            HStack {
                Label(transfer.status.name, systemImage: transfer.status.icon)
                    .foregroundStyle(transfer.status.color)
                Spacer()
                Text(transfer.stats.fraction, format: .percent.precision(.fractionLength(0...1)))
                    .fontWeight(.medium).monospacedDigit()
            }
            ProgressView(value: transfer.stats.fraction)
                .tint(transfer.status.color)
                .accessibilityLabel("Прогресс загрузки")
            HStack {
                Text(Transfer.bytes(transfer.stats.progressBytes) + " из " + Transfer.bytes(transfer.stats.totalBytes))
                Spacer()
                if let remainingTime {
                    Text(remainingTime).help("Примерное время до конца загрузки")
                }
            }.font(.subheadline).foregroundStyle(.secondary).monospacedDigit()
        }
    }

    private var limitControls: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Лимит отдачи").font(.headline)
            HStack {
                TextField("Без лимита", text: Binding(get: { draft }, set: { library.limitDrafts[transfer.infoHash] = $0 }))
                    .accessibilityLabel("Лимит отдачи в КиБ/с").onSubmit(save)
                    .monospacedDigit()
                Text("КиБ/с").foregroundStyle(.secondary)
                Menu {
                    Button("Без лимита") { library.setLimit(0, on: transfer) }
                    Divider()
                    ForEach([64, 128, 256, 512, 1024], id: \.self) { speed in
                        Button("\(speed) КиБ/с") { library.setLimit(speed, on: transfer) }
                    }
                } label: {
                    Image(systemName: "speedometer")
                }
                .menuStyle(.borderlessButton).fixedSize()
                .help("Выбрать лимит отдачи").accessibilityLabel("Выбрать лимит отдачи")
            }
            if input == nil {
                Text("Введите целое число от 0 до 4 194 303.").font(.subheadline).foregroundStyle(.red)
            }
            if input != currentLimit {
                Button("Применить", action: save).disabled(input == nil)
            } else if currentLimit > 0 {
                Button("Снять лимит") { library.setLimit(0, on: transfer) }
            }
        }
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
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
                progress
                if let detail = transfer.detail { Text(detail).foregroundStyle(.secondary) }
                if let error = transfer.stats.error {
                    Text(error).foregroundStyle(.red).textSelection(.enabled)
                    Button("Повторить", systemImage: "arrow.clockwise") {
                        library.perform(.resume, on: transfer)
                    }
                }
                HStack {
                    Button("Выбрать файлы…", systemImage: "checklist") { library.editFiles(of: transfer) }
                        .disabled(library.adding || transfer.stats.state == "initializing")
                    Spacer()
                    Button("Открыть папку в Finder", systemImage: "folder") {
                        let folder = URL(fileURLWithPath: transfer.outputFolder, isDirectory: true)
                        if !NSWorkspace.shared.open(folder) {
                            library.actionError = "Не удалось открыть папку загрузки."
                        }
                    }.labelStyle(.iconOnly).help("Открыть папку в Finder")
                }
                Divider()
                limitControls
                if let live = transfer.stats.live {
                    Divider()
                    VStack(spacing: 8) {
                        metric("Скачивание", Transfer.speed(live.downloadSpeed.mbps))
                        metric("Отдача", Transfer.speed(live.uploadSpeed.mbps))
                        #if BEAR_NATIVE
                        metric("Подключены", String(live.snapshot.peerStats.live))
                        #else
                        metric("Раздают", String(live.snapshot.peerStats.liveSeeders))
                        metric("Качают", String(live.snapshot.peerStats.leechers))
                        #endif
                    }
                }
                Divider()
                VStack(alignment: .leading, spacing: 6) {
                    Text("Папка загрузки").font(.headline)
                    Text(transfer.outputFolder).textSelection(.enabled)
                    HStack {
                        Text("Инфохеш").font(.headline)
                        Spacer()
                        Button("Скопировать инфохеш", systemImage: "doc.on.doc") {
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(transfer.infoHash, forType: .string)
                        }.labelStyle(.iconOnly).buttonStyle(.borderless).help("Скопировать инфохеш")
                    }.padding(.top, 5)
                    Text(transfer.infoHash).font(.system(.caption, design: .monospaced))
                        .textSelection(.enabled)
                }
            }.padding(18).frame(maxWidth: .infinity, alignment: .leading)
        }
        .disabled(!library.ready || library.busyTransfers.contains(transfer.infoHash))
    }
}
