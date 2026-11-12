// XCTest sources for event ids, the KSCrash report mapper and the capture coordinator
// (driven with a fake collector — KSCrash itself is not linked into these tests).
// Executed on macOS through a throw-away SwiftPM harness; NOT yet executed on device.

import XCTest

@testable import ArgusObservabilityCore

final class EventIdTests: XCTestCase {
  // Vectors produced with Python: uuid.uuid5(UUID("6ba7b811-9dad-11d1-80b4-00c04fd430c8"), name)
  func testUuidV5Vectors() {
    XCTAssertEqual(
      ArgusEventId.crashEventId(
        installationId: "11111111-2222-4333-8444-555555555555",
        processRunId: "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", collectorReportId: "report-1"),
      "1fa492f3-7846-5ca3-8bdf-8e0f4a78c7e5")
    XCTAssertEqual(
      ArgusEventId.crashEventId(
        installationId: "11111111-2222-4333-8444-555555555555", processRunId: nil,
        collectorReportId: "exit:1234:1794477600000:5"),
      "9d5ac2b1-69cb-52d2-9b3d-cf8227a437d4")
  }

  func testIso8601() {
    XCTAssertEqual(ArgusTime.iso8601(ms: 0), "1970-01-01T00:00:00.000Z")
    XCTAssertEqual(ArgusTime.iso8601(ms: 1_794_477_600_120), "2026-11-12T10:00:00.120Z")
    XCTAssertEqual(ArgusTime.parseRFC3339("2026-11-12T10:00:00.120Z"), 1_794_477_600_120)
    XCTAssertEqual(ArgusTime.parseRFC3339("2026-11-12T10:00:00.120456Z"), 1_794_477_600_120)
    XCTAssertEqual(ArgusTime.parseRFC3339("2026-11-12T10:00:00Z"), 1_794_477_600_000)
    XCTAssertEqual(ArgusTime.parseRFC3339("2026-11-12T13:00:00+03:00"), 1_794_477_600_000)
    XCTAssertNil(ArgusTime.parseRFC3339("yesterday"))
  }
}

final class KSCrashReportMapperTests: XCTestCase {
  static let run = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"

  static func report(id: String = "0F1E2D3C-0000-4000-8000-000000000001", run: String? = run, revision: Int? = 4)
    -> [String: Any]
  {
    var user = [String: Any]()
    if let run = run { user["argus_process_run_id"] = run }
    if let revision = revision { user["argus_context_revision"] = revision }
    return [
      "report": [
        "id": id, "version": "3.9.0", "timestamp": "2026-11-12T10:00:00.120456Z",
        "run_id": "c0llec70-0000-4000-8000-000000000009", "type": "standard",
      ],
      "user": user,
      "crash": [
        "error": ["type": "mach", "address": 0],
        "threads": [
          [
            "index": 0, "crashed": true,
            "backtrace": ["contents": [["instruction_addr": 4_365_000_000, "object_addr": 4_364_000_000]]],
            "stack": ["contents": "DEADBEEF", "stack_pointer": 123, "overflow": false],
            "notable_addresses": ["x0": ["value": "secret"]],
          ],
          ["index": 1, "crashed": false, "backtrace": ["contents": []]],
        ],
      ],
      "binary_images": [["uuid": "E5B0A378-0000-4000-8000-000000000000", "image_addr": 4_364_000_000]],
    ]
  }

  func testExtractsIdsAndStripsMemory() throws {
    let extracted = KSCrashReportMapper.extract(report: Self.report(), storeId: 7)
    XCTAssertEqual(extracted.collectorReportId, "0F1E2D3C-0000-4000-8000-000000000001")
    XCTAssertEqual(extracted.reportVersion, "3.9.0")
    XCTAssertEqual(extracted.occurredAtMs, 1_794_477_600_120)
    XCTAssertEqual(extracted.argusRunId, Self.run)
    XCTAssertEqual(extracted.revisionAtCrash, 4)
    XCTAssertFalse(extracted.trimmed)
    let threads = try XCTUnwrap((extracted.payload["crash"] as? [String: Any])?["threads"] as? [[String: Any]])
    XCTAssertEqual(threads.count, 2)
    XCTAssertNil(threads[0]["notable_addresses"])
    let stack = try XCTUnwrap(threads[0]["stack"] as? [String: Any])
    XCTAssertNil(stack["contents"])
    XCTAssertNotNil(stack["stack_pointer"])
    XCTAssertNotNil(threads[0]["backtrace"])
    XCTAssertTrue(JSONSerialization.isValidJSONObject(extracted.payload))
  }

