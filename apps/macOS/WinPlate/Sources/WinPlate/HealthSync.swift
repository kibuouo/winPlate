import Combine
import CryptoKit
import Foundation
import MultipeerConnectivity
import OSLog

enum HealthRefreshReason: String, Codable, Equatable {
    case appLaunch
    case foregroundTimer
    case healthKitObserver
    case retry
    case manual
}

enum HealthPeerPairing {
    static func makeCode() -> String {
        String(format: "%06d", Int.random(in: 0...999_999))
    }

    static func normalize(_ value: String) -> String? {
        let digits = value.filter(\.isNumber)
        guard digits.count == 6 else { return nil }
        return digits
    }

    static func invitationContext(for code: String) -> Data {
        Data("winplate-health:\(code)".utf8)
    }

    static func discoveryToken(for code: String) -> String {
        SHA256.hash(data: Data(code.utf8)).prefix(8).map { String(format: "%02x", $0) }.joined()
    }

    static func matches(_ context: Data?, expectedCode: String?) -> Bool {
        guard let expectedCode, !expectedCode.isEmpty else { return false }
        return context == invitationContext(for: expectedCode)
    }
}

struct HealthSyncPayload: Codable, Equatable {
    static let currentSchemaVersion = 2

    let schemaVersion: Int
    let snapshotId: UUID
    let reason: HealthRefreshReason
    let sender: String
    let sentAt: Date
    let healthUpdatedAt: Date?
    let permissionGranted: Bool
    let heartRate: Double?
    let heartRateSampleAt: Date?
    let heartRateSamples: [HeartRateSample]
    let stepCount: Double?
    let stepCountSampleAt: Date?
    let activeEnergy: Double?
    let activeEnergySampleAt: Date?
    let desktopStatus: DesktopStatusSnapshot?

    init(
        schemaVersion: Int = currentSchemaVersion,
        snapshotId: UUID = UUID(),
        reason: HealthRefreshReason = .manual,
        sender: String,
        sentAt: Date,
        healthUpdatedAt: Date?,
        permissionGranted: Bool,
        heartRate: Double?,
        heartRateSampleAt: Date? = nil,
        heartRateSamples: [HeartRateSample] = [],
        stepCount: Double?,
        stepCountSampleAt: Date? = nil,
        activeEnergy: Double?,
        activeEnergySampleAt: Date? = nil,
        desktopStatus: DesktopStatusSnapshot? = nil
    ) {
        self.schemaVersion = schemaVersion
        self.snapshotId = snapshotId
        self.reason = reason
        self.sender = sender
        self.sentAt = sentAt
        self.healthUpdatedAt = healthUpdatedAt
        self.permissionGranted = permissionGranted
        self.heartRate = heartRate
        self.heartRateSampleAt = heartRateSampleAt
        self.heartRateSamples = heartRateSamples
        self.stepCount = stepCount
        self.stepCountSampleAt = stepCountSampleAt
        self.activeEnergy = activeEnergy
        self.activeEnergySampleAt = activeEnergySampleAt
        self.desktopStatus = desktopStatus
    }

    private enum CodingKeys: String, CodingKey {
        case schemaVersion
        case snapshotId
        case reason
        case sender
        case sentAt
        case healthUpdatedAt
        case permissionGranted
        case heartRate
        case heartRateSampleAt
        case heartRateSamples
        case stepCount
        case stepCountSampleAt
        case activeEnergy
        case activeEnergySampleAt
        case desktopStatus
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        schemaVersion = try container.decodeIfPresent(Int.self, forKey: .schemaVersion) ?? 1
        snapshotId = try container.decodeIfPresent(UUID.self, forKey: .snapshotId) ?? UUID()
        reason = try container.decodeIfPresent(HealthRefreshReason.self, forKey: .reason) ?? .manual
        sender = try container.decode(String.self, forKey: .sender)
        sentAt = try container.decode(Date.self, forKey: .sentAt)
        healthUpdatedAt = try container.decodeIfPresent(Date.self, forKey: .healthUpdatedAt)
        permissionGranted = try container.decode(Bool.self, forKey: .permissionGranted)
        heartRate = try container.decodeIfPresent(Double.self, forKey: .heartRate)
        heartRateSampleAt = try container.decodeIfPresent(Date.self, forKey: .heartRateSampleAt)
        heartRateSamples = try container.decodeIfPresent([HeartRateSample].self, forKey: .heartRateSamples) ?? []
        stepCount = try container.decodeIfPresent(Double.self, forKey: .stepCount)
        stepCountSampleAt = try container.decodeIfPresent(Date.self, forKey: .stepCountSampleAt)
        activeEnergy = try container.decodeIfPresent(Double.self, forKey: .activeEnergy)
        activeEnergySampleAt = try container.decodeIfPresent(Date.self, forKey: .activeEnergySampleAt)
        desktopStatus = try container.decodeIfPresent(DesktopStatusSnapshot.self, forKey: .desktopStatus)
    }

