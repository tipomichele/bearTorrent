import SwiftUI

struct LibraryView: View {
    @ObservedObject var library: Library
    @AppStorage("sidebarWidth") private var sidebarWidth = 232.0
    @AppStorage("inspectorWidth") private var inspectorWidth = 288.0

    var body: some View {
        GeometryReader { geometry in
            let showsSidebar = geometry.size.width >= 1130
            let hasInspector = library.selected != nil
            let available = geometry.size.width - 580 - (showsSidebar ? 1 : 0) - (hasInspector ? 1 : 0)
            let left = showsSidebar ? min(max(sidebarWidth, 220), 340, available - (hasInspector ? 260 : 0)) : 0
            let right = hasInspector ? min(max(inspectorWidth, 260), 440, available - left) : 0
            HStack(spacing: 0) {
                if showsSidebar {
                    sidebar.frame(width: left)
                    PanelDivider(width: $sidebarWidth, range: 220...min(340, available - right), trailing: false)
                }
                VStack(alignment: .leading, spacing: 0) {
                    header(showsSidebar: showsSidebar)
                    Divider()
                    transferList(compact: geometry.size.width - left - right < 682)
                }.frame(maxWidth: .infinity, maxHeight: .infinity)
                if let selected = library.selected {
                    PanelDivider(width: $inspectorWidth, range: 260...min(440, available - left), trailing: true)
                    TransferInspector(library: library, transfer: selected)
                        .frame(width: right)
                        .background(.bar)
                }
            }
        }
        .frame(minWidth: 880, minHeight: 380)
        .safeAreaInset(edge: .bottom, spacing: 0) { statusBar }
        .toolbar {
            ToolbarItemGroup {
                openButton.keyboardShortcut("o")
                playbackButton
                Button("Удалить раздачу…", systemImage: "trash") {
                    if let transfer = library.selected { library.confirmRemoval(of: transfer) }
                }.disabled(!canAct).help("Удалить выбранную раздачу…")
            }
        }
        .searchable(text: $library.search, placement: .toolbar, prompt: "Поиск по названию")
        .dropDestination(for: URL.self) { urls, _ in library.enqueue(urls) }
        .sheet(item: $library.fileSelection, onDismiss: library.nextFile) { selection in
            FileSelectionView(selection: selection, cancel: { library.fileSelection = nil },
                              save: { library.save(selection) })
        }
        .task { await library.monitor() }
        .alert("Не удалось выполнить действие", isPresented: Binding(
            get: { library.actionError != nil }, set: { if !$0 { library.actionError = nil; library.nextFile() } }
        )) { Button("OK") {} } message: { Text(library.actionError ?? "") }
    }

    private var canAct: Bool {
        guard let selected = library.selected else { return false }
        return library.ready && !library.busyTransfers.contains(selected.infoHash)
    }

    private var playbackButton: some View {
        let state = library.selected?.stats.state
        let paused = state == "paused" || state == "error"
        let title = paused ? "Продолжить раздачу" : "Приостановить раздачу"
        return Button(title, systemImage: paused ? "play.fill" : "pause.fill") {
            guard let selected = library.selected else { return }
            switch selected.stats.state {
            case "live": library.perform(.pause, on: selected)
            case "paused", "error": library.perform(.resume, on: selected)
            default: break
            }
        }
        .disabled(!canAct || (state != "live" && !paused))
        .help(title)
    }

    private var openButton: some View {
        Button(action: library.selectTorrent) { Label("Открыть .torrent…", systemImage: "plus") }
            .disabled(!library.ready || library.adding).help("Добавить файлы .torrent (⌘O)")
    }

    private var sidebar: some View {
        List(selection: Binding<TransferFilter?>(get: { library.filter }, set: { if let filter = $0 { library.filter = filter } })) {
            Section("Состояние") {
                ForEach(TransferFilter.allCases, id: \.self) { filter in
                    Label(filter.rawValue, systemImage: filter.icon)
                        .badge(library.transfers.filter(filter.includes).count)
                        .tag(filter)
                }
            }
        }.listStyle(.sidebar)
    }