  func testLegacyVersionMissingIdAndOversizeTrim() {
    var report = Self.report()
    report["report"] = ["version": ["major": 2, "minor": 0], "timestamp": 1_794_477_600]
    report["user"] = ["argus_process_run_id": "../not-a-run"]
    let extracted = KSCrashReportMapper.extract(report: report, storeId: 42, maxPayloadBytes: 64)
    XCTAssertEqual(extracted.collectorReportId, "kscrash-store-42")
    XCTAssertEqual(extracted.reportVersion, "2.0")
    XCTAssertEqual(extracted.occurredAtMs, 1_794_477_600_000)
    XCTAssertNil(extracted.argusRunId)
    XCTAssertTrue(extracted.trimmed)
    let threads = (extracted.payload["crash"] as? [String: Any])?["threads"] as? [[String: Any]]
    XCTAssertEqual(threads?.count, 1)
  }

  func testNonJsonValuesAreMadeSafe() {
    var report = Self.report()
    report["user"] = ["when": Date(timeIntervalSince1970: 0), "blob": Data([1, 2, 3]), "nan": Double.nan]
    let extracted = KSCrashReportMapper.extract(report: report, storeId: 1)
    let user = extracted.payload["user"] as? [String: Any]
    XCTAssertEqual(user?["when"] as? String, "1970-01-01T00:00:00.000Z")
    XCTAssertEqual(user?["blob"] as? String, "AQID")
    XCTAssertNil(user?["nan"])
    XCTAssertTrue(JSONSerialization.isValidJSONObject(extracted.payload))
  }
}

/// Stands in for KSCrash: an in-memory "report store" shared by successive fake process runs.
final class FakeCollector: ArgusCrashCollector {
  final class Disk {
    var reports = [Int64: [String: Any]]()
    var nextId: Int64 = 1
  }

  let disk: Disk
  let collectorRunId = UUID().uuidString.lowercased()
  var processRunId = ""
  var revision: UInt64 = 0
  var installed = false

  init(disk: Disk) { self.disk = disk }

  var collectorName: String { "fake" }
  var collectorVersion: String { "0" }

  var buildInfo = [String: String]()

  func install(installPath: String, processRunId: String, buildInfo: [String: String], maxReports: Int) throws
    -> String?
  {
    self.buildInfo = buildInfo
    self.processRunId = processRunId
    installed = true
    return collectorRunId
  }

  func recordRevision(_ revision: UInt64) { self.revision = revision }

  func pendingReports() -> [(storeId: Int64, report: [String: Any])] {
    disk.reports.keys.sorted().compactMap { id in
      let report = disk.reports[id]!
      if (report["report"] as? [String: Any])?["run_id"] as? String == collectorRunId { return nil }
      return (storeId: id, report: report)
    }
  }

  func pendingReportCount() -> Int { pendingReports().count }
  func deleteReport(storeId: Int64) { disk.reports.removeValue(forKey: storeId) }
  func cleanupAfterAck() {}

  /// What the collector would have written had the process crashed right now.
  func simulateCrash(includeArgusRunId: Bool = true, revisionOverride: UInt64? = nil) {
    var report = KSCrashReportMapperTests.report(
      id: UUID().uuidString, run: includeArgusRunId ? processRunId : nil,
      revision: Int(revisionOverride ?? revision))
    var user = report["user"] as! [String: Any]
    for (key, value) in buildInfo { user[key] = value }
    report["user"] = user
    var info = report["report"] as! [String: Any]
    info["run_id"] = collectorRunId
    report["report"] = info
    disk.reports[disk.nextId] = report
    disk.nextId += 1
  }
}

final class ArgusCaptureFlowTests: XCTestCase {
  var root: URL!
  let disk = FakeCollector.Disk()

  override func setUpWithError() throws {
    root = FileManager.default.temporaryDirectory.appendingPathComponent("argus-flow-\(UUID().uuidString)")
  }

  override func tearDown() { try? FileManager.default.removeItem(at: root) }

  func launch(debounceMs: Int = 500) -> (ArgusCapture, FakeCollector) {
    var config = ArgusNativeConfig()
    config.artifactSetId = "ios-build-34"
    config.release = "app@1.2.0+34"
    config.debounceMs = debounceMs
    let capture = ArgusCapture()
    let collector = FakeCollector(disk: disk)
    XCTAssertTrue(capture.start(config: config, collector: collector, root: root, origin: .appLaunch))
    XCTAssertFalse(capture.start(config: config, collector: collector, root: root, origin: .javascript))
    capture.drainQueueForTesting()
    return (capture, collector)
  }

  func wait<T>(_ body: (@escaping (T) -> Void) -> Void) -> T {
    let done = expectation(description: "completion")
    var value: T!
    body { result in
      value = result
      done.fulfill()
    }
    wait(for: [done], timeout: 5)
    return value
  }

