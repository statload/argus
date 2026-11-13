// The coordinator's use of the Rust core's queue (docs/adr/0009-mobile-rust-core.md), driven with
// a fake queue: the core itself is tested in crates/mobile-core and is not linked into these tests.
// What is proven here is the hand-over — when a report leaves the collector's store, and that the
// native side and the JS side always agree on who owns the queue.

import XCTest

@testable import ArgusObservabilityCore

/// Stands in for the core: remembers what it was asked and answers like `src/ops.rs`.
final class FakeQueue: ArgusEventQueue {
  final class Disk {
    var reports = [[String: Any]]()
  }

  let disk: Disk
  var answer = "{\"status\":\"queued\",\"wake_at_mono_ms\":null}"
  var failure: ArgusCoreError?
  var calls = [UInt32]()

  init(disk: Disk) { self.disk = disk }

  func call(_ operation: UInt32, _ request: Data) throws -> Data {
    calls.append(operation)
    if let failure = failure { throw failure }
    if operation == ArgusCoreOp.enqueueCrashReport {
      let object = try JSONSerialization.jsonObject(with: request, options: []) as! [String: Any]
      XCTAssertNotNil(object["now_ms"])
      XCTAssertNotNil(object["mono_ms"])
      if answer.contains("queued") { disk.reports.append(object["report"] as! [String: Any]) }
      return Data(answer.utf8)
    }
    if operation == ArgusCoreOp.queueSize { return Data("{\"count\":\(disk.reports.count),\"bytes\":0}".utf8) }
    return Data("{}".utf8)
  }
}

final class CoreQueueFlowTests: XCTestCase {
  var root: URL!
  let reports = FakeCollector.Disk()
  let queued = FakeQueue.Disk()
  var lastQueue: FakeQueue?
  var openError: ArgusCoreError?
  var openedPaths = [String]()

  override func setUpWithError() throws {
    root = FileManager.default.temporaryDirectory.appendingPathComponent("argus-core-\(UUID().uuidString)")
  }

  override func tearDown() { try? FileManager.default.removeItem(at: root) }

  func launch(rustCore: Bool = true, configure: ((FakeQueue) -> Void)? = nil) -> (ArgusCapture, FakeCollector) {
    var config = ArgusNativeConfig()
    config.release = "app@1.2.0+34"
    config.rustCore = rustCore
    config.environment = "production"
    let capture = ArgusCapture()
    let collector = FakeCollector(disk: reports)
    capture.start(
      config: config, collector: collector, root: root, origin: .appLaunch,
      coreOpener: { [self] path, config in
        openedPaths.append(path)
        XCTAssertEqual(config.environment, "production")
        if let error = openError { throw error }
        let queue = FakeQueue(disk: queued)
        configure?(queue)
        lastQueue = queue
        return queue
      })
    capture.drainQueueForTesting()
    return (capture, collector)
  }

  func health(_ capture: ArgusCapture) -> [String: Any] {
    let done = expectation(description: "health")
    var out = [String: Any]()
    capture.captureHealth {
      out = $0
      done.fulfill()
    }
    wait(for: [done], timeout: 5)
    return out["core"] as! [String: Any]
  }

  func drain(_ capture: ArgusCapture) -> [[String: Any]] {
    let done = expectation(description: "drain")
    var out = [[String: Any]]()
    capture.drainReports {
      out = $0
      done.fulfill()
    }
    wait(for: [done], timeout: 5)
    return out
  }

  func testOffByDefaultNothingIsOpenedAndJsKeepsItsQueue() {
    let (first, collector) = launch(rustCore: false)
    collector.simulateCrash()
    XCTAssertFalse(first.claimNativeQueue(crashReportsBeforeJs: true))
    let (second, _) = launch(rustCore: false)
    XCTAssertTrue(openedPaths.isEmpty)
    XCTAssertFalse(second.claimNativeQueue(crashReportsBeforeJs: true))
    XCTAssertEqual(drain(second).count, 1, "the report waits for JavaScript, as always")
    XCTAssertEqual(health(second)["enabled"] as? Bool, false)
  }

  func testReportsMoveOnlyAfterJsClaimedTheQueue() {
    let (first, collector) = launch()
    collector.simulateCrash()
    XCTAssertTrue(openedPaths[0].hasSuffix("/core/queue.log"))

    // Second run: the core is open, but no JS SDK has ever claimed the queue — a report moved
    // now could be stranded behind an SDK that does not know about the native queue.
    let (second, _) = launch()
    XCTAssertEqual(queued.reports.count, 0)
    XCTAssertEqual(reports.reports.count, 1)

    // JS asks which queue to use: from here on the queue is shared, and the report moves.
    XCTAssertTrue(second.claimNativeQueue(crashReportsBeforeJs: true))
    second.drainQueueForTesting()
    XCTAssertEqual(queued.reports.count, 1)
    XCTAssertEqual(reports.reports.count, 0, "the report left the collector's store only after it was queued")
    XCTAssertEqual(queued.reports[0]["process_run_id"] as? String, first.processRunId)
    XCTAssertEqual(drain(second).count, 0, "nothing is left for the JS drain")
    XCTAssertEqual(health(second)["moved_reports"] as? Int, 1)

    // Third run: the claim is remembered, so the next crash is queued BEFORE JavaScript starts.
    second.claimNativeQueue(crashReportsBeforeJs: true)
    let secondCollector = FakeCollector(disk: reports)
    _ = try? secondCollector.install(installPath: "", processRunId: second.processRunId, buildInfo: [:], maxReports: 10)
    secondCollector.simulateCrash()
    let (third, _) = launch()
    XCTAssertEqual(queued.reports.count, 2)
    XCTAssertEqual(reports.reports.count, 0)
    let core = health(third)
    XCTAssertEqual(core["available"] as? Bool, true)
    XCTAssertEqual(core["moved_reports"] as? Int, 1)
    XCTAssertEqual((core["queue"] as? [String: Any])?["count"] as? Int, 2)
  }

