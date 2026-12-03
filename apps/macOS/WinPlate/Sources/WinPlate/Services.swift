import AppKit
import Darwin
import Foundation
import LocalAuthentication
import Security

/// App-wide appearance preference, matching the Windows light / dark / system options.
enum AppearanceTheme: String, CaseIterable, Identifiable {
    case light
    case dark
    case system

    var id: String { rawValue }

    var title: String {
        switch self {
        case .light: "浅色"
        case .dark: "深色"
        case .system: "系统"
        }
    }

    var symbolName: String {
        switch self {
        case .light: "sun.max.fill"
        case .dark: "moon.fill"
        case .system: "laptopcomputer"
        }
    }

    var detail: String {
        switch self {
        case .light: "始终使用浅色外观"
        case .dark: "始终使用深色外观"
        case .system: "跟随 macOS 系统外观"
        }
    }

    var nsAppearance: NSAppearance? {
        switch self {
        case .light: NSAppearance(named: .aqua)
        case .dark: NSAppearance(named: .darkAqua)
        case .system: nil
        }
    }

    static func apply(_ theme: AppearanceTheme) {
        NSApp.appearance = theme.nsAppearance
    }
}

actor LocalAPIClient {
    private let baseURL = URL(string: "http://127.0.0.1:8765")!
    private let session: URLSession

    init() {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.waitsForConnectivity = false
        configuration.timeoutIntervalForRequest = 12
        configuration.timeoutIntervalForResource = 15
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        configuration.urlCache = nil
        configuration.httpCookieStorage = nil
        session = URLSession(configuration: configuration)
    }

    func status(force: Bool) async -> ResultValue<StatusSnapshot> {
        await request(path: force ? "/api/status?force=true" : "/api/status")
    }

    func refreshGitHub() async -> ResultValue<GitHubSnapshot> {
        await request(path: "/api/github/refresh", method: "POST")
    }

    func githubContributions(month: String? = nil, date: String? = nil) async -> ResultValue<GitHubContributionDetail> {
        var items: [String] = []
        if let month, !month.isEmpty {
            items.append("month=\(month.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) ?? month)")
        }
        if let date, !date.isEmpty {
            items.append("date=\(date.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) ?? date)")
        }
        let query = items.isEmpty ? "" : "?\(items.joined(separator: "&"))"
        return await request(path: "/api/github/contributions\(query)")
    }

    func githubRepositoryCommits(
        repository: String,
        month: String? = nil,
        date: String? = nil
    ) async -> ResultValue<GitHubRepositoryCommits> {
        var items: [String] = [
            "repository=\(repository.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) ?? repository)"
        ]
        if let month, !month.isEmpty {
            items.append("month=\(month.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) ?? month)")
        }
        if let date, !date.isEmpty {
            items.append("date=\(date.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) ?? date)")
        }
        return await request(path: "/api/github/commits?\(items.joined(separator: "&"))")
    }

    func mail(force: Bool) async -> ResultValue<MailOutline> {
        await request(path: force ? "/api/mail/refresh" : "/api/mail/outline", method: force ? "POST" : "GET")
    }

    func connectMail() async -> ResultValue<MailConnection> {
        await request(path: "/api/mail/connect", method: "POST")
    }

    func readMail(uid: String) async -> ResultValue<MailMessage> {
        await request(path: "/api/mail/messages/\(uid)/read", method: "POST")
    }

    func notifications() async -> ResultValue<NotificationSummary> {
        await request(path: "/api/notifications")
    }

    func markNotificationRead(id: String) async -> ResultValue<NotificationSummary> {
        await request(path: "/api/notifications/\(id)/read", method: "POST")
    }

    func markAllNotificationsRead() async -> ResultValue<NotificationSummary> {
        await request(path: "/api/notifications/read-all", method: "POST")
    }

    func markNotificationsRead(ids: [String]) async -> ResultValue<NotificationSummary> {
        struct Payload: Encodable { let ids: [String] }
        return await request(
            path: "/api/notifications/read-many",
            method: "POST",
            payload: AnyEncodable(Payload(ids: ids))
        )
    }

    func clearReadNotifications() async -> ResultValue<NotificationSummary> {
        await request(path: "/api/notifications/read", method: "DELETE")
    }

    func searchWeatherLocations(query: String) async -> ResultValue<WeatherLocationSearch> {
        let encoded = query.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) ?? ""
        return await request(path: "/api/weather/locations/search?q=\(encoded)")
    }

    func selectWeatherLocation(_ location: WeatherLocation) async -> ResultValue<WeatherSnapshot> {
        struct Payload: Encodable { let locationId: String; let name: String; let adm1: String; let latitude: Double?; let longitude: Double? }
        let payload = Payload(locationId: location.id, name: location.name, adm1: location.adm1, latitude: Double(location.lat ?? ""), longitude: Double(location.lon ?? ""))
        return await request(path: "/api/weather/location/manual", method: "POST", payload: AnyEncodable(payload))
    }

    func useWeatherCoordinates(latitude: Double, longitude: Double) async -> ResultValue<WeatherSnapshot> {
        struct Payload: Encodable { let latitude: Double; let longitude: Double }
        return await request(
            path: "/api/weather/refresh", method: "POST",
            payload: AnyEncodable(Payload(latitude: latitude, longitude: longitude))
        )
    }

    func weatherAlerts() async -> ResultValue<WeatherAlertSummary> {
        await request(path: "/api/weather/alerts")
    }

    private func request<T: Decodable>(path: String, method: String = "GET", payload: AnyEncodable? = nil) async -> ResultValue<T> {
        guard let url = URL(string: path, relativeTo: baseURL) else {
            return ResultValue(value: nil, error: "本地服务地址无效")
        }
        // `appending(path:)` encodes a query string as part of the path.  Keep
        // query items intact so city searches reach FastAPI as `?q=...`.
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.timeoutInterval = 12
        request.cachePolicy = .reloadIgnoringLocalCacheData
        request.httpShouldHandleCookies = false
        if let payload {
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = try? JSONEncoder().encode(payload)
        }
        do {
            let (data, response) = try await session.data(for: request)
            guard let http = response as? HTTPURLResponse, (200..<300).contains(http.statusCode) else {
                let reason = (try? JSONDecoder().decode(APIError.self, from: data).detail) ?? "请求失败"
                return ResultValue(value: nil, error: reason)
            }
            return ResultValue(value: try JSONDecoder().decode(T.self, from: data), error: nil)
        } catch {
            return ResultValue(value: nil, error: "本地服务不可用")
        }
    }
}

private struct APIError: Decodable { let detail: String }
private struct AnyEncodable: Encodable {
    private let encodeValue: (Encoder) throws -> Void
    init(_ value: some Encodable) { encodeValue = value.encode }
    func encode(to encoder: Encoder) throws { try encodeValue(encoder) }
}

