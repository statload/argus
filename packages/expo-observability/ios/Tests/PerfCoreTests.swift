// XCTest sources for the pure performance logic (hang accounting, run-loop gap rule, launch
// timeline). Executed on macOS through the same throw-away SwiftPM harness as the other tests.

import XCTest

@testable import ArgusObservabilityCore

final class PerfCoreTests: XCTestCase {
  let ms: UInt64 = 1_000_000

  // MARK: hang accounting

  func testOnlyStretchesAtOrAboveTheThresholdAreHangs() {
    let acc = HangAccumulator(thresholdMs: 250, severeMs: 2000)
    XCTAssertFalse(acc.record(gapMs: 16))
    XCTAssertFalse(acc.record(gapMs: 249.9))
    XCTAssertTrue(acc.record(gapMs: 250))
    XCTAssertTrue(acc.record(gapMs: 1012))
    XCTAssertTrue(acc.record(gapMs: 2000))
    XCTAssertEqual(acc.take(), HangStats(count: 3, severeCount: 1, totalMs: 3262, maxMs: 2000))
  }

  func testTakeStartsANewWindow() {
    let acc = HangAccumulator(thresholdMs: 250, severeMs: 2000)
    acc.record(gapMs: 400)
    XCTAssertEqual(acc.take().count, 1)
    XCTAssertEqual(acc.take(), HangStats())
    acc.record(gapMs: 300)
    XCTAssertEqual(acc.take(), HangStats(count: 1, severeCount: 0, totalMs: 300, maxMs: 300))
  }

  /// A process that was suspended for minutes did not hang for minutes.
  func testImplausibleGapsAreNotHangs() {
    let acc = HangAccumulator(thresholdMs: 250, severeMs: 2000)
    XCTAssertFalse(acc.record(gapMs: 60_000))
    XCTAssertFalse(acc.record(gapMs: 3_600_000))
    XCTAssertEqual(acc.take(), HangStats())
  }

  func testSevereThresholdIsNeverBelowTheHangThreshold() {
    let acc = HangAccumulator(thresholdMs: 500, severeMs: 100)
    acc.record(gapMs: 600)
    XCTAssertEqual(acc.take().severeCount, 1)
  }

  // MARK: run-loop gaps

  func testWorkBetweenTwoActivitiesIsAGapSleepIsNot() {
    var t = RunLoopGapTracker()
    XCTAssertNil(t.observe(.other, nowNs: 0))  // no baseline yet
    XCTAssertEqual(t.observe(.other, nowNs: 4 * ms), 4)  // timers → sources: 4 ms of work
    XCTAssertEqual(t.observe(.beforeWaiting, nowNs: 5 * ms), 1)
    // 10 s asleep, waiting for input: not a hang.
    XCTAssertNil(t.observe(.afterWaiting, nowNs: 10_005 * ms))
    // Woken by a main-queue block that then ran for one second.
    XCTAssertEqual(t.observe(.other, nowNs: 11_005 * ms), 1000)
  }

  func testResetDropsTheBaselineAcrossBackgrounding() {
    var t = RunLoopGapTracker()
    _ = t.observe(.other, nowNs: 0)
    t.reset()  // didEnterBackground
    XCTAssertNil(t.observe(.other, nowNs: 90_000 * ms))  // suspended in between
    XCTAssertEqual(t.observe(.other, nowNs: 90_010 * ms), 10)
  }

  func testAClockThatWentBackwardsYieldsNothing() {
    var t = RunLoopGapTracker()
    _ = t.observe(.other, nowNs: 500 * ms)
    XCTAssertNil(t.observe(.other, nowNs: 100 * ms))
  }

  // MARK: launch timeline