    private func header(showsSidebar: Bool) -> some View {
        HStack(spacing: 10) {
            Text(showsSidebar ? library.filter.rawValue : "Раздачи").font(.title2.bold())
            if !library.transfers.isEmpty {
                let count = library.visibleTransfers.count
                Text(count.formatted()).font(.subheadline.weight(.medium)).monospacedDigit()
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, 7).padding(.vertical, 2)
                    .background(.quaternary, in: Capsule())
                    .accessibilityLabel("В списке раздач: \(count)")
            }
            Spacer()
            if !showsSidebar {
                Picker("Состояние", selection: $library.filter) {
                    ForEach(TransferFilter.allCases, id: \.self) { filter in
                        Text(filter.rawValue).tag(filter)
                    }
                }.labelsHidden().fixedSize()
            }
        }.padding(.horizontal, 16).frame(height: 44)
    }

    private func transferList(compact: Bool) -> some View {
        let rows = library.visibleTransfers
        return TransferTable(library: library, rows: rows, compact: compact)
            .overlay {
                if library.transfers.isEmpty {
                    ContentUnavailableView {
                        Label(library.ready ? "Пока нет раздач" : (library.connectionError == nil ? "Запуск движка" : "Движок недоступен"), systemImage: "tray")
                    } description: {
                        if library.ready { Text("Перетащите сюда файл .torrent.") }
                    } actions: {
                        if library.ready { openButton }
                    }
                } else if rows.isEmpty {
                    ContentUnavailableView {
                        Label("Нет подходящих раздач", systemImage: "magnifyingglass")
                    } actions: {
                        Button("Сбросить фильтры") {
                            library.search = ""
                            library.filter = .all
                        }
                    }
                }
            }
    }

    private var statusBar: some View {
        VStack(spacing: 0) {
            Divider()
            HStack(spacing: 16) {
                if let error = library.connectionError {
                    Label(error, systemImage: "exclamationmark.triangle").foregroundStyle(.red)
                } else {
                    Text("Раздач: \(library.transfers.count)")
                }
                Spacer()
                Label(Transfer.speed(library.transfers.reduce(0) { $0 + $1.downloadRate }), systemImage: "arrow.down")
                    .help("Суммарная скорость скачивания")
                    .accessibilityLabel("Общая скорость скачивания")
                Label(Transfer.speed(library.transfers.reduce(0) { $0 + $1.uploadRate }), systemImage: "arrow.up")
                    .help("Суммарная скорость отдачи")
                    .accessibilityLabel("Общая скорость отдачи")
            }.font(.caption).monospacedDigit().foregroundStyle(.secondary)
                .padding(.horizontal, 16).padding(.vertical, 7)
        }.background(.bar)
    }
}

private struct PanelDivider: View {
    @Binding var width: Double
    let range: ClosedRange<Double>
    let trailing: Bool
    @GestureState private var initialWidth: Double?

    private var visibleWidth: Double { min(width, range.upperBound) }

    private func resize(_ value: Double) {
        width = min(max(range.lowerBound, value), range.upperBound)
    }

    var body: some View {
        Divider()
            .frame(width: 1)
            .padding(.horizontal, 4)
            .contentShape(Rectangle())
            .onHover { hovering in
                if hovering { NSCursor.resizeLeftRight.push() }
                else { NSCursor.pop() }
            }
            .gesture(DragGesture(minimumDistance: 1, coordinateSpace: .global)
                .updating($initialWidth) { _, start, _ in
                    if start == nil { start = visibleWidth }
                }
                .onChanged { drag in
                    let delta = trailing ? -drag.translation.width : drag.translation.width
                    resize((initialWidth ?? visibleWidth) + delta)
                })
            .accessibilityLabel(trailing ? "Ширина панели сведений" : "Ширина панели фильтров")
            .accessibilityValue(visibleWidth.formatted())
            .accessibilityAdjustableAction { direction in
                resize(visibleWidth + (direction == .increment ? 10 : -10))
            }
            .padding(.horizontal, -4)
            .zIndex(1)
    }
}