actor DeepSeekUsageClient {
    private var cached: (UsageSnapshot, Date)?

    func read(configuration: DeepSeekConfiguration, force: Bool) async -> ResultValue<UsageSnapshot> {
        if !force, let cached, cached.0.isAvailable, Date().timeIntervalSince(cached.1) < 300 {
            // In-TTL reuse is still live. Cached is only for failed-fetch fallback.
            return .init(value: cached.0, error: nil)
        }
        guard let key = configuration.apiKey, !key.isEmpty else { return .init(value: .unconfigured, error: nil) }
        guard let url = URL(string: configuration.baseURL.trimmingCharacters(in: CharacterSet(charactersIn: "/")) + "/user/balance") else {
            return .init(value: .unavailable(source: "deepseek-api"), error: "DeepSeek 地址无效")
        }
        var request = URLRequest(url: url)
        request.timeoutInterval = 10
        request.setValue("Bearer \(key)", forHTTPHeaderField: "Authorization")
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        do {
            let (data, response) = try await URLSession.shared.data(for: request)
            guard let http = response as? HTTPURLResponse else {
                return cachedFallback(error: "DeepSeek 响应无效")
            }
            guard http.statusCode == 200 else {
                let message: String
                switch http.statusCode {
                case 401, 403: message = "DeepSeek API Key 无效或无权读取余额"
                case 429: message = "DeepSeek 请求过于频繁，请稍后重试"
                default: message = "DeepSeek 返回 HTTP \(http.statusCode)"
                }
                if http.statusCode == 401 || http.statusCode == 403 {
                    return .init(value: .unavailable(source: "deepseek-api"), error: message)
                }
                return cachedFallback(error: message)
            }
            let payload = try JSONDecoder().decode(DeepSeekBalanceResponse.self, from: data)
            let usage = UsageSnapshot(source: "deepseek-api", status: payload.isAvailable && !payload.balances.isEmpty ? "Normal" : "Unavailable", remainingPct: nil, resetText: nil, windows: nil, balances: payload.balances)
            if usage.status == "Normal" { cached = (usage, Date()) }
            return .init(value: usage, error: nil)
        } catch let error as URLError {
            return cachedFallback(error: "DeepSeek 网络错误：\(error.localizedDescription)")
        } catch {
            return cachedFallback(error: "DeepSeek 响应无法解析")
        }
    }

    private func cachedFallback(error: String) -> ResultValue<UsageSnapshot> {
        if let cached, cached.0.isAvailable {
            return .init(value: cached.0.markingCached(), error: error)
        }
        return .init(value: .unavailable(source: "deepseek-api"), error: error)
    }
}

private struct DeepSeekBalanceResponse: Decodable {
    let isAvailable: Bool
    let balances: [Balance]
    enum CodingKeys: String, CodingKey { case isAvailable = "is_available", balances = "balance_infos" }
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        isAvailable = try c.decodeIfPresent(Bool.self, forKey: .isAvailable) ?? false
        balances = (try c.decodeIfPresent([DeepSeekBalance].self, forKey: .balances) ?? []).map { Balance(currency: $0.currency, totalBalance: $0.totalBalance) }
    }
}
private struct DeepSeekBalance: Decodable { let currency: String; let totalBalance: String; enum CodingKeys: String, CodingKey { case currency; case totalBalance = "total_balance" } }

actor CodexUsageClient {
    private var cached: (UsageSnapshot, Date)?

    func read(force: Bool) async -> ResultValue<UsageSnapshot> {
        if !force, let cached, Date().timeIntervalSince(cached.1) < 900 {
            // In-TTL reuse is still live. Cached is only for failed-fetch fallback.
            return .init(value: cached.0, error: nil)
        }
        let usage = await ProcessCodexReader.read()
        if usage.status == "Normal" {
            cached = (usage, Date())
            return .init(value: usage, error: nil)
        }
        if let cached, cached.0.isAvailable {
            return .init(value: cached.0.markingCached(), error: "Codex 用量暂时不可用")
        }
        return .init(value: usage, error: "Codex 用量不可用")
    }
}

actor CodexTokenUsageClient {
    private var cached: (CodexTokenUsage, Date)?

    func read(force: Bool) async -> ResultValue<CodexTokenUsage> {
        if !force, let cached, Date().timeIntervalSince(cached.1) < 60 {
            return .init(value: cached.0, error: nil)
        }
        let usage = await CodexTokenUsageReader.read()
        if usage.isAvailable {
            cached = (usage, Date())
            return .init(value: usage, error: nil)
        }
        return .init(value: usage, error: nil)
    }
}

/// Reads Codex's local usage telemetry without opening or modifying the database.
/// Codex writes one or more sampling records per turn, so the parser keeps the
/// largest total for each turn before putting it into hourly/daily buckets.
enum CodexTokenUsageReader {
    private static let historyHorizonDays = 30

    private struct Entry {
        let date: Date
        let turnID: String
        let tokens: Int64
    }

    static func read(now: Date = Date(), calendar: Calendar = .current) async -> CodexTokenUsage {
        await withCheckedContinuation { continuation in
            DispatchQueue.global(qos: .utility).async {
                continuation.resume(returning: readSynchronously(now: now, calendar: calendar))
            }
        }
    }

    private static func readSynchronously(now: Date, calendar: Calendar) -> CodexTokenUsage {
        let databases = databaseURLs()
        guard !databases.isEmpty else { return .unavailable }

        let earliestDay = calendar.date(
            byAdding: .day,
            value: -historyHorizonDays,
            to: calendar.startOfDay(for: now)
        ) ?? now.addingTimeInterval(-TimeInterval(historyHorizonDays) * 86_400)
        let cutoff = Int64(earliestDay.timeIntervalSince1970.rounded(.down))
        var lines = [String]()
        var querySucceeded = false
        for database in databases {
            if let result = query(database: database, cutoff: cutoff) {
                querySucceeded = true
                lines.append(contentsOf: result)
            }
        }
        guard querySucceeded else { return .unavailable }
        return parse(lines: lines, now: now, calendar: calendar)
    }

    static func parse(
        lines: [String],
        now: Date,
        calendar: Calendar = .current
    ) -> CodexTokenUsage {
        var latestByTurn = [String: Entry]()
        for line in lines {
            guard let separator = line.firstIndex(of: "\t"),
                  let timestamp = Int64(line[..<separator])
            else { continue }
            let body = String(line[line.index(after: separator)...])
            guard let turnID = value(after: "turn_id=", in: body),
                  let tokenText = value(after: "total_usage_tokens=", in: body),
                  let tokens = Int64(tokenText),
                  tokens >= 0
            else { continue }

            let entry = Entry(
                date: Date(timeIntervalSince1970: TimeInterval(timestamp)),
                turnID: turnID,
                tokens: tokens
            )
            if let existing = latestByTurn[turnID], existing.tokens > tokens {
                continue
            }
            latestByTurn[turnID] = entry
        }

        return AgentTokenUsageAggregator.aggregate(
            entries: latestByTurn.values.map {
                AgentTokenUsageAggregator.Entry(date: $0.date, tokens: $0.tokens)
            },
            now: now,
            calendar: calendar
        )
    }

    private static func value(after key: String, in body: String) -> String? {
        guard let range = body.range(of: key) else { return nil }
        let remainder = body[range.upperBound...]
        return remainder.split(whereSeparator: { $0 == " " || $0 == "\t" }).first.map(String.init)
    }

    private static func databaseURLs(
        home: URL = FileManager.default.homeDirectoryForCurrentUser
    ) -> [URL] {
        let directory = home.appendingPathComponent(".codex", isDirectory: true)
        guard let files = try? FileManager.default.contentsOfDirectory(
            at: directory,
            includingPropertiesForKeys: [.contentModificationDateKey],
            options: []
        ) else { return [] }
        return files
            .filter {
                $0.lastPathComponent.range(
                    of: #"^logs(?:_\d+)?\.sqlite$"#,
                    options: String.CompareOptions.regularExpression
                ) != nil
            }
            .sorted { $0.lastPathComponent < $1.lastPathComponent }
    }

    private static func query(database: URL, cutoff: Int64) -> [String]? {
        let sqliteCandidates = [
            "/usr/bin/sqlite3",
            "/opt/homebrew/bin/sqlite3",
            "/usr/local/bin/sqlite3"
        ]
        guard let sqlite = sqliteCandidates.first(where: FileManager.default.isExecutableFile(atPath:)) else {
            return nil
        }

        let process = Process()
        let output = Pipe()
        process.executableURL = URL(fileURLWithPath: sqlite)
        process.arguments = [
            "-readonly",
            "-separator",
            "\t",
            database.path,
            "SELECT ts || char(9) || feedback_log_body FROM logs WHERE target = 'codex_core::session::turn' AND feedback_log_body LIKE '%post sampling token usage%' AND ts >= \(cutoff) ORDER BY ts ASC;"
        ]
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        var outputData = Data()
        do {
            try process.run()
            let outputReader = DispatchWorkItem {
                outputData = output.fileHandleForReading.readDataToEndOfFile()
            }
            DispatchQueue.global(qos: .utility).async(execute: outputReader)
            let deadline = Date().addingTimeInterval(5)
            while process.isRunning && Date() < deadline {
                Thread.sleep(forTimeInterval: 0.05)
            }
            if process.isRunning {
                process.terminate()
            }
            process.waitUntilExit()
            outputReader.wait()
        } catch {
            return nil
        }
        guard process.terminationStatus == 0 else { return nil }
        return String(data: outputData, encoding: .utf8)?.split(whereSeparator: \.isNewline).map(String.init) ?? []
    }
}

