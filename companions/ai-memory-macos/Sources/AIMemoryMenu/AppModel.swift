import AppKit
import Foundation
import AIMemoryMenuCore
import Observation

@MainActor
@Observable
final class AppModel {
    var settings: AppSettings
    var report: StatusReport?
    var launchd: LaunchdState = .notInstalled
    var icon: IconState = .unknown
    // A health poll must not erase the diagnostic from an explicit command.
    var lastError: String? { commandError ?? healthError }
    private var healthError: String?
    private var commandError: String?
    var statusOutput: String = ""
    var isBusy = false
    var runtimeMissing = false
    var tokenConfigured = false
    /// `init` wrote a bearer into the data dir; used when Settings has none.
    var dataDirTokenPresent = false
    var lastHTTPStatus: Int?

    @ObservationIgnored private var tokenStore: any TokenStore
    @ObservationIgnored private let fetchHealth: @Sendable (URL, String?) async throws -> StatusReport
    @ObservationIgnored private var runner: any CommandRunning
    @ObservationIgnored private var pollTask: Task<Void, Never>?
    @ObservationIgnored private var latestPoll: UUID?
    @ObservationIgnored private var fetchFailed = false
    @ObservationIgnored private var startingDeadline: Date?
    @ObservationIgnored private var logFreshSince = Date()

    init(
        settings: AppSettings = .load(),
        tokenStore: any TokenStore = KeychainTokenStore(),
        runner: any CommandRunning = ProcessRunner(),
        fetchHealth: @escaping @Sendable (URL, String?) async throws -> StatusReport = HealthClient().fetch,
        pollAutomatically: Bool = true
    ) {
        self.settings = settings
        self.tokenStore = tokenStore
        self.runner = runner
        self.fetchHealth = fetchHealth
        self.tokenConfigured = tokenStore.read()?.isEmpty == false
        self.dataDirTokenPresent = DataDirToken.read(dataDir: settings.resolvedDataDir) != nil
        // A token saved by an earlier version has no recorded origin. Bind it
        // to the server configured at first launch, where it was already being
        // sent, so the upgrade keeps working until a later URL change. But a
        // token left unbound by a failed clear after a failed save is a stale
        // bearer that must stay unbound and unsent, not be adopted onto the
        // current server (GHSA-xj78 follow-up, #2289).
        if self.tokenConfigured,
           self.settings.tokenOrigin == nil,
           !self.settings.pendingClearFailed
        {
            self.settings.adoptUnboundToken()
            self.settings.save()
        }
        if pollAutomatically {
            startPolling()
        }
    }

    var headlineVersion: String {
        switch icon {
        case .ok:
            if let report {
                return "Server running · v\(report.version)"
            }
            return "Server running"
        case .degraded:
            return "Server running · warnings"
        case .authRequired:
            return "Server running · auth required"
        case .starting:
            return "Server is starting…"
        case .unreachable:
            return launchd == .running ? "LaunchAgent up · server unreachable" : "Server down"
        case .notInstalled:
            return "LaunchAgent not installed"
        case .unknown:
            return "Checking server…"
        }
    }

    var statisticLines: [String] {
        guard let report else {
            return []
        }
        return report.statisticLines
    }

    var showsServerStatus: Bool {
        report != nil
    }

    private var effectiveToken: String? {
        DataDirToken.effective(
            saved: tokenStore.read(),
            savedOrigin: settings.tokenOrigin,
            serverURL: settings.serverURL,
            dataDir: dataDir
        )
    }

    /// True when a token is saved but belongs to a different server than the
    /// one now configured, so it is not being sent. Drives the Settings caption
    /// and keeps "Clear saved token" available.
    var savedTokenIsForAnotherServer: Bool {
        guard tokenStore.read()?.isEmpty == false else {
            return false
        }
        guard let origin = settings.tokenOrigin,
              let target = ServerOrigin.of(settings.serverURL)
        else {
            return true
        }
        return origin != target
    }