    var recordedHeartRatePoints: [HeartRateHistoryPoint] {
        var points = heartRateSamples.map { sample in
            HeartRateHistoryPoint(date: sample.sampleAt, bpm: sample.heartRate)
        }
        if let heartRate {
            points.append(
                HeartRateHistoryPoint(
                    date: heartRateSampleAt ?? healthUpdatedAt ?? sentAt,
                    bpm: heartRate
                )
            )
        }
        return points
    }
}

struct HeartRateSample: Codable, Equatable {
    let sampleAt: Date
    let heartRate: Double
}

struct DesktopStatusSnapshot: Codable, Equatable {
    static let currentSchemaVersion = 1

    let schemaVersion: Int
    let sender: String
    let sentAt: String
    let weather: DesktopWeatherSnapshot?
    let github: DesktopGitHubSnapshot?
    let mail: DesktopMailSnapshot?
    let codex: DesktopQuotaSnapshot?
    let antigravity: DesktopQuotaSnapshot?
    let deepSeek: DesktopBalanceSnapshot?

    static let empty = DesktopStatusSnapshot(
        sender: "",
        sentAt: "",
        weather: nil,
        github: nil,
        mail: nil,
        codex: nil,
        antigravity: nil,
        deepSeek: nil
    )

    init(
        schemaVersion: Int = currentSchemaVersion,
        sender: String,
        sentAt: String,
        weather: DesktopWeatherSnapshot?,
        github: DesktopGitHubSnapshot? = nil,
        mail: DesktopMailSnapshot? = nil,
        codex: DesktopQuotaSnapshot?,
        antigravity: DesktopQuotaSnapshot?,
        deepSeek: DesktopBalanceSnapshot?
    ) {
        self.schemaVersion = schemaVersion
        self.sender = sender
        self.sentAt = sentAt
        self.weather = weather
        self.github = github
        self.mail = mail
        self.codex = codex
        self.antigravity = antigravity
        self.deepSeek = deepSeek
    }

    private enum CodingKeys: String, CodingKey {
        case schemaVersion, sender, sentAt, weather, github, mail, codex, antigravity, deepSeek
    }

    private enum LegacyCodingKeys: String, CodingKey {
        case superGrok
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let legacyContainer = try decoder.container(keyedBy: LegacyCodingKeys.self)
        schemaVersion = try container.decodeIfPresent(Int.self, forKey: .schemaVersion) ?? Self.currentSchemaVersion
        sender = try container.decodeIfPresent(String.self, forKey: .sender) ?? ""
        sentAt = try container.decodeIfPresent(String.self, forKey: .sentAt) ?? ""
        weather = try container.decodeIfPresent(DesktopWeatherSnapshot.self, forKey: .weather)
        github = try container.decodeIfPresent(DesktopGitHubSnapshot.self, forKey: .github)
        mail = try container.decodeIfPresent(DesktopMailSnapshot.self, forKey: .mail)
        codex = try container.decodeIfPresent(DesktopQuotaSnapshot.self, forKey: .codex)
        antigravity = try container.decodeIfPresent(DesktopQuotaSnapshot.self, forKey: .antigravity)
            ?? legacyContainer.decodeIfPresent(DesktopQuotaSnapshot.self, forKey: .superGrok)
        deepSeek = try container.decodeIfPresent(DesktopBalanceSnapshot.self, forKey: .deepSeek)
    }

    var hasUsefulData: Bool {
        !sender.isEmpty
            || weather?.hasContent == true
            || github?.hasContent == true
            || mail != nil
            || codex != nil
            || antigravity != nil
            || deepSeek != nil
    }