/// Shared hourly/daily bucketing for agent token trend charts (Codex + Antigravity).
enum AgentTokenUsageAggregator {
    struct Entry {
        let date: Date
        let tokens: Int64
    }

    static func aggregate(
        entries: [Entry],
        now: Date,
        calendar: Calendar = .current
    ) -> CodexTokenUsage {
        guard let firstEntry = entries.min(by: { $0.date < $1.date }) else {
            return .unavailable
        }
        let lastEntryDate = entries.map(\.date).max() ?? firstEntry.date
        let lastVisibleDate = max(now, lastEntryDate)
        let firstHour = calendar.dateInterval(of: .hour, for: firstEntry.date)?.start ?? firstEntry.date
        let lastHour = calendar.dateInterval(of: .hour, for: lastVisibleDate)?.start ?? lastVisibleDate
        let firstDay = calendar.startOfDay(for: firstEntry.date)
        let lastDay = calendar.startOfDay(for: lastVisibleDate)
        let hourStarts = bucketStarts(.hour, from: firstHour, through: lastHour, calendar: calendar)
        let dayStarts = bucketStarts(.day, from: firstDay, through: lastDay, calendar: calendar)
        var hourlyTotals = Dictionary(uniqueKeysWithValues: hourStarts.map { ($0, Int64(0)) })
        var dailyTotals = Dictionary(uniqueKeysWithValues: dayStarts.map { ($0, Int64(0)) })

        for entry in entries {
            if entry.date >= firstHour,
               let bucket = calendar.dateInterval(of: .hour, for: entry.date)?.start,
               hourlyTotals[bucket] != nil
            {
                hourlyTotals[bucket, default: 0] += entry.tokens
            }
            if entry.date >= firstDay {
                let bucket = calendar.startOfDay(for: entry.date)
                if dailyTotals[bucket] != nil {
                    dailyTotals[bucket, default: 0] += entry.tokens
                }
            }
        }

        return CodexTokenUsage(
            hourly: hourStarts.map { .init(start: $0, tokens: hourlyTotals[$0, default: 0]) },
            daily: dayStarts.map { .init(start: $0, tokens: dailyTotals[$0, default: 0]) },
            updatedAt: now,
            isAvailable: true
        )
    }

    static func bucketStarts(
        _ component: Calendar.Component,
        from first: Date,
        through last: Date,
        calendar: Calendar
    ) -> [Date] {
        var result = [Date]()
        var cursor = first
        while cursor <= last {
            result.append(cursor)
            guard let next = calendar.date(byAdding: component, value: 1, to: cursor), next > cursor else {
                break
            }
            cursor = next
        }
        return result
    }
}

private enum ProcessCodexReader {
    /// Hard budget for spawning app-server + reading rate limits (avoids stuck refresh).
    private static let queryTimeoutSeconds: TimeInterval = 8

    static func read() async -> UsageSnapshot {
        await withCheckedContinuation { continuation in
            DispatchQueue.global(qos: .userInitiated).async {
                continuation.resume(returning: querySynchronously())
            }
        }
    }

    /// Blocking stdio handshake with a hard deadline. Does not rely on
    /// `readabilityHandler` (which can stall when no RunLoop is spinning).
    private static func querySynchronously() -> UsageSnapshot {
        let process = Process()
        let bundledCodex = "/Applications/ChatGPT.app/Contents/Resources/codex"
        let packagedCodex = "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex"
        let configuredCodex = ProcessInfo.processInfo.environment["CODEX_CLI_PATH"]
        let executable = [configuredCodex, packagedCodex, bundledCodex]
            .compactMap { $0 }
            .first(where: { FileManager.default.isExecutableFile(atPath: $0) })
        if let executable {
            process.executableURL = URL(fileURLWithPath: executable)
            process.arguments = ["app-server", "--listen", "stdio://"]
        } else {
            process.executableURL = URL(fileURLWithPath: "/usr/bin/env")
            process.arguments = ["codex", "app-server", "--listen", "stdio://"]
        }

        let input = Pipe()
        let output = Pipe()
        process.standardInput = input
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice

        do {
            try process.run()
        } catch {
            return .unavailable(source: "codex-app-server")
        }

        let initialize = "{\"id\":1,\"method\":\"initialize\",\"params\":{\"clientInfo\":{\"name\":\"winplate\",\"version\":\"1.0\"},\"capabilities\":{\"experimentalApi\":true}}}\n"
        input.fileHandleForWriting.write(Data(initialize.utf8))

        let state = CodexReadState()
        let deadline = Date().addingTimeInterval(queryTimeoutSeconds)
        var sentRateLimitsRequest = false
        var result: UsageSnapshot?

        while Date() < deadline, result == nil, process.isRunning {
            let data = output.fileHandleForReading.availableData
            if data.isEmpty {
                Thread.sleep(forTimeInterval: 0.03)
                continue
            }
            for line in state.appendAndReadLines(data) {
                guard
                    let object = try? JSONSerialization.jsonObject(with: line) as? [String: Any],
                    let id = object["id"] as? Int
                else { continue }
                if id == 1, !sentRateLimitsRequest {
                    sentRateLimitsRequest = true
                    let followUp = "{\"method\":\"initialized\"}\n{\"id\":2,\"method\":\"account/rateLimits/read\",\"params\":{}}\n"
                    input.fileHandleForWriting.write(Data(followUp.utf8))
                } else if id == 2 {
                    result = CodexRateLimitsParser.snapshot(from: object)
                }
            }
        }

        if process.isRunning {
            process.terminate()
        }
        process.waitUntilExit()
        // Drain any final bytes that arrived after terminate.
        if result == nil {
            let tail = output.fileHandleForReading.readDataToEndOfFile()
            for line in state.appendAndReadLines(tail) {
                guard
                    let object = try? JSONSerialization.jsonObject(with: line) as? [String: Any],
                    let id = object["id"] as? Int,
                    id == 2
                else { continue }
                result = CodexRateLimitsParser.snapshot(from: object)
            }
        }
        return result ?? .unavailable(source: "codex-app-server")
    }
}

/// Classifies Codex `account/rateLimits/read` windows by `windowDurationMins`.
/// As of 2026-08, Plus plans expose a single primary window of 10080 minutes (7d);
/// the old ~5h primary + 7d secondary pair is no longer present (`secondary: null`).
enum CodexRateLimitsParser {
    private static let source = "codex-app-server"
    /// Treat windows ≤ 12h as session/5h-style; ≥ 1 day as weekly/7d-style.
    private static let sessionWindowMaxMins = 12 * 60
    private static let weeklyWindowMinMins = 24 * 60

    static func snapshot(from response: [String: Any], now: Date = Date()) -> UsageSnapshot {
        guard
            let result = response["result"] as? [String: Any],
            let rates = (result["rateLimitsByLimitId"] as? [String: Any])?["codex"] as? [String: Any]
                ?? result["rateLimits"] as? [String: Any]
        else {
            return .unavailable(source: source)
        }

        let primary = rawWindow(rates["primary"], now: now)
        let secondary = rawWindow(rates["secondary"], now: now)

        var fiveHour: UsageWindow?
        var sevenDay: UsageWindow?
        for (candidate, key) in [(primary, "primary"), (secondary, "secondary")] {
            guard let candidate else { continue }
            if candidate.durationMins > 0 {
                if candidate.durationMins <= Double(sessionWindowMaxMins) {
                    fiveHour = candidate.window
                } else if candidate.durationMins >= Double(weeklyWindowMinMins) {
                    sevenDay = candidate.window
                } else if sevenDay == nil {
                    sevenDay = candidate.window
                } else if fiveHour == nil {
                    fiveHour = candidate.window
                }
            } else if key == "primary" {
                // Legacy payloads without duration: primary ≈ session/5h.
                fiveHour = candidate.window
            } else {
                // Legacy payloads without duration: secondary ≈ weekly/7d.
                sevenDay = candidate.window
            }
        }

        // Prefer weekly remaining as the headline metric when present.
        let display = sevenDay ?? fiveHour
        guard let display, display.remainingPct != nil else {
            return .unavailable(source: source)
        }
        return UsageSnapshot(
            source: source,
            status: "Normal",
            remainingPct: display.remainingPct,
            resetText: display.resetText,
            windows: UsageWindows(fiveHour: fiveHour, sevenDay: sevenDay),
            balances: []
        )
    }