    var dataDir: URL {
        settings.resolvedDataDir
    }

    var modelDownloadNotice: [String] {
        FirstRun.modelDownloadNotice(dataDir: dataDir)
    }

    var configURL: URL {
        dataDir.appending(path: "config.toml")
    }

    var logURL: URL {
        FileManager.default.homeDirectoryForCurrentUser
            .appending(path: "Library/Logs/ai-memory/stderr.log")
    }

    func startPolling() {
        guard pollTask == nil else { return }
        pollTask = Task { [weak self] in
            while let self, !Task.isCancelled {
                await self.poll()
                let interval: Duration = self.icon == .starting ? .seconds(1) : .seconds(15)
                try? await Task.sleep(for: interval)
            }
        }
    }

    func poll() async {
        let pollID = UUID()
        latestPoll = pollID
        launchd = launchdController().state()
        let result: Result<StatusReport, any Error>
        do {
            result = .success(try await fetchHealth(settings.serverURL, effectiveToken))
        } catch {
            result = .failure(error)
        }
        // A settings or lifecycle action can refresh while the background
        // poll is suspended. Only the latest request can publish its state.
        guard latestPoll == pollID, !Task.isCancelled else { return }

        lastHTTPStatus = nil
        switch result {
        case .success(let fetched):
            report = fetched
            fetchFailed = false
            healthError = nil
        case .failure(let error):
            report = nil
            fetchFailed = true
            if let health = error as? HealthError, case let .http(code) = health {
                lastHTTPStatus = code
                fetchFailed = code != 401 && code != 403
            }
            healthError = StartFailure.message(
                health: (error as? HealthError).map(Self.describe) ?? error.localizedDescription,
                launchd: launchd,
                logURL: logURL,
                notBefore: logFreshSince
            )
        }
        let derived = IconState.derived(
            launchd: launchd,
            report: report,
            fetchFailed: fetchFailed,
            httpStatus: lastHTTPStatus
        )
        let starting = startingDeadline.map { Date() < $0 } ?? false
        icon = IconState.applyingStartGrace(derived, isStarting: starting)
        if icon != .starting {
            startingDeadline = nil
        }
        runtimeMissing = RuntimeLayout.resolve() == nil
        tokenConfigured = tokenStore.read()?.isEmpty == false
        dataDirTokenPresent = DataDirToken.read(dataDir: dataDir) != nil
    }

    func installAndStart() async {
        markStarting()
        await runBusy {
            let runtime = try self.requireRuntime()
            let controller = self.launchdController()
            if FirstRun.needsInit(dataDir: self.dataDir) {
                _ = try BundledCLI(runtime: runtime, runner: self.runner).initDataDir(self.dataDir)
            }
            let template = try String(contentsOf: runtime.plistTemplate, encoding: .utf8)
            try controller.start(
                template: template,
                binary: runtime.binary,
                dataDir: self.settings.dataDirOverride
            )
        }
        clearStartingIfFailed()
        await poll()
    }

    func start() async {
        markStarting()
        await runBusy {
            let runtime = try self.requireRuntime()
            let controller = self.launchdController()
            let template = try String(contentsOf: runtime.plistTemplate, encoding: .utf8)
            try controller.start(
                template: template,
                binary: runtime.binary,
                dataDir: self.settings.dataDirOverride
            )
        }
        clearStartingIfFailed()
        await poll()
    }

    func stop() async {
        startingDeadline = nil
        await runBusy {
            try self.launchdController().bootout()
        }
        await poll()
    }

    func restart() async {
        markStarting()
        await runBusy {
            let controller = self.launchdController()
            let runtime = try self.requireRuntime()
            let template = try String(contentsOf: runtime.plistTemplate, encoding: .utf8)
            try controller.restart(
                template: template,
                binary: runtime.binary,
                dataDir: self.settings.dataDirOverride
            )
        }
        clearStartingIfFailed()
        await poll()
    }