    static func merging(_ incoming: DesktopStatusSnapshot?, onto existing: DesktopStatusSnapshot?) -> DesktopStatusSnapshot {
        switch (incoming, existing) {
        case (nil, nil):
            return .empty
        case (let incoming?, nil):
            return incoming
        case (nil, let existing?):
            return existing
        case (let incoming?, let existing?):
            return DesktopStatusSnapshot(
                schemaVersion: incoming.schemaVersion,
                sender: incoming.sender.isEmpty ? existing.sender : incoming.sender,
                sentAt: incoming.sentAt.isEmpty ? existing.sentAt : incoming.sentAt,
                weather: DesktopWeatherSnapshot.preferred(incoming.weather, existing: existing.weather),
                github: DesktopGitHubSnapshot.preferred(incoming.github, existing: existing.github),
                mail: DesktopMailSnapshot.preferred(incoming.mail, existing: existing.mail),
                codex: incoming.codex ?? existing.codex,
                antigravity: incoming.antigravity ?? existing.antigravity,
                deepSeek: incoming.deepSeek ?? existing.deepSeek
            )
        }
    }
}

struct DesktopWeatherSnapshot: Codable, Equatable {
    let source: String
    let location: String
    let condition: String
    let temperature: Double?
    let feelsLike: Double?
    let humidity: Int?
    let icon: String?
    let alerts: [DesktopWeatherAlert]

    init(
        source: String,
        location: String,
        condition: String,
        temperature: Double?,
        feelsLike: Double?,
        humidity: Int?,
        icon: String?,
        alerts: [DesktopWeatherAlert] = []
    ) {
        self.source = source
        self.location = location
        self.condition = condition
        self.temperature = temperature
        self.feelsLike = feelsLike
        self.humidity = humidity
        self.icon = icon
        self.alerts = alerts
    }

    private enum CodingKeys: String, CodingKey {
        case source, location, condition, temperature, feelsLike, humidity, icon, alerts
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        source = try container.decodeIfPresent(String.self, forKey: .source) ?? ""
        location = try container.decodeIfPresent(String.self, forKey: .location) ?? ""
        condition = try container.decodeIfPresent(String.self, forKey: .condition) ?? ""
        temperature = try container.decodeIfPresent(Double.self, forKey: .temperature)
        feelsLike = try container.decodeIfPresent(Double.self, forKey: .feelsLike)
        humidity = try container.decodeIfPresent(Int.self, forKey: .humidity)
        icon = try container.decodeIfPresent(String.self, forKey: .icon)
        alerts = try container.decodeIfPresent([DesktopWeatherAlert].self, forKey: .alerts) ?? []
    }

    var hasContent: Bool {
        !location.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || temperature != nil
    }

    static func preferred(_ incoming: DesktopWeatherSnapshot?, existing: DesktopWeatherSnapshot?) -> DesktopWeatherSnapshot? {
        if let incoming, incoming.hasContent { return incoming }
        return existing
    }
}

struct DesktopWeatherAlert: Codable, Equatable {
    let title: String
    let level: String
    let message: String
}

struct DesktopGitHubSnapshot: Codable, Equatable {
    let status: String
    let username: String
    let name: String
    let profileUrl: String
    let commitsThisMonth: Int?
    let streakDays: Int?
    let contributions30d: [Int]
    let project: String

    init(
        status: String,
        username: String,
        name: String,
        profileUrl: String,
        commitsThisMonth: Int?,
        streakDays: Int?,
        contributions30d: [Int] = [],
        project: String = ""
    ) {
        self.status = status
        self.username = username
        self.name = name
        self.profileUrl = profileUrl
        self.commitsThisMonth = commitsThisMonth
        self.streakDays = streakDays
        self.contributions30d = contributions30d
        self.project = project
    }

    private enum CodingKeys: String, CodingKey {
        case status, username, name, profileUrl, commitsThisMonth, streakDays, contributions30d, project
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        status = try container.decodeIfPresent(String.self, forKey: .status) ?? ""
        username = try container.decodeIfPresent(String.self, forKey: .username) ?? ""
        name = try container.decodeIfPresent(String.self, forKey: .name) ?? ""
        profileUrl = try container.decodeIfPresent(String.self, forKey: .profileUrl) ?? ""
        commitsThisMonth = try container.decodeIfPresent(Int.self, forKey: .commitsThisMonth)
        streakDays = try container.decodeIfPresent(Int.self, forKey: .streakDays)
        contributions30d = try container.decodeIfPresent([Int].self, forKey: .contributions30d) ?? []
        project = try container.decodeIfPresent(String.self, forKey: .project) ?? ""
    }