    private struct RawWindow {
        let window: UsageWindow
        let durationMins: Double
    }

    private static func rawWindow(_ value: Any?, now: Date) -> RawWindow? {
        guard let object = value as? [String: Any] else { return nil }
        guard let used = doubleValue(object["usedPercent"]) else { return nil }
        let remaining = max(0, min(100, 100 - used))
        let reset = doubleValue(object["resetsAt"]).map { formatRemaining($0, now: now) }
        let duration = doubleValue(object["windowDurationMins"]) ?? 0
        return RawWindow(
            window: UsageWindow(remainingPct: remaining, resetText: reset),
            durationMins: duration
        )
    }

    private static func doubleValue(_ value: Any?) -> Double? {
        switch value {
        case let number as Double: return number
        case let number as Int: return Double(number)
        case let number as NSNumber: return number.doubleValue
        case let text as String: return Double(text)
        default: return nil
        }
    }

    private static func formatRemaining(_ timestamp: Double, now: Date) -> String {
        let minutes = max(0, Int((timestamp - now.timeIntervalSince1970).rounded(.up) / 60))
        let days = minutes / 1_440
        let hours = (minutes % 1_440) / 60
        let remainder = minutes % 60
        if days > 0 { return hours > 0 ? "\(days)d \(hours)h" : "\(days)d" }
        if hours > 0 { return remainder > 0 ? "\(hours)h \(remainder)m" : "\(hours)h" }
        return "\(remainder)m"
    }
}

private final class CodexReadState: @unchecked Sendable {
    private let lock = NSLock()
    private var buffer = Data()
    private var completed = false

    func claimCompletion() -> Bool {
        lock.lock(); defer { lock.unlock() }
        guard !completed else { return false }
        completed = true
        return true
    }

    func appendAndReadLines(_ data: Data) -> [Data] {
        lock.lock(); defer { lock.unlock() }
        buffer.append(data)
        var lines = [Data]()
        while let range = buffer.range(of: Data([10])) {
            lines.append(buffer.subdata(in: buffer.startIndex..<range.lowerBound))
            buffer.removeSubrange(buffer.startIndex...range.lowerBound)
        }
        return lines
    }
}

struct DeepSeekConfiguration: Sendable {
    let apiKey: String?
    let baseURL: String
}

// MARK: - Antigravity (agy -p "/usage" --output-format json + local transcript tokens)

actor AntigravityUsageClient {
    private var cached: (UsageSnapshot, Date)?

    func read(force: Bool) async -> ResultValue<UsageSnapshot> {
        if !force, let cached, Date().timeIntervalSince(cached.1) < 900 {
            // In-TTL reuse is still live. Cached is only for failed-fetch fallback.
            return .init(value: cached.0, error: nil)
        }
        let usage = await ProcessAntigravityUsageReader.read()
        if usage.status == "Normal" {
            cached = (usage, Date())
            return .init(value: usage, error: nil)
        }
        if usage.status == "Unconfigured" {
            return .init(value: usage, error: "Antigravity 未登录或未安装 agy CLI")
        }
        // Preserve last good snapshot when a forced refresh times out / fails.
        if let cached, cached.0.isAvailable {
            return .init(value: cached.0.markingCached(), error: "Antigravity 用量暂时不可用")
        }
        return .init(value: usage, error: "Antigravity 用量不可用")
    }
}

actor AntigravityTokenUsageClient {
    private var cached: (CodexTokenUsage, Date)?

    func read(force: Bool) async -> ResultValue<CodexTokenUsage> {
        if !force, let cached, Date().timeIntervalSince(cached.1) < 60 {
            return .init(value: cached.0, error: nil)
        }
        let usage = await AntigravityTokenUsageReader.read()
        if usage.isAvailable {
            cached = (usage, Date())
        }
        return .init(value: usage, error: nil)
    }
}

/// Reads Antigravity token trends from local `~/.gemini/antigravity/brain/*/.system_generated/logs/transcript.jsonl`.
enum AntigravityTokenUsageReader {
    private static let historyHorizonDays = 30
    private static let readTimeoutSeconds: TimeInterval = 4
    private static let maxFiles = 48

    static func read(now: Date = Date(), calendar: Calendar = .current) async -> CodexTokenUsage {
        await withCheckedContinuation { continuation in
            DispatchQueue.global(qos: .utility).async {
                continuation.resume(returning: readSynchronously(now: now, calendar: calendar))
            }
        }
    }

    private static func readSynchronously(now: Date, calendar: Calendar) -> CodexTokenUsage {
        let earliestDay = calendar.date(
            byAdding: .day,
            value: -historyHorizonDays,
            to: calendar.startOfDay(for: now)
        ) ?? now.addingTimeInterval(-TimeInterval(historyHorizonDays) * 86_400)
        let files = transcriptURLs(modifiedAfter: earliestDay)
        guard !files.isEmpty else { return .unavailable }

        let deadline = Date().addingTimeInterval(readTimeoutSeconds)
        var lines = [String]()
        var anyReadable = false
        for file in files.prefix(maxFiles) {
            if Date() >= deadline { break }
            guard let handle = try? FileHandle(forReadingFrom: file) else { continue }
            defer { try? handle.close() }
            anyReadable = true
            var buffer = Data()
            while Date() < deadline, let chunk = try? handle.read(upToCount: 64 * 1024), !chunk.isEmpty {
                buffer.append(chunk)
                while let range = buffer.range(of: Data([0x0A])) {
                    let lineData = buffer.subdata(in: buffer.startIndex..<range.lowerBound)
                    buffer.removeSubrange(buffer.startIndex..<range.upperBound)
                    if let line = String(data: lineData, encoding: .utf8), !line.isEmpty {
                        lines.append(line)
                    }
                }
            }
            if !buffer.isEmpty, let line = String(data: buffer, encoding: .utf8), !line.isEmpty {
                lines.append(line)
            }
        }
        guard anyReadable else { return .unavailable }
        return parse(lines: lines, cutoff: earliestDay, now: now, calendar: calendar)
    }

    /// Parses Antigravity `transcript.jsonl` lines and sums `input_tokens + cache_read_tokens + output_tokens`.
    static func parse(
        lines: [String],
        cutoff: Date = .distantPast,
        now: Date,
        calendar: Calendar = .current
    ) -> CodexTokenUsage {
        var entries = [AgentTokenUsageAggregator.Entry]()
        for line in lines {
            guard line.contains("input_tokens") || line.contains("output_tokens") || line.contains("total_tokens"),
                  let data = line.data(using: .utf8),
                  let root = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
            else { continue }

            guard let date = parseTimestamp(root["created_at"] ?? root["timestamp"]),
                  date >= cutoff
            else { continue }

            let total: Int64
            if let explicit = nonNegativeInt64(root["total_tokens"]) {
                total = explicit
            } else {
                total = (nonNegativeInt64(root["input_tokens"]) ?? 0)
                    + (nonNegativeInt64(root["cache_read_tokens"]) ?? 0)
                    + (nonNegativeInt64(root["output_tokens"]) ?? 0)
            }
            guard total > 0 else { continue }
            entries.append(.init(date: date, tokens: total))
        }
        return AgentTokenUsageAggregator.aggregate(entries: entries, now: now, calendar: calendar)
    }

    private static func nonNegativeInt64(_ value: Any?) -> Int64? {
        let parsed: Int64?
        switch value {
        case let number as Int64: parsed = number
        case let number as Int: parsed = Int64(number)
        case let number as Double where number.isFinite: parsed = Int64(number)
        case let number as NSNumber: parsed = number.int64Value
        case let text as String: parsed = Int64(text.trimmingCharacters(in: .whitespacesAndNewlines))
        default: parsed = nil
        }
        guard let parsed, parsed >= 0 else { return nil }
        return parsed
    }