    func refreshStatusOutput() async {
        await runBusy {
            let runtime = try self.requireRuntime()
            let result = try BundledCLI(runtime: runtime, runner: self.runner).status(
                serverURL: self.settings.serverURL,
                token: self.effectiveToken,
                dataDir: self.settings.dataDirOverride
            )
            self.statusOutput = result.combinedOutput
        }
    }

    func openWebUI() {
        NSWorkspace.shared.open(HealthURL.webUI(from: settings.serverURL))
    }

    func openConfig() {
        revealOrOpen(configURL)
    }

    func openDataDirectory() {
        NSWorkspace.shared.open(dataDir)
    }

    func openLogs() {
        revealOrOpen(logURL)
    }

    func saveSettings(
        serverURLString: String,
        dataDirOverride: String,
        token: String?,
        clearToken: Bool
    ) {
        settings.applyEdit(
            serverURLString: serverURLString,
            dataDirOverride: dataDirOverride,
            tokenInEdit: clearToken ? nil : token
        )
        // The keychain write and the binding are committed together: a failed
        // write must not leave the retained old bearer bound and resent.
        if settings.commitTokenEdit(clearToken: clearToken, token: token, to: tokenStore) != nil {
            commandError = "Couldn't update the saved token in the keychain. "
                + "Re-check the bearer in Settings."
        } else {
            commandError = nil
        }
        settings.save()
        tokenConfigured = tokenStore.read()?.isEmpty == false
        latestPoll = nil
        Task { await poll() }
    }

    private func markStarting() {
        logFreshSince = Date()
        startingDeadline = Date().addingTimeInterval(45)
        icon = .starting
        report = nil
        healthError = nil
        commandError = nil
        latestPoll = nil
        pollTask?.cancel()
        pollTask = nil
        startPolling()
    }

    private func clearStartingIfFailed() {
        if commandError != nil {
            startingDeadline = nil
        }
    }

    private func launchdController() -> LaunchdController {
        LaunchdController(home: FileManager.default.homeDirectoryForCurrentUser, runner: runner)
    }

    private func requireRuntime() throws -> RuntimeLayout {
        guard let runtime = RuntimeLayout.resolve() else {
            runtimeMissing = true
            throw CliError.missingRuntime
        }
        return runtime
    }

    private func runBusy(_ work: () throws -> Void) async {
        isBusy = true
        defer { isBusy = false }
        do {
            try work()
            commandError = nil
        } catch {
            commandError = error.localizedDescription
            if let cli = error as? CliError, case .failed(_, let output) = cli {
                statusOutput = output
            }
        }
    }

    private func revealOrOpen(_ url: URL) {
        if FileManager.default.fileExists(atPath: url.path) {
            NSWorkspace.shared.activateFileViewerSelecting([url])
        } else {
            NSWorkspace.shared.open(url.deletingLastPathComponent())
        }
    }

    // Pure formatting; nonisolated so the `.map(Self.describe)` in the start
    // path type-checks under Swift 6.0 (Xcode 16.2), not only newer compilers.
    private nonisolated static func describe(_ error: HealthError) -> String {
        switch error {
        case .badURL:
            "Invalid server URL"
        case .http(let code) where code == 401 || code == 403:
            "Server is up but this app is not authorized (HTTP \(code)). Add a bearer in Settings."
        case .http(let code):
            "Server returned HTTP \(code)"
        case .decode:
            "Could not read /admin/status"
        case .transport(let message):
            message
        }
    }
}

extension CliError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .timeout:
            "Timed out running ai-memory"
        case .missingRuntime:
            "Bundled ai-memory runtime is missing. Build with companions/ai-memory-macos/build.sh"
        case .failed(_, let output):
            output.isEmpty ? "ai-memory command failed" : output
        }
    }
}