  func testWithABeforeSendHookReportsStayForTheJsDrain() {
    let (first, collector) = launch()
    // The SDK has a `beforeSend` hook: it uses the native queue, but crash reports are its to drain.
    XCTAssertTrue(first.claimNativeQueue(crashReportsBeforeJs: false))
    first.drainQueueForTesting()
    collector.simulateCrash()

    let (second, _) = launch()
    XCTAssertEqual(queued.reports.count, 0, "nothing is queued behind the hook's back before JS starts")
    XCTAssertTrue(second.claimNativeQueue(crashReportsBeforeJs: false))
    second.drainQueueForTesting()
    XCTAssertEqual(queued.reports.count, 0)
    XCTAssertEqual(drain(second).count, 1, "JavaScript drains it and runs the hook")

    // The hook is removed in a later version of the app: from the next claim on, native takes over.
    XCTAssertTrue(second.claimNativeQueue(crashReportsBeforeJs: true))
    second.drainQueueForTesting()
    XCTAssertEqual(queued.reports.count, 1)
    XCTAssertEqual(reports.reports.count, 0)
  }

  func testAReportTheQueueCannotTakeStaysForTheJsDrain() {
    let (first, collector) = launch()
    XCTAssertTrue(first.claimNativeQueue(crashReportsBeforeJs: true))
    first.drainQueueForTesting()
    collector.simulateCrash()

    let (second, _) = launch { $0.answer = "{\"status\":\"dropped\",\"reason\":\"spool_error\",\"wake_at_mono_ms\":null}" }
    XCTAssertEqual(reports.reports.count, 1)
    XCTAssertEqual(drain(second).count, 1)

    // An I/O failure of the core: same outcome, and health says why.
    let (third, _) = launch { $0.failure = ArgusCoreError(status: 6, message: "disk full") }
    XCTAssertEqual(reports.reports.count, 1)
    XCTAssertEqual(drain(third).count, 1)
    XCTAssertEqual(health(third)["last_error"] as? String, "core status 6: disk full")
  }

  func testAReportThatCanNeverBeAnEventIsDroppedOnce() {
    let (first, collector) = launch()
    XCTAssertTrue(first.claimNativeQueue(crashReportsBeforeJs: true))
    first.drainQueueForTesting()
    collector.simulateCrash()
    collector.simulateCrash()
    _ = launch { $0.answer = "{\"status\":\"dropped\",\"reason\":\"too_large\",\"wake_at_mono_ms\":null}" }
    XCTAssertEqual(reports.reports.count, 0, "kept, it would be judged again on every start")
    XCTAssertEqual(queued.reports.count, 0)

    collector.simulateCrash()
    _ = launch { $0.failure = ArgusCoreError(status: ArgusCoreError.invalidEvent, message: "invalid event: exception") }
    XCTAssertEqual(reports.reports.count, 0)
  }

  func testWhenTheCoreCannotBeOpenedEverythingRunsAsWithoutIt() {
    openError = ArgusCoreError(status: 7, message: "queue file is locked by another handle")
    let (first, collector) = launch()
    collector.simulateCrash()
    XCTAssertFalse(first.claimNativeQueue(crashReportsBeforeJs: true), "JS must keep its own queue")
    let (second, _) = launch()
    XCTAssertFalse(second.claimNativeQueue(crashReportsBeforeJs: true))
    XCTAssertEqual(drain(second).count, 1)
    let core = health(second)
    XCTAssertEqual(core["enabled"] as? Bool, true)
    XCTAssertEqual(core["available"] as? Bool, false)
    XCTAssertEqual(core["last_error"] as? String, "core status 7: queue file is locked by another handle")

    let failed = expectation(description: "queue call")
    second.coreCall(ArgusCoreOp.queueSize, Data("{}".utf8)) { result in
      if case .failure(let error) = result { XCTAssertEqual(error.code, "ERR_ARGUS_CORE_UNAVAILABLE") } else { XCTFail("must fail") }
      failed.fulfill()
    }
    wait(for: [failed], timeout: 5)
  }

  func testQueueCallsFromJsReachTheCore() {
    let (capture, _) = launch()
    XCTAssertTrue(capture.claimNativeQueue(crashReportsBeforeJs: true))
    let done = expectation(description: "queue call")
    capture.coreCall(ArgusCoreOp.queueSize, Data("{}".utf8)) { result in
      XCTAssertEqual(try? result.get(), Data("{\"count\":0,\"bytes\":0}".utf8))
      done.fulfill()
    }
    wait(for: [done], timeout: 5)
    XCTAssertEqual(lastQueue?.calls.last, ArgusCoreOp.queueSize)
  }

  func testWithoutTheLibraryOpenFailsCleanly() {
    // In this harness the core is not linked: that is exactly an app built without `rustCore`.
    XCTAssertNil(ArgusCoreQueue.linkedAbiVersion)
    XCTAssertThrowsError(try ArgusCoreQueue.open(path: "/tmp/x", sdkName: "t", sdkVersion: "0", environment: ""))
  }
}