    var hasContent: Bool {
        !username.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    static func preferred(_ incoming: DesktopGitHubSnapshot?, existing: DesktopGitHubSnapshot?) -> DesktopGitHubSnapshot? {
        if let incoming, incoming.hasContent { return incoming }
        return existing
    }
}

struct DesktopMailSnapshot: Codable, Equatable {
    let status: String
    let unreadCount: Int

    init(status: String, unreadCount: Int) {
        self.status = status
        self.unreadCount = max(0, unreadCount)
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        status = try container.decodeIfPresent(String.self, forKey: .status) ?? "unavailable"
        unreadCount = max(0, try container.decodeIfPresent(Int.self, forKey: .unreadCount) ?? 0)
    }

    private enum CodingKeys: String, CodingKey {
        case status, unreadCount
    }

    var isLive: Bool {
        status.caseInsensitiveCompare("live") == .orderedSame
    }

    static func preferred(_ incoming: DesktopMailSnapshot?, existing: DesktopMailSnapshot?) -> DesktopMailSnapshot? {
        if let incoming {
            if incoming.isLive { return incoming }
            if existing?.isLive == true { return existing }
            return incoming
        }
        return existing
    }
}

struct DesktopQuotaSnapshot: Codable, Equatable {
    let status: String
    let remainingPct: Double?
    let resetText: String?
}

struct DesktopBalanceSnapshot: Codable, Equatable {
    let status: String
    let currency: String?
    let balance: String?
}

extension HealthSyncPayload {
    static let empty = HealthSyncPayload(
        schemaVersion: currentSchemaVersion,
        snapshotId: UUID(),
        reason: .appLaunch,
        sender: "",
        sentAt: .distantPast,
        healthUpdatedAt: nil,
        permissionGranted: false,
        heartRate: nil,
        stepCount: nil,
        activeEnergy: nil
    )
}

struct HeartRateHistoryPoint: Equatable, Identifiable {
    let date: Date
    let bpm: Double

    var id: Date { date }
}

enum HeartRateHistory {
    static let retention: TimeInterval = 7 * 24 * 60 * 60
    static let maximumPoints = 720

    static func appending(
        _ point: HeartRateHistoryPoint,
        to history: [HeartRateHistoryPoint],
        now: Date = Date()
    ) -> [HeartRateHistoryPoint] {
        merging([point], into: history, now: now)
    }

    static func merging(
        _ points: [HeartRateHistoryPoint],
        into history: [HeartRateHistoryPoint],
        now: Date = Date()
    ) -> [HeartRateHistoryPoint] {
        let cutoff = now.addingTimeInterval(-retention)
        var byDate: [Date: HeartRateHistoryPoint] = [:]
        for point in history where point.date >= cutoff && (30...300).contains(point.bpm) {
            byDate[point.date] = point
        }
        for point in points where point.date >= cutoff && (30...300).contains(point.bpm) {
            byDate[point.date] = point
        }
        return compacting(byDate.values.sorted { $0.date < $1.date })
    }

    static func compacting(
        _ points: [HeartRateHistoryPoint],
        limit: Int = maximumPoints
    ) -> [HeartRateHistoryPoint] {
        guard points.count > limit, limit > 1 else { return points }
        var compacted: [HeartRateHistoryPoint] = []
        compacted.reserveCapacity(limit)
        let lastIndex = points.count - 1
        for index in 0..<limit {
            let sourceIndex = index == limit - 1
                ? lastIndex
                : (index * lastIndex) / (limit - 1)
            let point = points[sourceIndex]
            if compacted.last?.date != point.date {
                compacted.append(point)
            }
        }
        return compacted
    }
}

enum HeartRateHistoryStore {
    private static let fileName = "health-heart-rate-history.json"

    static func defaultFileURL() -> URL? {
        FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)
            .first?
            .appendingPathComponent("WinPlate", isDirectory: true)
            .appendingPathComponent(fileName)
    }

    static func load(from url: URL? = defaultFileURL(), now: Date = Date()) -> [HeartRateHistoryPoint] {
        guard let url, let data = try? Data(contentsOf: url) else { return [] }
        guard let file = try? JSONDecoder().decode(File.self, from: data) else { return [] }
        return HeartRateHistory.merging(file.points.compactMap(\.point), into: [], now: now)
    }

