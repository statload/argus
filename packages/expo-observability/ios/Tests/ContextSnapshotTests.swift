// XCTest sources for the pure context codec / sidecar store.
// Executed on macOS through a throw-away SwiftPM harness (see README "Verification status");
// NOT yet executed on an iOS device or simulator.

import XCTest

@testable import ArgusObservabilityCore

final class ContextSnapshotTests: XCTestCase {
  func sample(_ revision: UInt64, run: String = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee") -> ContextSnapshot {
    ContextSnapshot(
      processRunId: run, sessionId: "session-\(revision)", operationId: "op-\(revision)",
      subjectId: "user-7", artifactSetId: "ios-1.2.0-34-abcdef", release: "app@1.2.0+34",
      identityEpoch: 3, contextRevision: revision, updatedAtMs: 1_794_477_600_000 + Int64(revision))
  }

  func testRoundTripAndFixedSlotSize() throws {
    let bytes = ContextSnapshotCodec.encode(sample(17))
    XCTAssertEqual(bytes.count, ContextSnapshotCodec.slotSize)
    XCTAssertEqual(Array(bytes[0..<4]), Array("ACTX".utf8))
    XCTAssertEqual(try ContextSnapshotCodec.decode(bytes[...]).get(), sample(17))
  }

  /// Golden bytes computed independently (Python struct + zlib, see README "On-disk formats").
  /// android/src/test/.../ContextSnapshotTest.kt asserts the same constant for the Kotlin encoder.
  func testCrossPlatformGoldenBytes() {
    let golden = "4143545801000000550000000297a3a002010000000000000200000000000000782d33cfa1010000240061616161616161612d626262622d346363632d386464642d65656565656565656565656501007300000200c49f0300612d31070061707040312b32"
    let bytes = ContextSnapshotCodec.encode(
      ContextSnapshot(
        processRunId: "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", sessionId: "s", operationId: "", subjectId: "ğ",
        artifactSetId: "a-1", release: "app@1+2", identityEpoch: 2, contextRevision: 258,
        updatedAtMs: 1_794_477_600_120))
    let hex = bytes[0..<(golden.count / 2)].map { String(format: "%02x", $0) }.joined()
    XCTAssertEqual(hex, golden)
    XCTAssertTrue(bytes[(golden.count / 2)...].allSatisfy { $0 == 0 })
  }

  func testCrc32MatchesZlibCheckValue() {
    XCTAssertEqual(CRC32.checksum(Array("123456789".utf8)), 0xCBF4_3926)
  }

  func testChecksumFailureIsRejected() {
    var bytes = ContextSnapshotCodec.encode(sample(5))
    bytes[40] ^= 0x01  // inside the payload
    XCTAssertEqual(ContextSnapshotCodec.decode(bytes[...]), .failure(.checksumMismatch))
    var header = ContextSnapshotCodec.encode(sample(5))
    header[8] ^= 0x01  // payload_len is covered by the checksum too
    if case .success = ContextSnapshotCodec.decode(header[...]) { XCTFail("corrupt length accepted") }
  }

  func testUnknownVersionAndMagicAreRejected() {
    var bytes = ContextSnapshotCodec.encode(sample(5))
    bytes[4] = 2
    XCTAssertEqual(ContextSnapshotCodec.decode(bytes[...]), .failure(.unsupportedVersion(2)))
    bytes = ContextSnapshotCodec.encode(sample(5))
    bytes[0] = 0
    XCTAssertEqual(ContextSnapshotCodec.decode(bytes[...]), .failure(.badMagic))
  }

  func testOverlongStringsAreTruncatedOnUtf8Boundary() throws {
    var s = sample(1)
    s.subjectId = String(repeating: "ğ", count: 200)  // 2 bytes each → 400 bytes
    s.release = String(repeating: "r", count: 5000)
    let decoded = try ContextSnapshotCodec.decode(ContextSnapshotCodec.encode(s)[...]).get()
    XCTAssertEqual(decoded.subjectId, String(repeating: "ğ", count: 64))
    XCTAssertEqual(decoded.release.utf8.count, ContextSnapshotCodec.maxReleaseBytes)
  }