  func persist(_ capture: ArgusCapture, set: [String: String] = [:], clear: [String] = [], critical: Bool) -> [String: Any] {
    let result: Result<[String: Any], ArgusCaptureError> = wait {
      capture.persistContext(set: set, clear: clear, critical: critical, completion: $0)
    }
    return (try? result.get()) ?? [:]
  }

  func drain(_ capture: ArgusCapture) -> [[String: Any]] { wait { capture.drainReports(completion: $0) } }

  func testRunIdAndInitialSnapshotExistBeforeAnyJsCall() {
    let (capture, collector) = launch()
    XCTAssertTrue(collector.installed)
    XCTAssertEqual(collector.processRunId, capture.processRunId)
    let recovered = ContextStore.read(
      path: ArgusPaths(root: root).contextFile(capture.processRunId).path, expectedRunId: capture.processRunId)
    XCTAssertEqual(recovered?.snapshot.contextRevision, 1)
    XCTAssertEqual(recovered?.snapshot.artifactSetId, "ios-build-34")
    XCTAssertEqual(recovered?.snapshot.sessionId, "")
    let info: [String: Any] = wait { capture.runInfo(completion: $0) }
    XCTAssertEqual(info["installed_before_js"] as? Bool, true)
    XCTAssertEqual(info["process_run_id"] as? String, capture.processRunId)
  }

  func testCriticalPersistIsOnDiskWhenCompletionRuns() {
    let (capture, _) = launch()
    let path = ArgusPaths(root: root).contextFile(capture.processRunId).path
    let result: Result<[String: Any], ArgusCaptureError> = wait { done in
      capture.persistContext(set: ["operation_id": "op-critical"], clear: [], critical: true) { result in
        // Read back INSIDE the completion: the contract is "resolved ⇒ already on disk".
        let onDisk = ContextStore.read(path: path, expectedRunId: capture.processRunId)
        XCTAssertEqual(onDisk?.snapshot.operationId, "op-critical")
        done(result)
      }
    }
    XCTAssertEqual(try? result.get()["durable"] as? Bool, true)
  }

  func testNonCriticalIsDebouncedButBounded() {
    let (capture, collector) = launch(debounceMs: 100)
    let path = ArgusPaths(root: root).contextFile(capture.processRunId).path
    let first = persist(capture, set: ["operation_id": "op-1"], critical: false)
    XCTAssertEqual(first["durable"] as? Bool, false)
    _ = persist(capture, set: ["operation_id": "op-2"], critical: false)
    XCTAssertEqual(collector.revision, 3)  // in-memory revision is published immediately
    XCTAssertEqual(ContextStore.read(path: path, expectedRunId: nil)?.snapshot.contextRevision, 1)
    Thread.sleep(forTimeInterval: 0.4)
    capture.drainQueueForTesting()
    let onDisk = ContextStore.read(path: path, expectedRunId: nil)?.snapshot
    XCTAssertEqual(onDisk?.contextRevision, 3)
    XCTAssertEqual(onDisk?.operationId, "op-2")
    // Unchanged patch: no new revision.
    XCTAssertEqual(persist(capture, set: ["operation_id": "op-2"], critical: false)["context_revision"] as? Int64, 3)
  }

  func testCrashReportIsJoinedWithItsOwnRunAndSurvivesUntilAck() {
    let (run1, collector1) = launch()
    _ = persist(run1, set: ["subject_id": "alice", "session_id": "s-1", "operation_id": "op-9"], critical: true)
    collector1.simulateCrash()

    // Next launch: a different user logs in before the old report is drained.
    let (run2, _) = launch()
    _ = persist(run2, set: ["subject_id": "bob", "session_id": "s-2"], critical: true)
    let first = drain(run2)
    XCTAssertEqual(first.count, 1)
    let report = first[0]
    XCTAssertEqual(report["process_run_id"] as? String, run1.processRunId)
    XCTAssertEqual(report["subject_id"] as? String, "alice")
    XCTAssertEqual(report["session_id"] as? String, "s-1")
    XCTAssertEqual(report["operation_id"] as? String, "op-9")
    XCTAssertEqual(report["artifact_set_id"] as? String, "ios-build-34")
    XCTAssertEqual(report["disposition"] as? String, "crash")
    XCTAssertEqual((report["report"] as? [String: Any])?["format"] as? String, "kscrash_json")
    XCTAssertEqual((report["report"] as? [String: Any])?["version"] as? String, "3.9.0")
    let context = report["crash_context"] as? [String: Any]
    XCTAssertEqual(context?["uncertain"] as? Bool, false)
    XCTAssertEqual(context?["context_revision"] as? Int64, 2)
    XCTAssertEqual(context?["identity_epoch"] as? Int64, 1)
    XCTAssertNotNil(report["device"])

    // Draining again — even from a third process — yields the same event id; nothing is deleted.
    XCTAssertEqual(drain(run2).first?["event_id"] as? String, report["event_id"] as? String)
    let (run3, _) = launch()
    XCTAssertEqual(drain(run3).first?["event_id"] as? String, report["event_id"] as? String)
    XCTAssertEqual(disk.reports.count, 1)

    // ACK without a prior drain in this process still resolves the id, then deletes.
    let (run4, _) = launch()
    let _: Bool = wait { done in run4.ackReports(ids: [report["event_id"] as! String]) { done(true) } }
    XCTAssertEqual(disk.reports.count, 0)
    XCTAssertEqual(drain(run4).count, 0)
  }