    static func save(_ points: [HeartRateHistoryPoint], to url: URL? = defaultFileURL()) {
        guard let url else { return }
        do {
            try FileManager.default.createDirectory(
                at: url.deletingLastPathComponent(),
                withIntermediateDirectories: true
            )
            let encoder = JSONEncoder()
            encoder.outputFormatting = [.sortedKeys]
            try encoder.encode(File(points: points.map(Record.init))).write(to: url, options: .atomic)
        } catch {
            return
        }
    }

    private struct File: Codable {
        var points: [Record]
    }

    private struct Record: Codable {
        var sampleAt: TimeInterval
        var heartRate: Double

        init(_ point: HeartRateHistoryPoint) {
            sampleAt = point.date.timeIntervalSince1970
            heartRate = point.bpm
        }

        var point: HeartRateHistoryPoint? {
            guard (30...300).contains(heartRate) else { return nil }
            return HeartRateHistoryPoint(date: Date(timeIntervalSince1970: sampleAt), bpm: heartRate)
        }
    }
}

enum HealthPeerConnectionState: Equatable {
    case idle
    case searching
    case connecting
    case connected(String)
    case error(String)

    var title: String {
        switch self {
        case .idle: return "未启动"
        case .searching: return "搜索 iPhone"
        case .connecting: return "连接中"
        case .connected: return "已连接"
        case .error: return "通信异常"
        }
    }

    var detail: String {
        switch self {
        case .idle: return "等待健康通信服务启动"
        case .searching: return "请在 iPhone 输入本页配对码，并保持 WinPlate Health 打开"
        case .connecting: return "正在建立加密连接"
        case .connected(let peer): return "已连接到 \(peer)"
        case .error(let message): return message
        }
    }

    var symbolName: String {
        switch self {
        case .idle: return "pause.circle"
        case .searching: return "antenna.radiowaves.left.and.right"
        case .connecting: return "arrow.triangle.2.circlepath"
        case .connected: return "checkmark.circle.fill"
        case .error: return "exclamationmark.triangle.fill"
        }
    }

    var isConnected: Bool {
        if case .connected = self { return true }
        return false
    }
}

struct HealthPeerInvitationSchedule {
    static let timeout: TimeInterval = 15
    static let retryDelay: TimeInterval = 3
    private(set) var startedAt: TimeInterval?
    private(set) var retryAfter: TimeInterval = 0
    private(set) var consecutiveFailures = 0

    mutating func begin(at now: TimeInterval) -> Bool {
        guard startedAt == nil, now >= retryAfter else { return false }
        startedAt = now
        return true
    }

    mutating func failed(at now: TimeInterval) {
        startedAt = nil
        retryAfter = now + Self.retryDelay
        consecutiveFailures += 1
    }

    func hasTimedOut(at now: TimeInterval) -> Bool {
        guard let startedAt else { return false }
        return now - startedAt >= Self.timeout
    }

    func shouldRebuildSession(at now: TimeInterval) -> Bool {
        hasTimedOut(at: now) || (consecutiveFailures >= 2 && now >= retryAfter)
    }
}

final class HealthPeerLink: NSObject, ObservableObject {
    enum Role {
        case advertiser
        case browser
    }

    @Published private(set) var connectionState: HealthPeerConnectionState = .idle

    var onStateChange: ((HealthPeerConnectionState) -> Void)?
    var onPayload: ((HealthSyncPayload) -> Void)?
    var onPayloadSent: ((Date) -> Void)?

    private let role: Role
    private let serviceType = "winplate-health"
    private var session: MCSession
    private let peerID: MCPeerID
    private var pairingCode: String?
    private var advertiser: MCNearbyServiceAdvertiser?
    private var browser: MCNearbyServiceBrowser?
    private var nearbyPeers: [MCPeerID: [String: String]] = [:]
    private var inviteRetryWorkItem: DispatchWorkItem?
    private var invitationSchedule = HealthPeerInvitationSchedule()
    private var invitedPeer: MCPeerID?
    private var discoveryStartedAt: TimeInterval = 0
    private static let logger = Logger(subsystem: "com.kiko.winplate", category: "HealthPeerLink")