  func testTornWriteRecoversLastValidRevision() {
    // Slot 0 holds revision 8, slot 1 was being overwritten with revision 9 when the process died:
    // only the first 60 bytes of the new slot reached the disk over the old revision-7 slot.
    let slot0 = ContextSnapshotCodec.encode(sample(8))
    let old1 = ContextSnapshotCodec.encode(sample(7))
    let new1 = ContextSnapshotCodec.encode(sample(9))
    let torn1 = Array(new1[0..<60]) + Array(old1[60...])
    let recovered = ContextSnapshotCodec.recover(fileBytes: slot0 + torn1)
    XCTAssertEqual(recovered?.snapshot, sample(8))
    XCTAssertEqual(recovered?.slot, 0)
    XCTAssertEqual(recovered?.otherSlotInvalid, true)
  }

  func testTruncatedFileRecoversFirstSlot() {
    let file = ContextSnapshotCodec.encode(sample(2)) + Array(ContextSnapshotCodec.encode(sample(3))[0..<40])
    XCTAssertEqual(ContextSnapshotCodec.recover(fileBytes: file)?.snapshot, sample(2))
  }

  func testHighestValidRevisionWinsAndUnwrittenSlotIsNotAnError() {
    let both = ContextSnapshotCodec.encode(sample(4)) + ContextSnapshotCodec.encode(sample(5))
    XCTAssertEqual(ContextSnapshotCodec.recover(fileBytes: both)?.snapshot, sample(5))
    let first = ContextSnapshotCodec.recover(fileBytes: ContextSnapshotCodec.encode(sample(1)))
    XCTAssertEqual(first?.snapshot, sample(1))
    XCTAssertEqual(first?.otherSlotInvalid, false)
    XCTAssertNil(ContextSnapshotCodec.recover(fileBytes: [UInt8](repeating: 0xFF, count: 2048)))
    XCTAssertNil(ContextSnapshotCodec.recover(fileBytes: []))
  }

  func testSlotOfAnotherRunIsNotAccepted() {
    let file = ContextSnapshotCodec.encode(sample(4, run: "11111111-1111-4111-8111-111111111111"))
    XCTAssertNil(ContextSnapshotCodec.recover(fileBytes: file, expectedRunId: "22222222-2222-4222-8222-222222222222"))
  }
}

final class ContextStoreTests: XCTestCase {
  var root: URL!

  override func setUpWithError() throws {
    root = FileManager.default.temporaryDirectory.appendingPathComponent("argus-test-\(UUID().uuidString)")
    try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
  }

  override func tearDown() { try? FileManager.default.removeItem(at: root) }

  func snapshot(_ run: String, _ revision: UInt64, subject: String) -> ContextSnapshot {
    ContextSnapshot(processRunId: run, subjectId: subject, contextRevision: revision, updatedAtMs: Int64(revision))
  }

  func testWriterAlternatesSlotsEvenWhenRevisionsSkip() throws {
    let run = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"
    let path = root.appendingPathComponent("context.bin").path
    let store = try ContextStore(path: path)
    // Debouncing coalesces revisions, so on-disk revisions are 1, 3, 5 (all odd).
    try store.write(snapshot(run, 1, subject: "a"), durability: .normal)
    try store.write(snapshot(run, 3, subject: "b"), durability: .critical)
    try store.write(snapshot(run, 5, subject: "c"), durability: .normal)
    var bytes = [UInt8](try Data(contentsOf: URL(fileURLWithPath: path)))
    XCTAssertEqual(bytes.count, 2048)
    XCTAssertEqual(ContextStore.read(path: path, expectedRunId: run)?.snapshot.contextRevision, 5)
    // Destroy the newest slot (revision 5 lives in slot 0): revision 3 must still be there.
    for i in 20..<60 { bytes[i] = 0xEE }
    try Data(bytes).write(to: URL(fileURLWithPath: path))
    let recovered = ContextStore.read(path: path, expectedRunId: run)
    XCTAssertEqual(recovered?.snapshot.contextRevision, 3)
    XCTAssertEqual(recovered?.snapshot.subjectId, "b")
    XCTAssertEqual(recovered?.otherSlotInvalid, true)
  }