    private static func parseTimestamp(_ value: Any?) -> Date? {
        if let text = value as? String {
            return ProcessAntigravityUsageReader.parseISODate(text)
        }
        if let number = value as? Double, number.isFinite {
            return Date(timeIntervalSince1970: number > 1e12 ? number / 1000 : number)
        }
        if let number = value as? Int {
            let seconds = Double(number)
            return Date(timeIntervalSince1970: seconds > 1e12 ? seconds / 1000 : seconds)
        }
        return nil
    }

    private static func transcriptURLs(
        modifiedAfter: Date,
        home: URL = FileManager.default.homeDirectoryForCurrentUser
    ) -> [URL] {
        let root: URL
        if let custom = ProcessInfo.processInfo.environment["ANTIGRAVITY_HOME"],
           !custom.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            root = URL(fileURLWithPath: custom, isDirectory: true)
        } else {
            root = home.appendingPathComponent(".gemini/antigravity", isDirectory: true)
        }
        let brainRoot = root.appendingPathComponent("brain", isDirectory: true)
        guard let children = try? FileManager.default.contentsOfDirectory(
            at: brainRoot,
            includingPropertiesForKeys: [.isDirectoryKey],
            options: [.skipsHiddenFiles]
        ) else { return [] }

        var files = [(url: URL, modified: Date)]()
        for dir in children {
            let candidate = dir
                .appendingPathComponent(".system_generated", isDirectory: true)
                .appendingPathComponent("logs", isDirectory: true)
                .appendingPathComponent("transcript.jsonl")
            guard let values = try? candidate.resourceValues(forKeys: [.isRegularFileKey, .contentModificationDateKey]),
                  values.isRegularFile == true
            else { continue }
            let modified = values.contentModificationDate ?? .distantPast
            if modified >= modifiedAfter {
                files.append((candidate, modified))
            }
        }
        return files.sorted { $0.modified > $1.modified }.map(\.url)
    }
}

/// Reads Antigravity quota via `agy -p "/usage" --output-format json`.
enum ProcessAntigravityUsageReader {
    static let source = "antigravity-cli"

    static func read() async -> UsageSnapshot {
        await withCheckedContinuation { continuation in
            DispatchQueue.global(qos: .utility).async {
                continuation.resume(returning: readSynchronously())
            }
        }
    }

    private static func readSynchronously(now: Date = Date()) -> UsageSnapshot {
        guard let executable = resolveExecutable() else {
            return .unconfigured(source: source)
        }

        let process = Process()
        let stdoutPipe = Pipe()
        let stderrPipe = Pipe()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = ["-p", "/usage", "--output-format", "json"]
        process.currentDirectoryURL = FileManager.default.homeDirectoryForCurrentUser
        process.standardOutput = stdoutPipe
        process.standardError = stderrPipe

        var stdoutData = Data()
        var stderrData = Data()
        do {
            try process.run()
            let readGroup = DispatchGroup()
            readGroup.enter()
            DispatchQueue.global(qos: .utility).async {
                stdoutData = stdoutPipe.fileHandleForReading.readDataToEndOfFile()
                readGroup.leave()
            }
            readGroup.enter()
            DispatchQueue.global(qos: .utility).async {
                stderrData = stderrPipe.fileHandleForReading.readDataToEndOfFile()
                readGroup.leave()
            }

            let deadline = Date().addingTimeInterval(10)
            while process.isRunning && Date() < deadline {
                Thread.sleep(forTimeInterval: 0.05)
            }
            if process.isRunning {
                process.terminate()
                process.waitUntilExit()
                return .unavailable(source: source)
            }
            process.waitUntilExit()
            readGroup.wait()
        } catch {
            return .unavailable(source: source)
        }

        if process.terminationStatus == 2 {
            return .unconfigured(source: source)
        }
        if process.terminationStatus != 0 && stdoutData.isEmpty {
            let errText = String(data: stderrData, encoding: .utf8) ?? ""
            if errText.localizedCaseInsensitiveContains("auth")
                || errText.localizedCaseInsensitiveContains("login")
                || errText.localizedCaseInsensitiveContains("sign in") {
                return .unconfigured(source: source)
            }
            return .unavailable(source: source)
        }
        return parseUsage(stdoutData, now: now)
    }

    static func resolveExecutable(
        home: URL = FileManager.default.homeDirectoryForCurrentUser,
        environment: [String: String] = ProcessInfo.processInfo.environment
    ) -> String? {
        var candidates = [String]()
        if let configured = environment["AGY_CLI_PATH"]?.trimmingCharacters(in: .whitespacesAndNewlines),
           !configured.isEmpty {
            candidates.append(configured)
        }
        if let pathEnv = environment["PATH"] {
            for dir in pathEnv.split(separator: ":") where !dir.isEmpty {
                candidates.append(String(dir) + "/agy")
            }
        }
        candidates.append(contentsOf: [
            home.appendingPathComponent(".local/bin/agy").path,
            "/opt/homebrew/bin/agy",
            "/usr/local/bin/agy",
        ])
        return candidates.first(where: FileManager.default.isExecutableFile(atPath:))
    }

    static func parseUsage(_ data: Data, now: Date = Date(), sourceName: String = source) -> UsageSnapshot {
        guard let root = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            if let text = String(data: data, encoding: .utf8) {
                return parseUsageText(text, now: now, sourceName: sourceName)
            }
            return .unavailable(source: sourceName)
        }

        if let status = root["status"] as? String, status.uppercased() != "SUCCESS" {
            let errorMessage = (root["error"] as? String) ?? (root["response"] as? String) ?? ""
            if errorMessage.localizedCaseInsensitiveContains("auth")
                || errorMessage.localizedCaseInsensitiveContains("api key")
                || errorMessage.localizedCaseInsensitiveContains("sign in") {
                return .unconfigured(source: sourceName)
            }
            return .unavailable(source: sourceName)
        }

        let commandData = (root["command"] as? [String: Any])?["data"] as? [String: Any]
        let rawGroups = (commandData?["groups"] as? [[String: Any]])
            ?? ((root["data"] as? [String: Any])?["groups"] as? [[String: Any]])
            ?? (root["groups"] as? [[String: Any]])

        guard let rawGroups else {
            if let responseText = root["response"] as? String, !responseText.isEmpty {
                return parseUsageText(responseText, now: now, sourceName: sourceName)
            }
            return .unavailable(source: sourceName)
        }

        var selectedWeekly: UsageWindow?
        var selectedFiveHour: UsageWindow?
        var fallbackWeekly: UsageWindow?
        var fallbackFiveHour: UsageWindow?

        for group in rawGroups {
            let groupName = (group["name"] as? String) ?? ""
            let isGemini = groupName.localizedCaseInsensitiveContains("gemini")
            let buckets = (group["buckets"] as? [[String: Any]]) ?? []
            var groupWeekly: UsageWindow?
            var groupFiveHour: UsageWindow?

            for bucket in buckets {
                if (bucket["disabled"] as? Bool) == true { continue }
                guard let pct = remainingPercent(from: bucket) else { continue }
                let reset = formatPeriodEnd(
                    (bucket["reset_time"] as? String) ?? (bucket["resetTime"] as? String),
                    now: now
                )
                let windowObj = UsageWindow(remainingPct: pct, resetText: reset)
                let kind = ((bucket["window"] as? String) ?? "").lowercased()
                let id = ((bucket["id"] as? String) ?? "").lowercased()
                let name = ((bucket["name"] as? String) ?? "").lowercased()

                if kind == "weekly" || id.contains("weekly") || name.contains("weekly") {
                    if groupWeekly == nil { groupWeekly = windowObj }
                } else if kind == "5h" || id.contains("5h") || name.contains("five hour") {
                    if groupFiveHour == nil { groupFiveHour = windowObj }
                }
            }

            if isGemini {
                selectedWeekly = groupWeekly
                selectedFiveHour = groupFiveHour
                break
            }
            if fallbackWeekly == nil && fallbackFiveHour == nil && (groupWeekly != nil || groupFiveHour != nil) {
                fallbackWeekly = groupWeekly
                fallbackFiveHour = groupFiveHour
            }
        }