    init(role: Role, displayName: String, pairingCode: String? = nil) {
        self.role = role
        self.pairingCode = pairingCode
        self.peerID = MCPeerID(displayName: displayName)
        self.session = MCSession(
            peer: peerID,
            securityIdentity: nil,
            encryptionPreference: .required
        )
        super.init()
        session.delegate = self
    }

    func start() {
        guard advertiser == nil, browser == nil else { return }
        discoveryStartedAt = ProcessInfo.processInfo.systemUptime
        Self.logger.notice("Starting health peer discovery")

        switch role {
        case .advertiser:
            var discoveryInfo = ["role": "iphone", "schema": "2"]
            if let pairingCode, !pairingCode.isEmpty {
                discoveryInfo["pair"] = HealthPeerPairing.discoveryToken(for: pairingCode)
            }
            let advertiser = MCNearbyServiceAdvertiser(
                peer: peerID,
                discoveryInfo: discoveryInfo,
                serviceType: serviceType
            )
            advertiser.delegate = self
            self.advertiser = advertiser
            advertiser.startAdvertisingPeer()
        case .browser:
            let browser = MCNearbyServiceBrowser(peer: peerID, serviceType: serviceType)
            browser.delegate = self
            self.browser = browser
            browser.startBrowsingForPeers()
            scheduleInviteRetry()
        }

        publish(.searching)
    }

    func stop() {
        advertiser?.stopAdvertisingPeer()
        browser?.stopBrowsingForPeers()
        advertiser = nil
        browser = nil
        nearbyPeers.removeAll()
        inviteRetryWorkItem?.cancel()
        inviteRetryWorkItem = nil
        invitationSchedule = HealthPeerInvitationSchedule()
        invitedPeer = nil
        session.delegate = nil
        session.disconnect()
        session = MCSession(peer: peerID, securityIdentity: nil, encryptionPreference: .required)
        session.delegate = self
        publish(.idle)
    }

    private func inviteMatchingPeers() {
        guard role == .browser, let browser, let pairingCode, session.connectedPeers.isEmpty else { return }
        let expected = HealthPeerPairing.discoveryToken(for: pairingCode)
        let matches = nearbyPeers.filter { $0.value["role"] == "iphone" && $0.value["pair"] == expected }
        guard let peer = matches.keys.first,
              invitationSchedule.begin(at: ProcessInfo.processInfo.systemUptime) else { return }
        invitedPeer = peer
        publish(.connecting)
        browser.invitePeer(
            peer,
            to: session,
            withContext: HealthPeerPairing.invitationContext(for: pairingCode),
            timeout: 12
        )
    }

    private func scheduleInviteRetry() {
        inviteRetryWorkItem?.cancel()
        let work = DispatchWorkItem { [weak self] in
            guard let self, self.browser != nil, self.session.connectedPeers.isEmpty else { return }
            let now = ProcessInfo.processInfo.systemUptime
            let discoveryIsStale = self.nearbyPeers.isEmpty && now - self.discoveryStartedAt >= 30
            if self.invitationSchedule.shouldRebuildSession(at: now) || discoveryIsStale {
                Self.logger.notice("Rebuilding health peer session and discovery after failed recovery")
                self.stop()
                self.start()
                return
            }
            self.inviteMatchingPeers()
            self.scheduleInviteRetry()
        }
        inviteRetryWorkItem = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 2, execute: work)
    }

    func restartIfNeeded() {
        guard session.connectedPeers.isEmpty else { return }
        if advertiser != nil || browser != nil {
            // Activation must not interrupt discovery or an in-flight handshake.
            guard case .error = connectionState else { return }
            stop()
        }
        start()
    }

    func restartAfterWake() {
        Self.logger.notice("Rebuilding health peer session after system wake")
        stop()
        start()
    }

    func send(_ payload: HealthSyncPayload) {
        let peers = session.connectedPeers
        guard !peers.isEmpty else { return }

        do {
            let data = try JSONEncoder().encode(payload)
            try session.send(data, toPeers: peers, with: .reliable)
            let sentAt = Date()
            DispatchQueue.main.async { [weak self] in
                self?.onPayloadSent?(sentAt)
            }
        } catch {
            publish(.error("发送健康快照失败：\(error.localizedDescription)"))
        }
    }

    private func publish(_ state: HealthPeerConnectionState) {
        DispatchQueue.main.async { [weak self] in
            guard let self, self.connectionState != state else { return }
            self.connectionState = state
            self.onStateChange?(state)
        }
    }
}