  func testRunSidecarsAreIsolated() throws {
    let paths = ArgusPaths(root: root)
    let runA = "aaaaaaaa-0000-4000-8000-000000000001"
    let runB = "bbbbbbbb-0000-4000-8000-000000000002"
    for (run, subject) in [(runA, "alice"), (runB, "bob")] {
      try FileManager.default.createDirectory(at: paths.runDir(run), withIntermediateDirectories: true)
      let store = try ContextStore(path: paths.contextFile(run).path)
      try store.write(snapshot(run, 2, subject: subject), durability: .normal)
    }
    XCTAssertEqual(CrashedRun.load(runId: runA, paths: paths).recovery?.snapshot.subjectId, "alice")
    XCTAssertEqual(CrashedRun.load(runId: runB, paths: paths).recovery?.snapshot.subjectId, "bob")
    // A sidecar copied into the wrong run directory is rejected rather than trusted.
    try FileManager.default.removeItem(at: paths.contextFile(runA))
    try FileManager.default.copyItem(at: paths.contextFile(runB), to: paths.contextFile(runA))
    XCTAssertNil(CrashedRun.load(runId: runA, paths: paths).recovery)
    XCTAssertNil(CrashedRun.load(runId: "../../etc", paths: paths).recovery)
  }

  func testMissingSidecarYieldsUncertainFragmentWithoutForeignContext() {
    let paths = ArgusPaths(root: root)
    let fragment = ReportFragment.build(
      ReportFragment.Input(
        installationId: "11111111-2222-4333-8444-555555555555",
        processRunId: "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", collectorReportId: "report-1",
        occurredAtMs: 1_794_477_600_000, platform: "ios", report: ["format": "kscrash_json"],
        run: CrashedRun.load(runId: "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", paths: paths), revisionAtCrash: 3))
    XCTAssertEqual(fragment["event_id"] as? String, "1fa492f3-7846-5ca3-8bdf-8e0f4a78c7e5")
    XCTAssertNil(fragment["subject_id"])
    XCTAssertNil(fragment["session_id"])
    let context = fragment["crash_context"] as? [String: Any]
    XCTAssertEqual(context?["uncertain"] as? Bool, true)
    XCTAssertEqual(fragment["uncertain_reasons"] as? [String], ["context_missing"])
  }

  /// A run that died before native start recorded any revision (a crash during application start)
  /// had no context to lose: no sidecar is then not a loss.
  func testMissingSidecarOfARunThatNeverHadContextIsCertain() {
    let paths = ArgusPaths(root: root)
    let fragment = ReportFragment.build(
      ReportFragment.Input(
        installationId: "11111111-2222-4333-8444-555555555555",
        processRunId: "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", collectorReportId: "report-1",
        occurredAtMs: 1_794_477_600_000, platform: "ios", report: ["format": "kscrash_json"],
        run: CrashedRun.load(runId: "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", paths: paths)))
    XCTAssertEqual((fragment["crash_context"] as? [String: Any])?["uncertain"] as? Bool, false)
    XCTAssertNil(fragment["uncertain_reasons"])
  }
}

final class RunRetentionTests: XCTestCase {
  func testRetentionKeepsCurrentPinnedAndNewest() {
    let day: Int64 = 24 * 3600 * 1000
    let now: Int64 = 100 * day
    let entries = [
      RunRetention.Entry(runId: "current", startedAtMs: now, pinned: false),
      RunRetention.Entry(runId: "new1", startedAtMs: now - 1, pinned: false),
      RunRetention.Entry(runId: "new2", startedAtMs: now - 2, pinned: false),
      RunRetention.Entry(runId: "old-unpinned", startedAtMs: now - 3, pinned: false),
      RunRetention.Entry(runId: "old-pinned", startedAtMs: now - 4, pinned: true),
      RunRetention.Entry(runId: "ancient-pinned", startedAtMs: now - 15 * day, pinned: true),
    ]
    let deleted = RunRetention.runsToDelete(entries: entries, currentRunId: "current", nowMs: now, maxRuns: 2)
    XCTAssertEqual(Set(deleted), ["old-unpinned", "ancient-pinned"])
  }
}