        let weekly = selectedWeekly ?? fallbackWeekly
        let fiveHour = selectedFiveHour ?? fallbackFiveHour
        guard let primary = weekly ?? fiveHour else {
            return .unavailable(source: sourceName)
        }

        return UsageSnapshot(
            source: sourceName,
            status: "Normal",
            remainingPct: primary.remainingPct,
            resetText: primary.resetText,
            windows: UsageWindows(fiveHour: fiveHour, sevenDay: weekly),
            balances: []
        )
    }

    static func parseUsageText(_ text: String, now: Date = Date(), sourceName: String = source) -> UsageSnapshot {
        var weekly: UsageWindow?
        var fiveHour: UsageWindow?
        for rawLine in text.split(whereSeparator: \.isNewline) {
            let parts = rawLine.split(separator: "\t", omittingEmptySubsequences: false).map {
                String($0).trimmingCharacters(in: .whitespacesAndNewlines)
            }
            guard parts.count >= 3 else { continue }
            let groupName = parts[0]
            let bucketName = parts[1]
            let valueText = parts[2]
            if valueText.caseInsensitiveCompare("disabled") == .orderedSame { continue }
            let cleaned = valueText.replacingOccurrences(of: "%", with: "").trimmingCharacters(in: .whitespaces)
            guard let rawPct = Double(cleaned), rawPct.isFinite else { continue }
            let pct = max(0, min(100, rawPct.rounded()))
            let reset = parts.count >= 4 ? formatPeriodEnd(parts[3], now: now) : nil
            let isGemini = groupName.localizedCaseInsensitiveContains("gemini")
            let windowObj = UsageWindow(remainingPct: pct, resetText: reset)
            if bucketName.localizedCaseInsensitiveContains("weekly") {
                if isGemini || weekly == nil { weekly = windowObj }
            } else if bucketName.localizedCaseInsensitiveContains("five hour") || bucketName.localizedCaseInsensitiveContains("5h") {
                if isGemini || fiveHour == nil { fiveHour = windowObj }
            }
        }
        guard let primary = weekly ?? fiveHour else {
            return .unavailable(source: sourceName)
        }
        return UsageSnapshot(
            source: sourceName,
            status: "Normal",
            remainingPct: primary.remainingPct,
            resetText: primary.resetText,
            windows: UsageWindows(fiveHour: fiveHour, sevenDay: weekly),
            balances: []
        )
    }

    private static func remainingPercent(from bucket: [String: Any]) -> Double? {
        if let fraction = bucket["remaining_fraction"] as? Double, fraction.isFinite {
            return max(0, min(100, (fraction * 100).rounded()))
        }
        if let fraction = bucket["remaining_fraction"] as? Int {
            return max(0, min(100, Double(fraction * 100)))
        }
        if let pct = bucket["remainingPct"] as? Double, pct.isFinite {
            return max(0, min(100, pct.rounded()))
        }
        if let pct = bucket["remainingPct"] as? Int {
            return max(0, min(100, Double(pct)))
        }
        return nil
    }

    static func formatPeriodEnd(_ iso: String?, now: Date = Date()) -> String? {
        guard let iso, !iso.isEmpty, let end = parseISODate(iso) else { return nil }
        let minutes = max(0, Int((end.timeIntervalSince(now) / 60).rounded(.up)))
        let days = minutes / 1_440
        let hours = (minutes % 1_440) / 60
        let remainder = minutes % 60
        if days > 0 { return hours > 0 ? "\(days)d \(hours)h" : "\(days)d" }
        if hours > 0 { return remainder > 0 ? "\(hours)h \(remainder)m" : "\(hours)h" }
        return "\(remainder)m"
    }

    static func parseISODate(_ value: String) -> Date? {
        let fractional = ISO8601DateFormatter()
        fractional.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if let date = fractional.date(from: value) { return date }
        let plain = ISO8601DateFormatter()
        plain.formatOptions = [.withInternetDateTime]
        return plain.date(from: value)
    }
}

@MainActor
final class AppSettingsStore: ObservableObject {
    @Published var menuBarEnabled: Bool { didSet { defaults.set(menuBarEnabled, forKey: "menuBarEnabled") } }
    @Published var launchAtLogin: Bool { didSet { defaults.set(launchAtLogin, forKey: "launchAtLogin") } }
    @Published var appearanceTheme: AppearanceTheme {
        didSet {
            guard oldValue != appearanceTheme else { return }
            defaults.set(appearanceTheme.rawValue, forKey: "appearanceTheme")
            AppearanceTheme.apply(appearanceTheme)
        }
    }
    @Published var deepSeekBaseURL: String { didSet { defaults.set(deepSeekBaseURL, forKey: "deepSeekBaseURL") } }
    @Published var deepSeekAPIKey: String? { didSet { if !isLoadingSensitiveValues, oldValue != deepSeekAPIKey { saveSensitiveValues() } } }
    @Published var weatherAPIKey: String? { didSet { if !isLoadingSensitiveValues, oldValue != weatherAPIKey { saveSensitiveValues() } } }
    @Published var weatherProjectID: String? { didSet { if !isLoadingSensitiveValues, oldValue != weatherProjectID { saveSensitiveValues() } } }
    @Published var weatherCredentialID: String? { didSet { if !isLoadingSensitiveValues, oldValue != weatherCredentialID { saveSensitiveValues() } } }
    @Published var weatherPrivateKey: String? { didSet { if !isLoadingSensitiveValues, oldValue != weatherPrivateKey { saveSensitiveValues() } } }
    @Published var weatherAPIHost: String { didSet { defaults.set(weatherAPIHost, forKey: "weatherAPIHost") } }
    @Published var qqMailAddress: String { didSet { defaults.set(qqMailAddress, forKey: "qqMailAddress") } }
    @Published var qqMailAuthCode: String? { didSet { if !isLoadingSensitiveValues, oldValue != qqMailAuthCode { saveSensitiveValues() } } }
    @Published var githubUsername: String { didSet { defaults.set(githubUsername, forKey: "githubUsername") } }
    @Published var githubToken: String? { didSet { if !isLoadingSensitiveValues, oldValue != githubToken { saveSensitiveValues() } } }
    private(set) var healthPeerPairingCode: String?
    private let defaults = UserDefaults.standard
    private var isLoadingSensitiveValues = false
    private var hasLoadedSensitiveValues = false

    init() {
        menuBarEnabled = defaults.object(forKey: "menuBarEnabled") as? Bool ?? true
        launchAtLogin = defaults.bool(forKey: "launchAtLogin")
        let storedTheme = defaults.string(forKey: "appearanceTheme") ?? AppearanceTheme.system.rawValue
        appearanceTheme = AppearanceTheme(rawValue: storedTheme) ?? .system
        deepSeekBaseURL = defaults.string(forKey: "deepSeekBaseURL") ?? "https://api.deepseek.com"
        deepSeekAPIKey = nil
        weatherAPIKey = nil
        weatherProjectID = nil
        weatherCredentialID = nil
        weatherPrivateKey = nil
        weatherAPIHost = defaults.string(forKey: "weatherAPIHost") ?? "devapi.qweather.com"
        qqMailAddress = defaults.string(forKey: "qqMailAddress") ?? ""
        qqMailAuthCode = nil
        githubUsername = defaults.string(forKey: "githubUsername") ?? "kibuouo"
        githubToken = nil
        healthPeerPairingCode = nil
        AppearanceTheme.apply(appearanceTheme)
    }

    func preloadSensitiveValuesAndPairingCode() -> String {
        if hasLoadedSensitiveValues, let existing = HealthPeerPairing.normalize(healthPeerPairingCode ?? "") {
            return existing
        }
        hasLoadedSensitiveValues = true
        isLoadingSensitiveValues = true
        let bundle = Keychain.loadSensitiveBundle()
        applySensitiveValues(bundle.values)
        healthPeerPairingCode = bundle.pairingCode
        isLoadingSensitiveValues = false
        return bundle.pairingCode
    }