  func testLogoutAdvancesEpochAndClearsScope() {
    let (run1, collector1) = launch()
    _ = persist(run1, set: ["subject_id": "alice", "session_id": "s-1", "operation_id": "op-1"], critical: true)
    let reset: Result<[String: Any], ArgusCaptureError> = wait { run1.resetIdentity(completion: $0) }
    XCTAssertEqual(try? reset.get()["identity_epoch"] as? Int64, 2)
    collector1.simulateCrash()

    let (run2, _) = launch()
    let report = drain(run2)[0]
    XCTAssertNil(report["subject_id"])
    XCTAssertNil(report["session_id"])
    XCTAssertNil(report["operation_id"])
    XCTAssertEqual((report["crash_context"] as? [String: Any])?["identity_epoch"] as? Int64, 2)
    // The epoch is per installation and carries over into the next run.
    let info: [String: Any] = wait { run2.runInfo(completion: $0) }
    XCTAssertEqual(info["identity_epoch"] as? Int64, 2)
  }

  func testCrashBeforeDebouncedWriteIsFlaggedUncertain() {
    let (run1, collector1) = launch(debounceMs: 5000)
    _ = persist(run1, set: ["operation_id": "op-new"], critical: false)  // revision 2, not yet on disk
    collector1.simulateCrash()

    let (run2, _) = launch()
    let report = drain(run2)[0]
    XCTAssertNil(report["operation_id"])  // last VALID revision (1), never a guess
    XCTAssertEqual((report["crash_context"] as? [String: Any])?["uncertain"] as? Bool, true)
    XCTAssertEqual(report["uncertain_reasons"] as? [String], ["context_newer_than_persisted"])
  }

  func testFallbackJoinThroughCollectorRunIdIsUncertain() {
    let (run1, collector1) = launch()
    _ = persist(run1, set: ["subject_id": "alice"], critical: true)
    collector1.simulateCrash(includeArgusRunId: false)
    let (run2, _) = launch()
    let report = drain(run2)[0]
    XCTAssertEqual(report["process_run_id"] as? String, run1.processRunId)
    XCTAssertEqual(report["subject_id"] as? String, "alice")
    XCTAssertEqual(report["uncertain_reasons"] as? [String], ["run_resolved_by_fallback"])
  }

  func testCrashBeforeSidecarExistsStillCarriesBuildIdentity() throws {
    let (run1, collector1) = launch()
    collector1.simulateCrash()
    // The process died before the capture queue wrote anything for this run.
    try FileManager.default.removeItem(at: ArgusPaths(root: root).runDir(run1.processRunId))
    let (run2, _) = launch()
    let report = drain(run2)[0]
    XCTAssertEqual(report["process_run_id"] as? String, run1.processRunId)
    XCTAssertEqual(report["artifact_set_id"] as? String, "ios-build-34")
    XCTAssertEqual(report["release"] as? String, "app@1.2.0+34")
    XCTAssertNil(report["subject_id"])
    XCTAssertEqual(report["uncertain_reasons"] as? [String], ["context_missing"])
    XCTAssertEqual((report["crash_context"] as? [String: Any])?["context_revision"] as? Int64, 0)
  }

  func testHealthReportsCapabilitiesAndBytes() {
    let (run1, collector1) = launch()
    collector1.simulateCrash()
    let (run2, _) = launch()
    _ = run1
    let health: [String: Any] = wait { run2.captureHealth(completion: $0) }
    XCTAssertEqual((health["capabilities"] as? [String: Any])?["ios_kscrash"] as? Bool, true)
    XCTAssertEqual(health["pending_report_count"] as? Int, 1)
    XCTAssertGreaterThan((health["crash_store_bytes"] as? [String: Any])?["context_sidecars"] as? Int64 ?? 0, 0)
    XCTAssertNotNil(health["last_context_persist_at"] as? String)
  }
}
