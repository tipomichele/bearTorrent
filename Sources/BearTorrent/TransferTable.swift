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
                    .padding(.vertical, 5)
                    .help(transfer.title)
                    .background(TableGrid())
            }.width(min: 100, ideal: 350)
            TableColumn("Размер", value: \.stats.totalBytes) { transfer in
                amount(Transfer.bytes(transfer.stats.totalBytes))
            }.width(min: 66, ideal: 84, max: 96).alignment(.trailing)
            TableColumn("Прогресс", value: \.stats.fraction) { transfer in
                TransferProgress(transfer: transfer, selected: transfer.id == library.selectedHash)
            }.width(min: 68, ideal: 120, max: 146)
            TableColumn("Статус", value: \.statusName) { transfer in
                let status = transfer.status
                let selected = transfer.id == library.selectedHash
                ViewThatFits(in: .horizontal) {
                    Label {
                        Text(status.name)
                    } icon: {
                        Image(systemName: status.icon)
                            .foregroundStyle(selected ? Color.primary : status.color)
                    }
                    Text(status.name)
                    Text(status.name == "Проверка файлов" ? "Проверка" : status.name)
                        .font(.caption)
                    Image(systemName: status.icon)
                        .foregroundStyle(selected ? Color.primary : status.color)
                }
                .lineLimit(1)
                .accessibilityElement(children: .ignore).accessibilityLabel(status.name)
                .help(transfer.detail ?? transfer.stats.error ?? status.name)
            }.width(min: 72, ideal: compact ? 78 : 140, max: 150)
            TableColumn("Приём", value: \.downloadRate) { transfer in
                amount(Transfer.speed(transfer.downloadRate))
            }.width(min: 78, ideal: 90, max: 104).alignment(.trailing)
            TableColumn("Отдача", value: \.uploadRate) { transfer in
                amount(Transfer.speed(transfer.uploadRate))
            }.width(min: 78, ideal: 90, max: 104).alignment(.trailing)
        }
        .tableStyle(.bordered(alternatesRowBackgrounds: true))
    }

    private func amount(_ value: String) -> some View {
        Text(value).monospacedDigit().lineLimit(1)
            .minimumScaleFactor(0.82)
            .help(value)
    }
}

private struct TransferProgress: View {
    let transfer: Transfer
    let selected: Bool

    var body: some View {
        let fraction = transfer.stats.fraction
        HStack(spacing: 5) {
            GeometryReader { size in
                Capsule().fill(selected ? Color.primary.opacity(0.25) : Color.secondary.opacity(0.16))
                    .overlay(alignment: .leading) {
                        Capsule().fill(selected ? Color.primary : transfer.status.color)
                            .frame(width: size.size.width * fraction)
                    }
            }
            .frame(height: 6)
            .accessibilityHidden(true)
            Text(fraction, format: .percent.precision(.fractionLength(0...1)))
                .font(.caption).monospacedDigit().fixedSize()
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel("Прогресс загрузки")
        .accessibilityValue(Text(fraction, format: .percent.precision(.fractionLength(0...1))))
    }
}

// Configure the table hosting this cell. A recreated table gets its grid back
// without a window-wide search or relying on a particular column count.
private struct TableGrid: NSViewRepresentable {
    func makeNSView(context: Context) -> NSView { GridView() }
    func updateNSView(_ view: NSView, context: Context) {}

    private final class GridView: NSView {
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            guard window != nil else { return }
            var parent = superview
            while let view = parent {
                if let table = view as? NSTableView {
                    let grid: NSTableView.GridLineStyle = [.solidVerticalGridLineMask, .solidHorizontalGridLineMask]
                    if table.gridStyleMask != grid {
                        table.gridStyleMask = grid
                        table.gridColor = .separatorColor
                    }
                    return
                }
                parent = view.superview
            }
        }
    }
}