    func applyAppearanceTheme() {
        AppearanceTheme.apply(appearanceTheme)
    }

    private func applySensitiveValues(_ values: SensitiveValues) {
        deepSeekAPIKey = values.deepSeekAPIKey
        weatherAPIKey = values.weatherAPIKey
        weatherProjectID = values.weatherProjectID
        weatherCredentialID = values.weatherCredentialID
        weatherPrivateKey = values.weatherPrivateKey
        qqMailAuthCode = values.qqMailAuthCode
        githubToken = values.githubToken
        healthPeerPairingCode = HealthPeerPairing.normalize(values.healthPeerPairingCode ?? "")
    }

    private func saveSensitiveValues() {
        Keychain.saveSensitiveValues(
            SensitiveValues(
                deepSeekAPIKey: deepSeekAPIKey,
                weatherAPIKey: weatherAPIKey,
                weatherProjectID: weatherProjectID,
                weatherCredentialID: weatherCredentialID,
                weatherPrivateKey: weatherPrivateKey,
                qqMailAuthCode: qqMailAuthCode,
                githubToken: githubToken,
                healthPeerPairingCode: healthPeerPairingCode
            )
        )
    }

    var hasGitHubToken: Bool {
        guard let githubToken else { return false }
        return !githubToken.isEmpty
    }

    var deepSeekConfiguration: DeepSeekConfiguration {
        DeepSeekConfiguration(apiKey: deepSeekAPIKey, baseURL: deepSeekBaseURL)
    }

    var hasWeatherAlertCredentials: Bool {
        SensitiveValues(
            weatherProjectID: weatherProjectID,
            weatherCredentialID: weatherCredentialID,
            weatherPrivateKey: weatherPrivateKey
        ).hasWeatherAlertCredentials
    }
}

struct SensitiveValues: Codable, Sendable, Equatable {
    var deepSeekAPIKey: String? = nil
    var weatherAPIKey: String? = nil
    var weatherProjectID: String? = nil
    var weatherCredentialID: String? = nil
    var weatherPrivateKey: String? = nil
    var qqMailAuthCode: String? = nil
    var githubToken: String? = nil
    var healthPeerPairingCode: String? = nil

    var hasValue: Bool {
        [deepSeekAPIKey, weatherAPIKey, weatherProjectID, weatherCredentialID, weatherPrivateKey, qqMailAuthCode, githubToken, healthPeerPairingCode].contains { value in
            !(value ?? "").isEmpty
        }
    }

    var hasWeatherAlertCredentials: Bool {
        [weatherProjectID, weatherCredentialID, weatherPrivateKey].allSatisfy { value in
            !(value ?? "").isEmpty
        }
    }

    mutating func fillMissing(from other: SensitiveValues) {
        if (deepSeekAPIKey ?? "").isEmpty { deepSeekAPIKey = other.deepSeekAPIKey }
        if (weatherAPIKey ?? "").isEmpty { weatherAPIKey = other.weatherAPIKey }
        if (weatherProjectID ?? "").isEmpty { weatherProjectID = other.weatherProjectID }
        if (weatherCredentialID ?? "").isEmpty { weatherCredentialID = other.weatherCredentialID }
        if (weatherPrivateKey ?? "").isEmpty { weatherPrivateKey = other.weatherPrivateKey }
        if (qqMailAuthCode ?? "").isEmpty { qqMailAuthCode = other.qqMailAuthCode }
        if (githubToken ?? "").isEmpty { githubToken = other.githubToken }
        if (healthPeerPairingCode ?? "").isEmpty { healthPeerPairingCode = other.healthPeerPairingCode }
    }
}

enum Keychain {
    private static let accessibility = kSecAttrAccessibleAfterFirstUnlock
    private static let service = "com.kiko.winplate"
    private static let sensitiveValuesAccount = "sensitive-values-v1"
    private static let leftoverAccounts = [
        "health-peer-pairing-v1",
        "qweather-api-key",
        "deepseek-api-key",
        "qq-mail-auth-code"
    ]

    struct SensitiveBundle {
        var values: SensitiveValues
        var pairingCode: String
    }

    static func loadSensitiveBundle() -> SensitiveBundle {
        // A new signing identity may need one approval for the consolidated
        // item instead of a separate prompt for each stored secret.
        let stored = decodeValues(from: readData(account: sensitiveValuesAccount, dataProtection: false, allowPrompt: true))
            ?? SensitiveValues()
        var values = stored
        values.fillMissing(from: decodeValues(from: readData(account: sensitiveValuesAccount, dataProtection: true, allowPrompt: false)) ?? SensitiveValues())
        absorbLeftovers(into: &values)

        let pairing = HealthPeerPairing.normalize(values.healthPeerPairingCode ?? "")
            ?? HealthPeerPairing.makeCode()
        values.healthPeerPairingCode = pairing
        let persisted = values == stored || saveSensitiveValues(values)
        if persisted {
            deleteAbsorbedLeftovers(for: values)
        }
        return SensitiveBundle(values: values, pairingCode: pairing)
    }

    @discardableResult
    static func saveSensitiveValues(_ values: SensitiveValues) -> Bool {
        guard values.hasValue, let data = try? JSONEncoder().encode(values) else { return false }
        return write(data: data, account: sensitiveValuesAccount, dataProtection: false, allowPrompt: false)
    }

    private static func query(
        account: String,
        dataProtection: Bool,
        allowPrompt: Bool,
        returningData: Bool = false
    ) -> [String: Any] {
        var query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account
        ]
        if dataProtection {
            query[kSecUseDataProtectionKeychain as String] = true
        }
        if returningData {
            query[kSecReturnData as String] = true
        }
        if !allowPrompt {
            let context = LAContext()
            context.interactionNotAllowed = true
            query[kSecUseAuthenticationContext as String] = context
        }
        return query
    }

    private static func absorbLeftovers(into values: inout SensitiveValues) {
        for account in leftoverAccounts {
            guard let raw = readString(account: account), !raw.isEmpty else { continue }
            applyLeftover(account, raw: raw, into: &values)
        }
    }

    private static func leftoverValue(in values: SensitiveValues, account: String) -> String? {
        switch account {
        case "qweather-api-key": return values.weatherAPIKey
        case "deepseek-api-key": return values.deepSeekAPIKey
        case "qq-mail-auth-code": return values.qqMailAuthCode
        case "health-peer-pairing-v1": return values.healthPeerPairingCode
        default: return nil
        }
    }

    private static func applyLeftover(_ account: String, raw: String, into values: inout SensitiveValues) {
        switch account {
        case "qweather-api-key":
            if (values.weatherAPIKey ?? "").isEmpty { values.weatherAPIKey = raw }
        case "deepseek-api-key":
            if (values.deepSeekAPIKey ?? "").isEmpty { values.deepSeekAPIKey = raw }
        case "qq-mail-auth-code":
            if (values.qqMailAuthCode ?? "").isEmpty { values.qqMailAuthCode = raw }
        case "health-peer-pairing-v1":
            if (values.healthPeerPairingCode ?? "").isEmpty {
                values.healthPeerPairingCode = HealthPeerPairing.normalize(raw)
            }
        default:
            break
        }
    }

    private static func deleteAbsorbedLeftovers(for values: SensitiveValues) {
        for account in leftoverAccounts where !(leftoverValue(in: values, account: account) ?? "").isEmpty {
            delete(account: account, dataProtection: false)
            delete(account: account, dataProtection: true)
        }
        delete(account: sensitiveValuesAccount, dataProtection: true)
    }

    private static func decodeValues(from data: Data?) -> SensitiveValues? {
        guard let data else { return nil }
        return try? JSONDecoder().decode(SensitiveValues.self, from: data)
    }

    private static func readString(account: String) -> String? {
        guard let data = readData(account: account, dataProtection: false, allowPrompt: false) else { return nil }
        return String(data: data, encoding: .utf8)
    }

    private static func readData(account: String, dataProtection: Bool, allowPrompt: Bool) -> Data? {
        let query = query(account: account, dataProtection: dataProtection, allowPrompt: allowPrompt, returningData: true)
        var result: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess, let data = result as? Data else {
            return nil
        }
        return data
    }

    @discardableResult
    private static func write(data: Data, account: String, dataProtection: Bool, allowPrompt: Bool) -> Bool {
        let query = query(account: account, dataProtection: dataProtection, allowPrompt: allowPrompt)
        let attributes: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: accessibility,
            kSecAttrLabel as String: "WinPlate"
        ]
        let updated = SecItemUpdate(query as CFDictionary, attributes as CFDictionary)
        if updated == errSecSuccess { return true }
        if updated != errSecItemNotFound {
            fputs("WinPlate keychain update failed: \(updated)\n", stderr)
            return false
        }
        var item = query
        item.merge(attributes) { _, new in new }
        let added = SecItemAdd(item as CFDictionary, nil)
        if added != errSecSuccess {
            fputs("WinPlate keychain save failed: \(added)\n", stderr)
            return false
        }
        return true
    }

    private static func delete(account: String, dataProtection: Bool) {
        var query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account
        ]
        if dataProtection {
            query[kSecUseDataProtectionKeychain as String] = true
        }
        let status = SecItemDelete(query as CFDictionary)
        if status == errSecSuccess || status == errSecItemNotFound { return }
        SecItemDelete(self.query(account: account, dataProtection: dataProtection, allowPrompt: false) as CFDictionary)
    }
}

