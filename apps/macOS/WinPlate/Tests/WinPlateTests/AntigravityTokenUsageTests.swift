import XCTest
@testable import WinPlate

final class AntigravityTokenUsageTests: XCTestCase {
    func testAggregatesTranscriptModelStepsIntoHourlyAndDailyBuckets() {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(secondsFromGMT: 0)!
        let now = date("2026-12-03T15:30:00Z")
        let lines = [
            stepLine(timestamp: "2026-12-02T23:15:00Z", input: 1000, cacheRead: 500, output: 200),
            stepLine(timestamp: "2026-12-03T15:00:00Z", input: 300, cacheRead: 0, output: 100),
            "{\"step_index\":2,\"source\":\"USER\",\"created_at\":\"2026-12-03T15:01:00Z\",\"content\":\"hi\"}",
        ]

        let usage = AntigravityTokenUsageReader.parse(lines: lines, now: now, calendar: calendar)

        XCTAssertTrue(usage.isAvailable)
        XCTAssertEqual(usage.hourly.count, 17)
        XCTAssertEqual(usage.daily.count, 2)
        XCTAssertEqual(usage.hourly.first?.tokens, 1700)
        XCTAssertEqual(usage.hourly.last?.tokens, 400)
        XCTAssertEqual(usage.daily.first?.tokens, 1700)
        XCTAssertEqual(usage.daily.last?.tokens, 400)
        XCTAssertEqual(usage.totalTokens, 2100)
    }

    func testIgnoresStepsBeforeCutoff() {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(secondsFromGMT: 0)!
        let now = date("2026-12-03T12:00:00Z")
        let cutoff = date("2026-12-03T00:00:00Z")
        let lines = [
            stepLine(timestamp: "2026-12-02T10:00:00Z", input: 9999, cacheRead: 0, output: 100),
            stepLine(timestamp: "2026-12-03T10:00:00Z", input: 200, cacheRead: 100, output: 50),
        ]

        let usage = AntigravityTokenUsageReader.parse(
            lines: lines,
            cutoff: cutoff,
            now: now,
            calendar: calendar
        )

        XCTAssertTrue(usage.isAvailable)
        XCTAssertEqual(usage.totalTokens, 350)
        XCTAssertEqual(usage.hourly.count, 3)
        XCTAssertEqual(usage.hourly.first?.tokens, 350)
    }

    func testReturnsUnavailableWhenNoStepsWereRecorded() {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(secondsFromGMT: 0)!

        let usage = AntigravityTokenUsageReader.parse(
            lines: [],
            now: date("2026-12-03T15:30:00Z"),
            calendar: calendar
        )

        XCTAssertFalse(usage.isAvailable)
        XCTAssertTrue(usage.hourly.isEmpty)
        XCTAssertTrue(usage.daily.isEmpty)
    }

    private func stepLine(timestamp: String, input: Int64, cacheRead: Int64, output: Int64) -> String {
        """
        {"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"\(timestamp)","input_tokens":\(input),"cache_read_tokens":\(cacheRead),"output_tokens":\(output)}
        """
    }

    private func date(_ value: String) -> Date {
        ISO8601DateFormatter().date(from: value)!
    }
}