  func testColdLaunchInTheForegroundRecordsTheFirstFrame() {
    var t = LaunchTimeline()
    t.didFinishLaunching(inBackground: false)
    XCTAssertEqual(t.launchedInBackground, false)
    XCTAssertTrue(t.didBecomeActive())
    t.frame(nowNs: 0, nowUnixMs: 1_000_640, processStartUnixMs: 1_000_000)
    XCTAssertEqual(t.firstFrameMs, 640)
    XCTAssertEqual(t.backgroundCount, 0)
    XCTAssertEqual(t.foreground, true)
    XCTAssertTrue(t.takeWarmStarts().isEmpty)
  }

  func testInactiveAndBackAgainIsNotAStart() {
    var t = LaunchTimeline()
    t.didFinishLaunching(inBackground: false)
    XCTAssertTrue(t.didBecomeActive())
    t.frame(nowNs: 0, nowUnixMs: 10, processStartUnixMs: 0)
    // System alert / app switcher peek: resign active, become active, no foreground entry.
    XCTAssertFalse(t.didBecomeActive())
    t.frame(nowNs: 5 * ms, nowUnixMs: 15, processStartUnixMs: 0)
    XCTAssertEqual(t.firstFrameMs, 10)
    XCTAssertTrue(t.takeWarmStarts().isEmpty)
  }

  func testReturnFromBackgroundIsAWarmStartMeasuredToTheFirstFrame() {
    var t = LaunchTimeline()
    t.didFinishLaunching(inBackground: false)
    _ = t.didBecomeActive()
    t.frame(nowNs: 0, nowUnixMs: 500, processStartUnixMs: 0)
    t.didEnterBackground()
    XCTAssertEqual(t.backgroundCount, 1)
    XCTAssertEqual(t.foreground, false)
    t.willEnterForeground(nowNs: 9_000 * ms)
    XCTAssertTrue(t.didBecomeActive())
    t.frame(nowNs: 9_180 * ms, nowUnixMs: 77_000, processStartUnixMs: 0)
    XCTAssertEqual(t.takeWarmStarts(), [LaunchTimeline.WarmStart(atUnixMs: 77_000, durationMs: 180)])
    XCTAssertTrue(t.takeWarmStarts().isEmpty)  // taken once
    XCTAssertEqual(t.firstFrameMs, 500)  // the cold number is not rewritten
  }

  /// Push / background fetch: the first time the user sees the app is a warm start, and the
  /// process start is never turned into a "first frame after N minutes".
  func testBackgroundLaunchNeverYieldsAColdFirstFrame() {
    var t = LaunchTimeline()
    t.didFinishLaunching(inBackground: true)
    XCTAssertEqual(t.launchedInBackground, true)
    XCTAssertEqual(t.foreground, false)
    t.willEnterForeground(nowNs: 600_000 * ms)
    XCTAssertTrue(t.didBecomeActive())
    t.frame(nowNs: 600_300 * ms, nowUnixMs: 600_300, processStartUnixMs: 0)
    XCTAssertNil(t.firstFrameMs)
    XCTAssertEqual(t.takeWarmStarts().map(\.durationMs), [300])
  }

  func testBackgroundedBeforeTheFirstFrameDropsThePendingFrame() {
    var t = LaunchTimeline()
    t.didFinishLaunching(inBackground: false)
    _ = t.didBecomeActive()
    t.didEnterBackground()
    t.frame(nowNs: 50 * ms, nowUnixMs: 50, processStartUnixMs: 0)  // late display-link callback
    XCTAssertNil(t.firstFrameMs)
    XCTAssertEqual(t.backgroundCount, 1)
  }

  func testPendingWarmStartsAreBounded() {
    var t = LaunchTimeline()
    t.didFinishLaunching(inBackground: false)
    for i in 0..<20 {
      t.didEnterBackground()
      t.willEnterForeground(nowNs: UInt64(i) * 1000 * ms)
      _ = t.didBecomeActive()
      t.frame(nowNs: (UInt64(i) * 1000 + UInt64(i)) * ms, nowUnixMs: Int64(i), processStartUnixMs: 0)
    }
    let pending = t.takeWarmStarts()
    XCTAssertEqual(pending.count, 8)
    XCTAssertEqual(pending.last?.durationMs, 19)  // the newest are kept
  }
}