extension HealthPeerLink: MCSessionDelegate {
    func session(_ session: MCSession, peer peerID: MCPeerID, didChange state: MCSessionState) {
        DispatchQueue.main.async { [weak self] in
            guard let self, session === self.session else { return }
            Self.logger.notice("Health peer connection state: \(state.rawValue, privacy: .public)")
            switch state {
            case .connecting:
                self.publish(.connecting)
            case .connected:
                self.invitationSchedule = HealthPeerInvitationSchedule()
                self.invitedPeer = nil
                self.inviteRetryWorkItem?.cancel()
                self.inviteRetryWorkItem = nil
                self.publish(.connected(peerID.displayName))
            case .notConnected:
                guard self.session.connectedPeers.isEmpty else { return }
                if self.invitedPeer == nil || self.invitedPeer == peerID {
                    self.invitedPeer = nil
                    self.invitationSchedule.failed(at: ProcessInfo.processInfo.systemUptime)
                }
                self.publish(.searching)
                if self.role == .browser { self.scheduleInviteRetry() }
            @unknown default:
                self.publish(.error("收到未知的设备连接状态"))
            }
        }
    }

    func session(_ session: MCSession, didReceive data: Data, fromPeer peerID: MCPeerID) {
        do {
            let payload = try JSONDecoder().decode(HealthSyncPayload.self, from: data)
            DispatchQueue.main.async { [weak self] in
                guard let self, session === self.session else { return }
                Self.logger.notice("Received valid health sync payload")
                self.onPayload?(payload)
            }
        } catch {
            if case .connected = connectionState { return }
            publish(.error("收到无法识别的健康数据"))
        }
    }

    func session(
        _ session: MCSession,
        didReceive stream: InputStream,
        withName streamName: String,
        fromPeer peerID: MCPeerID
    ) {}

    func session(
        _ session: MCSession,
        didStartReceivingResourceWithName resourceName: String,
        fromPeer peerID: MCPeerID,
        with progress: Progress
    ) {}

    func session(
        _ session: MCSession,
        didFinishReceivingResourceWithName resourceName: String,
        fromPeer peerID: MCPeerID,
        at localURL: URL?,
        withError error: Error?
    ) {}
}

extension HealthPeerLink: MCNearbyServiceAdvertiserDelegate {
    func advertiser(
        _ advertiser: MCNearbyServiceAdvertiser,
        didReceiveInvitationFromPeer peerID: MCPeerID,
        withContext context: Data?,
        invitationHandler: @escaping (Bool, MCSession?) -> Void
    ) {
        guard HealthPeerPairing.matches(context, expectedCode: pairingCode) else {
            invitationHandler(false, nil)
            return
        }
        invitationHandler(true, session)
    }

    func advertiser(
        _ advertiser: MCNearbyServiceAdvertiser,
        didNotStartAdvertisingPeer error: Error
    ) {
        publish(.error("无法广播健康服务：\(error.localizedDescription)"))
        DispatchQueue.main.asyncAfter(deadline: .now() + 2) { [weak self] in
            self?.restartIfNeeded()
        }
    }
}

extension HealthPeerLink: MCNearbyServiceBrowserDelegate {
    func browser(
        _ browser: MCNearbyServiceBrowser,
        foundPeer peerID: MCPeerID,
        withDiscoveryInfo info: [String: String]?
    ) {
        DispatchQueue.main.async { [weak self] in
            guard let self, browser === self.browser else { return }
            self.nearbyPeers[peerID] = info ?? [:]
            self.inviteMatchingPeers()
            self.scheduleInviteRetry()
        }
    }

    func browser(_ browser: MCNearbyServiceBrowser, lostPeer peerID: MCPeerID) {
        DispatchQueue.main.async { [weak self] in
            guard let self, browser === self.browser else { return }
            self.nearbyPeers.removeValue(forKey: peerID)
            guard self.session.connectedPeers.isEmpty else { return }
            self.publish(.searching)
        }
    }

    func browser(
        _ browser: MCNearbyServiceBrowser,
        didNotStartBrowsingForPeers error: Error
    ) {
        publish(.error("无法搜索 iPhone 健康服务：\(error.localizedDescription)"))
        DispatchQueue.main.asyncAfter(deadline: .now() + 2) { [weak self] in
            self?.restartIfNeeded()
        }
    }
}
