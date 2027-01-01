import AppKit
import SwiftUI

extension Transfer {
    var title: String { name ?? infoHash }
    var status: (name: String, icon: String, color: Color) {
        if detail != nil { return ("Поиск пиров", "magnifyingglass", .secondary) }
        switch stats.state {
        case "complete": return ("Готово", "checkmark", .green)
        case "error": return ("Ошибка", "exclamationmark.triangle", .red)
        case "paused": return ("На паузе", "pause.fill", .orange)
        case "initializing": return ("Проверка файлов", "magnifyingglass", .secondary)
        default:
            return stats.finished ? ("Раздача", "arrow.up", .teal) : ("Загрузка", "arrow.down", .blue)
        }
    }

    static func bytes(_ value: Int64) -> String {
        if value == 0 { return "0 Б" }
        return value.formatted(.byteCount(style: .file, spellsOutZero: false).locale(Locale(identifier: "ru_RU")))
    }

    static func speed(_ mib: Double) -> String { bytes(Int64(mib * 1_048_576)) + "/с" }
}

enum TransferFilter: String, CaseIterable {
    case all = "Все раздачи"
    case downloading = "Загружаются"
    case seeding = "Раздаются"
    case paused = "На паузе"
    case checking = "Проверяются"
    case failed = "С ошибкой"

    var icon: String {
        switch self {
        case .all: return "tray.full"
        case .downloading: return "arrow.down.circle"
        case .seeding: return "arrow.up.circle"
        case .paused: return "pause.circle"
        case .checking: return "magnifyingglass"
        case .failed: return "exclamationmark.triangle"
        }
    }

    func includes(_ transfer: Transfer) -> Bool {
        switch self {
        case .all: return true
        case .downloading: return transfer.stats.state == "live" && !transfer.stats.finished
        case .seeding: return transfer.stats.state == "complete" || (transfer.stats.state == "live" && transfer.stats.finished)
        case .paused: return transfer.stats.state == "paused"
        case .checking: return transfer.stats.state == "initializing"
        case .failed: return transfer.stats.state == "error"
        }
    }
}

extension Transfer {
    var downloadRate: Double { stats.live?.downloadSpeed.mbps ?? 0 }
    var uploadRate: Double { stats.live?.uploadSpeed.mbps ?? 0 }
    var statusName: String { status.name }
}

struct TransferTable: View {
    @ObservedObject var library: Library
    let rows: [Transfer]
    let compact: Bool

    var body: some View {
        Table(rows, selection: $library.selectedHash, sortOrder: $library.sortOrder) {
            TableColumn("Название", value: \.title) { transfer in
                Text(transfer.title).fontWeight(.medium).lineLimit(1)
                    .truncationMode(.middle)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .clipped().help(transfer.title)
            }.width(min: 130, ideal: 350)
            TableColumn("Размер", value: \.stats.totalBytes) { transfer in
                Text(Transfer.bytes(transfer.stats.totalBytes)).monospacedDigit()
            }.width(min: 60, ideal: 86, max: 112).alignment(.trailing)
            TableColumn("Прогресс", value: \.stats.fraction) { transfer in
                HStack(spacing: 5) {
                    ProgressView(value: transfer.stats.fraction)
                        .progressViewStyle(.linear).controlSize(.small)
                        .tint(transfer.id == library.selectedHash ? .primary : transfer.status.color)
                        .accessibilityHidden(true)
                    Text(transfer.stats.fraction, format: .percent.precision(.fractionLength(0...1)))
                        .font(.caption).monospacedDigit().fixedSize()
                }
            }.width(min: 78, ideal: 130, max: 200)
            TableColumn("Статус", value: \.statusName) { transfer in
                HStack(spacing: 5) {
                    Image(systemName: transfer.status.icon)
                        .foregroundStyle(transfer.id == library.selectedHash ? Color.primary : transfer.status.color)
                    if !compact { Text(transfer.status.name).lineLimit(1) }
                }
                .accessibilityElement(children: .ignore).accessibilityLabel(transfer.status.name)
                .help(transfer.status.name)
            }.width(min: compact ? 48 : 100, ideal: compact ? 50 : 125, max: compact ? 54 : 150)
            TableColumn("Приём", value: \.downloadRate) { transfer in
                Text(Transfer.speed(transfer.downloadRate)).monospacedDigit()
            }.width(min: 62, ideal: 90, max: 125).alignment(.trailing)
            TableColumn("Отдача", value: \.uploadRate) { transfer in
                Text(Transfer.speed(transfer.uploadRate)).monospacedDigit()
            }.width(min: 62, ideal: 90, max: 125).alignment(.trailing)
        }
        .tableStyle(.bordered(alternatesRowBackgrounds: true))
        .background(TableGrid())
    }
}

// SwiftUI's bordered style draws row stripes. Enable the native cell grid on
// the transfer table only, leaving the single-column sidebar untouched.
private struct TableGrid: NSViewRepresentable {
    func makeNSView(context: Context) -> NSView { GridView() }
    func updateNSView(_ view: NSView, context: Context) {}

    private final class GridView: NSView {
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            guard window != nil else { return }
            DispatchQueue.main.async { [weak self] in
                guard let root = self?.window?.contentView else { return }
                self?.configure(in: root)
            }
        }

        private func configure(in view: NSView) {
            if let table = view as? NSTableView, table.numberOfColumns == 6 {
                table.gridStyleMask = [.solidVerticalGridLineMask, .solidHorizontalGridLineMask]
                table.gridColor = .separatorColor
                return
            }
            for child in view.subviews { configure(in: child) }
        }
    }
}