final class LocalBackendSupervisor {
    private var process: Process?
    private var outputLog: FileHandle?
    func startIfAvailable(
        weatherAPIKey: String? = nil,
        weatherAPIHost: String? = nil,
        weatherProjectID: String? = nil,
        weatherCredentialID: String? = nil,
        weatherPrivateKey: String? = nil,
        qqMailAddress: String? = nil,
        qqMailAuthCode: String? = nil,
        githubToken: String? = nil,
        githubUsername: String? = nil
    ) {
        guard ProcessInfo.processInfo.environment["WINPLATE_SKIP_LOCAL_API"] != "1" else {
            fputs("WinPlate local API startup skipped by WINPLATE_SKIP_LOCAL_API\n", stderr)
            return
        }
        if process?.isRunning == true {
            process?.terminate()
            process?.waitUntilExit()
            process = nil
        }
        freeLocalAPIPort()
        guard let backend = Bundle.main.resourceURL?.appendingPathComponent(
            "LocalAPI",
            isDirectory: true
        ) else {
            fputs("WinPlate bundled local API resource directory not found\n", stderr)
            return
        }
        guard FileManager.default.fileExists(atPath: backend.path) else {
            fputs("WinPlate bundled local API not found at \(backend.path)\n", stderr)
            return
        }
        guard let pythonPackages = Bundle.main.resourceURL?.appendingPathComponent(
            "PythonPackages",
            isDirectory: true
        ), FileManager.default.fileExists(atPath: pythonPackages.path) else {
            fputs("WinPlate bundled Python packages not found\n", stderr)
            return
        }
        guard let python = Bundle.main.resourceURL?.appendingPathComponent(
            "PythonRuntime/bin/python3"
        ), FileManager.default.isExecutableFile(atPath: python.path) else {
            fputs("WinPlate bundled Python runtime not found\n", stderr)
            return
        }
        let process = Process()
        process.executableURL = python
        process.arguments = [
            "-B", "-m", "uvicorn", "winplate_local_api.main:api",
            "--host", "127.0.0.1", "--port", "8765"
        ]
        var environment = ProcessInfo.processInfo.environment
        environment["PYTHONDONTWRITEBYTECODE"] = "1"
        environment["PYTHONPATH"] = pythonPackages.path
        assign(&environment, "QWEATHER_API_KEY", weatherAPIKey)
        assign(&environment, "QWEATHER_API_HOST", weatherAPIHost)
        assign(&environment, "QWEATHER_PROJECT_ID", weatherProjectID)
        assign(&environment, "QWEATHER_CREDENTIAL_ID", weatherCredentialID)
        assign(&environment, "QWEATHER_PRIVATE_KEY", weatherPrivateKey)
        assign(&environment, "QQ_MAIL_ADDRESS", qqMailAddress)
        assign(&environment, "QQ_MAIL_AUTH_CODE", qqMailAuthCode)
        assign(&environment, "GITHUB_TOKEN", githubToken)
        assign(
            &environment,
            "WINPLATE_GITHUB_USERNAME",
            githubUsername?.trimmingCharacters(in: CharacterSet(charactersIn: "@"))
        )
        process.environment = environment
        process.currentDirectoryURL = backend
        outputLog?.closeFile()
        outputLog = localAPILogFile()
        process.standardOutput = outputLog
        process.standardError = outputLog
        do {
            try process.run()
            self.process = process
            Thread.sleep(forTimeInterval: 0.2)
            if !process.isRunning {
                fputs("WinPlate local API exited immediately after launch\n", stderr)
                self.process = nil
            }
        } catch {
            fputs("WinPlate local API failed to start: \(error)\n", stderr)
        }
    }

    private func freeLocalAPIPort() {
        let lsof = Process()
        lsof.executableURL = URL(fileURLWithPath: "/usr/sbin/lsof")
        lsof.arguments = ["-nP", "-iTCP:8765", "-sTCP:LISTEN", "-t"]
        let pipe = Pipe()
        lsof.standardOutput = pipe
        lsof.standardError = FileHandle.nullDevice
        do {
            try lsof.run()
            lsof.waitUntilExit()
            let output = String(data: pipe.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? ""
            let pids = output.split(whereSeparator: \.isNewline).compactMap { Int32($0.trimmingCharacters(in: .whitespaces)) }
            let current = ProcessInfo.processInfo.processIdentifier
            for pid in pids where pid > 1 && pid != current {
                kill(pid, SIGTERM)
            }
            if !pids.isEmpty {
                Thread.sleep(forTimeInterval: 0.2)
                for pid in pids where pid > 1 && pid != current {
                    kill(pid, SIGKILL)
                }
            }
        } catch {
            fputs("WinPlate could not free local API port 8765: \(error)\n", stderr)
        }
    }
    func restart(
        weatherAPIKey: String?,
        weatherAPIHost: String?,
        weatherProjectID: String? = nil,
        weatherCredentialID: String? = nil,
        weatherPrivateKey: String? = nil,
        qqMailAddress: String? = nil,
        qqMailAuthCode: String? = nil,
        githubToken: String? = nil,
        githubUsername: String? = nil
    ) {
        startIfAvailable(
            weatherAPIKey: weatherAPIKey,
            weatherAPIHost: weatherAPIHost,
            weatherProjectID: weatherProjectID,
            weatherCredentialID: weatherCredentialID,
            weatherPrivateKey: weatherPrivateKey,
            qqMailAddress: qqMailAddress,
            qqMailAuthCode: qqMailAuthCode,
            githubToken: githubToken,
            githubUsername: githubUsername
        )
    }
    func stop() {
        if process?.isRunning == true {
            process?.terminate()
            process?.waitUntilExit()
        }
        process = nil
        outputLog?.closeFile()
        outputLog = nil
    }

    private func assign(_ environment: inout [String: String], _ key: String, _ value: String?) {
        let trimmed = value?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if trimmed.isEmpty {
            environment.removeValue(forKey: key)
        } else {
            environment[key] = trimmed
        }
    }

    private func localAPILogFile() -> FileHandle? {
        guard let directory = FileManager.default.urls(
            for: .libraryDirectory,
            in: .userDomainMask
        ).first?.appendingPathComponent("Logs/WinPlate", isDirectory: true) else {
            return nil
        }
        do {
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            let file = directory.appendingPathComponent("local-api.log")
            if !FileManager.default.fileExists(atPath: file.path) {
                FileManager.default.createFile(atPath: file.path, contents: nil)
            }
            let handle = try FileHandle(forWritingTo: file)
            try handle.seekToEnd()
            return handle
        } catch {
            return nil
        }
    }
}
