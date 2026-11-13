// Coordinator for native capture on Apple platforms.
//
// Threading contract:
//   * `start` runs on the launch (main) thread and does only what must exist before any other code
//     runs: generate the in-memory process_run_id and install the crash collector.
//   * Everything else — installation id, run descriptor, context sidecar, drain, ack, retention —
//     runs on one private serial queue. Nothing here is called at crash time, and no crash-time
//     callback is registered with the collector.

import Foundation

public protocol ArgusCrashCollector: AnyObject {
  var collectorName: String { get }
  var collectorVersion: String { get }
  /// Installs crash capture synchronously and returns the collector's own run id, if it has one.
  /// `buildInfo` is static, non-personal build identity the collector embeds in every report.
  func install(installPath: String, processRunId: String, buildInfo: [String: String], maxReports: Int) throws
    -> String?
  /// Publishes the newest in-memory context revision through the collector's crash-safe key/value
  /// channel so a later report can tell whether the persisted sidecar was current.
  func recordRevision(_ revision: UInt64)
  /// Decoded reports from previous runs only (never the current run).
  func pendingReports() -> [(storeId: Int64, report: [String: Any])]
  func pendingReportCount() -> Int
  func deleteReport(storeId: Int64)
  func cleanupAfterAck()
  /// Reports of earlier runs the collector could not read and deleted (counted in health).
  var unreadableDeleted: Int { get }
}

extension ArgusCrashCollector {
  public var unreadableDeleted: Int { 0 }
}

public struct ArgusNativeConfig {
  public var enabled = true
  public var artifactSetId = ""
  public var release = ""
  public var maxReports = 10
  public var debounceMs = 500
  /// Opt-in: the Rust mobile core owns the event queue (docs/adr/0009-mobile-rust-core.md).
  public var rustCore = false
  /// Environment stamped on crash reports that native code queues itself (core path only).
  public var environment = ""

  public init() {}

  public static let plistEnabled = "ArgusNativeCaptureEnabled"
  public static let plistArtifactSetId = "ArgusArtifactSetId"
  public static let plistRelease = "ArgusRelease"
  public static let plistMaxReports = "ArgusMaxCrashReports"
  public static let plistRustCore = "ArgusRustCoreEnabled"
  public static let plistEnvironment = "ArgusEnvironment"

  /// Reads the keys the config plugin writes into Info.plist.
  public static func from(info: [String: Any]?, bundleId: String?) -> ArgusNativeConfig {
    var config = ArgusNativeConfig()
    let info = info ?? [:]
    if let enabled = info[plistEnabled] as? NSNumber { config.enabled = enabled.boolValue }
    config.artifactSetId = (info[plistArtifactSetId] as? String) ?? ""
    if let release = info[plistRelease] as? String, !release.isEmpty {
      config.release = release
    } else {
      let version = (info["CFBundleShortVersionString"] as? String) ?? "0"
      let build = (info["CFBundleVersion"] as? String) ?? "0"
      config.release = "\(bundleId ?? "app")@\(version)+\(build)"
    }
    if let limit = info[plistMaxReports] as? NSNumber { config.maxReports = min(max(limit.intValue, 1), 50) }
    if let core = info[plistRustCore] as? NSNumber { config.rustCore = core.boolValue }
    config.environment = (info[plistEnvironment] as? String) ?? ""
    return config
  }
}

public struct ArgusCaptureError: Error, CustomStringConvertible {
  public let code: String
  public let message: String
  public var description: String { "\(code): \(message)" }
}

public final class ArgusCapture {
  public enum StartOrigin: String {
    case appLaunch = "app_launch"
    case javascript = "javascript"
  }

  public static let shared = ArgusCapture()
  static let contextKeys: Set<String> = ["session_id", "operation_id", "subject_id", "artifact_set_id", "release"]

  public let processRunId = UUID().uuidString.lowercased()
  private let queue = DispatchQueue(label: "dev.argus.capture", qos: .utility)
  private let startLock = NSLock()
  private let now: () -> Int64

  // Written once under startLock, read afterwards.
  private var started = false
  private var origin: StartOrigin?
  private var config = ArgusNativeConfig()
  private var collector: ArgusCrashCollector?
  private var collectorInstalled = false
  private var paths: ArgusPaths?
  private var startedAtMs: Int64 = 0

  // Queue-confined state.
  private var installationId: String?
  private var store: ContextStore?
  private var current: ContextSnapshot
  private var persistedRevision: UInt64 = 0
  private var lastPersistAtMs: Int64?
  private var flushScheduled = false
  private var debounceMs = 500
  private var eventIdToStoreId = [String: Int64]()
  private var errors = [[String: Any]]()
  private var counters = [String: Int]()

  // The Rust core's queue (opt-in). `coreQueue` and the counters are queue-confined; the decision
  // whether this run uses the core is read from the JS thread too and has its own lock.
  public typealias CoreOpener = (_ path: String, _ config: ArgusNativeConfig) throws -> ArgusEventQueue
  private var coreOpener: CoreOpener?
  private var coreQueue: ArgusEventQueue?
  private var coreError: String?
  private var movedReports = 0
  private enum CoreDecision { case pending, on, off }
  private let coreLock = NSLock()
  private var coreDecision = CoreDecision.off
  private let coreDecided = DispatchSemaphore(value: 0)

  public init(now: @escaping () -> Int64 = { Int64(Date().timeIntervalSince1970 * 1000) }) {
    self.now = now
    self.current = ContextSnapshot(processRunId: processRunId)
  }

  // MARK: - start

  public static func defaultRoot() -> URL {
    let base =
      FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
      ?? URL(fileURLWithPath: NSTemporaryDirectory())
    return base.appendingPathComponent("argus", isDirectory: true)
  }

  /// Idempotent. The first call wins; later calls (e.g. JS `install()` after the app-launch hook)
  /// are no-ops. Returns true when this call performed the start.
  @discardableResult
  public func start(
    config: ArgusNativeConfig, collector: ArgusCrashCollector?, root: URL = ArgusCapture.defaultRoot(),
    origin: StartOrigin, coreOpener: CoreOpener? = nil
  ) -> Bool {
    startLock.lock()
    if started {
      startLock.unlock()
      return false
    }
    started = true
    self.origin = origin
    self.config = config
    self.coreOpener = coreOpener
    if config.enabled, config.rustCore, coreOpener != nil { setCoreDecision(.pending) }
    self.paths = ArgusPaths(root: root)
    self.startedAtMs = now()
    // Synchronously, before anything can crash: this run starts with the consent the app last set
    // (`setConsent` updates it). A run that dies before JavaScript must still be judged by the
    // decision that held when it ran, not by whatever the next launch decides. Two tiny files.
    if config.enabled, let consent = ConsentPolicy.read(self.paths!.consentFile) {
      try? FileManager.default.createDirectory(at: self.paths!.runDir(processRunId), withIntermediateDirectories: true)
      try? Data((consent + "\n").utf8).write(to: self.paths!.runConsentFile(processRunId), options: .atomic)
    }
    var collectorRunId: String?
    var installError: String?
    if config.enabled, let collector = collector {
      self.collector = collector
      do {
        collectorRunId = try collector.install(
          installPath: root.appendingPathComponent("kscrash", isDirectory: true).path,
          processRunId: processRunId,
          buildInfo: [
            KSCrashReportMapper.userKeyArtifactSetId: config.artifactSetId,
            KSCrashReportMapper.userKeyRelease: config.release,
          ].filter { !$0.value.isEmpty },
          maxReports: config.maxReports)
        collectorInstalled = true
      } catch {
        installError = String(describing: error)
      }
    }
    startLock.unlock()

    queue.async { [self] in
      if let installError = installError { recordError("collector_install", installError) }
      bootstrap(collectorRunId: collectorRunId)
    }
    return true
  }

  private func bootstrap(collectorRunId: String?) {
    guard let paths = paths else { return }
    debounceMs = config.debounceMs
    do {
      try FileManager.default.createDirectory(at: paths.runDir(processRunId), withIntermediateDirectories: true)
      var rootURL = paths.root
      var values = URLResourceValues()
      values.isExcludedFromBackup = true  // installation id must not migrate to another device
      try? rootURL.setResourceValues(values)

      let info = Bundle.main.infoDictionary ?? [:]
      let meta = RunMeta(
        processRunId: processRunId, startedAtMs: startedAtMs, pid: getpid(),
        processName: ProcessInfo.processInfo.processName, platform: ArgusDevice.platform,
        artifactSetId: config.artifactSetId, release: config.release, collectorRunId: collectorRunId,
        device: ArgusDevice.current(),
        app: RunApp(
          version: (info["CFBundleShortVersionString"] as? String) ?? "",
          build: (info["CFBundleVersion"] as? String) ?? ""))
      try RunStore.writeMeta(meta, paths: paths)  // first: shrinks the "run without descriptor" window
      installationId = try RunStore.loadOrCreateInstallationId(paths: paths)

      store = try ContextStore(path: paths.contextFile(processRunId).path)
      current.artifactSetId = config.artifactSetId
      current.release = config.release
      current.identityEpoch = RunStore.readIdentityEpoch(paths: paths)
      current.contextRevision = 1
      current.updatedAtMs = now()
      collector?.recordRevision(1)
      _ = flushNow(durability: .normal)
    } catch {
      recordError("bootstrap", String(describing: error))
    }
    openCore()
    // Before JavaScript exists: reports of previous runs go into the queue now — but only when
    // the JS SDK of this installation said so the last time it claimed the queue. Without a claim
    // nobody would ever send them; with a `beforeSend` hook JavaScript has to see them first.
    if coreQueue != nil, (try? Data(contentsOf: paths.coreClaimedFile)) == ArgusCapture.claimMovesReports {
      moveReportsToCore()
    }
    pruneRuns()
  }

  // MARK: - Rust core (opt-in)

  private func setCoreDecision(_ decision: CoreDecision) {
    coreLock.lock()
    let wasPending = coreDecision == .pending
    coreDecision = decision
    coreLock.unlock()
    if wasPending && decision != .pending { coreDecided.signal() }
  }

  /// Opens the queue file. Whatever goes wrong, capture continues exactly as without the core.
  private func openCore() {
    guard config.enabled, config.rustCore, let opener = coreOpener, let paths = paths else { return }
    do {
      try FileManager.default.createDirectory(at: paths.coreDir, withIntermediateDirectories: true)
      coreQueue = try opener(paths.coreQueueFile.path, config)
      setCoreDecision(.on)
    } catch {
      coreError = String(String(describing: error).prefix(300))
      recordError("core_open", String(describing: error))
      setCoreDecision(.off)
    }
  }

  /// Content of the claim marker: may native code queue crash reports itself, before JS starts?
  static let claimMovesReports = Data("crash_reports_before_js=1\n".utf8)
  static let claimLeavesReports = Data("crash_reports_before_js=0\n".utf8)

  /// Asked by the JS SDK, synchronously, before it chooses its queue. True means: native code owns
  /// the queue in this run and JS must use it. Waits (bounded) for the open attempt of this start;
  /// an answer of false is final for the run, so both sides always agree.
  ///
  /// `crashReportsBeforeJs`: the SDK has no hook that must see crash reports first, so native code
  /// may scrub and queue them itself — now, and before JavaScript on later launches (remembered in
  /// the claim marker). False keeps them in the collector's store for the SDK's drain.
  public func claimNativeQueue(crashReportsBeforeJs: Bool) -> Bool {
    coreLock.lock()
    var decision = coreDecision
    coreLock.unlock()
    if decision == .pending {
      _ = coreDecided.wait(timeout: .now() + .seconds(2))
      coreLock.lock()
      if coreDecision == .pending { coreDecision = .off }  // too slow: this run stays on the JS queue
      decision = coreDecision
      coreLock.unlock()
      if decision != .pending { coreDecided.signal() }  // let a later caller through as well
    }
    guard decision == .on else { return false }
    queue.async { [self] in
      guard coreQueue != nil, let paths = paths else { return }
      let marker = crashReportsBeforeJs ? ArgusCapture.claimMovesReports : ArgusCapture.claimLeavesReports
      if (try? Data(contentsOf: paths.coreClaimedFile)) != marker {
        do { try marker.write(to: paths.coreClaimedFile, options: .atomic) } catch { recordError("core_claim", String(describing: error)) }
      }
      if crashReportsBeforeJs { moveReportsToCore() }
    }
    return true
  }

  private func coreIsOn() -> Bool {
    coreLock.lock()
    defer { coreLock.unlock() }
    return coreDecision == .on
  }

  /// Next-launch path with the core: every pending report of a previous run becomes a `crash`
  /// event, is scrubbed and appended to the queue — all inside the core — and only then leaves
  /// the collector's store. A report the core did not take stays where it is and is drained by
  /// JavaScript as before.
  private func moveReportsToCore() {
    guard let core = coreQueue, coreIsOn() else { return }
    purgeWithheld()
    var removed = 0
    for item in collectPending() {
      let request: [String: Any] = [
        "report": item.fragment, "now_ms": now(), "mono_ms": Int64(ProcessInfo.processInfo.systemUptime * 1000),
      ]
      do {
        let result = try core.call(ArgusCoreOp.enqueueCrashReport, object: request)
        let status = result["status"] as? String
        let reason = (result["reason"] as? String) ?? ""
        if status == "queued" {
          movedReports += 1
        } else if reason == "spool_error" {
          bump("core_report_kept:spool_error")
          continue  // the queue could not take it now; it is still in the collector's store
        } else {
          // Not an event, or it cannot be made to fit: no later attempt would end differently.
          bump("core_report_dropped:\(reason)")
        }
      } catch let error as ArgusCoreError where error.status == ArgusCoreError.invalidEvent {
        bump("core_report_dropped:invalid_event")
      } catch {
        coreError = String(String(describing: error).prefix(300))
        recordError("core_enqueue", String(describing: error))
        break
      }
      collector?.deleteReport(storeId: item.storeId)
      if let id = item.fragment["event_id"] as? String { eventIdToStoreId.removeValue(forKey: id) }
      removed += 1
    }
    if removed > 0 {
      collector?.cleanupAfterAck()
      pruneRuns()
    }
  }

  /// One queue operation for the JS SDK (`nativeQueue*` of the module), on the capture queue.
  public func coreCall(
    _ operation: UInt32, _ request: Data, completion: @escaping (Result<Data, ArgusCaptureError>) -> Void
  ) {
    queue.async { [self] in
      guard let core = coreQueue, coreIsOn() else {
        completion(.failure(ArgusCaptureError(code: "ERR_ARGUS_CORE_UNAVAILABLE", message: "the native queue is not open")))
        return
      }
      do {
        completion(.success(try core.call(operation, request)))
      } catch {
        coreError = String(String(describing: error).prefix(300))
        bump("error:core_call")
        completion(.failure(ArgusCaptureError(code: "ERR_ARGUS_CORE", message: String(describing: error))))
      }
    }
  }

  private func coreHealth() -> [String: Any] {
    var out: [String: Any] = [
      "enabled": config.rustCore,
      "available": coreQueue != nil && coreIsOn(),
      "moved_reports": movedReports,
      "last_error": coreError ?? NSNull(),
    ]
    if let abi = ArgusCoreQueue.linkedAbiVersion { out["abi_version"] = Int(abi) }
    if let core = coreQueue, coreIsOn(), let size = try? core.call(ArgusCoreOp.queueSize, object: [:]) {
      out["queue"] = ["count": size["count"] ?? 0, "bytes": size["bytes"] ?? 0]
    }
    return out
  }

  // MARK: - context

  /// `set` values replace fields, `clear` empties them, anything not mentioned is unchanged.
  /// A changed subject_id bumps the identity epoch and is always written durably.
  public func persistContext(
    set: [String: String], clear: [String], critical: Bool,
    completion: @escaping (Result<[String: Any], ArgusCaptureError>) -> Void
  ) {
    queue.async { [self] in
      var next = current
      for (key, value) in set where ArgusCapture.contextKeys.contains(key) { ArgusCapture.assign(&next, key, value) }
      for key in clear where ArgusCapture.contextKeys.contains(key) { ArgusCapture.assign(&next, key, "") }
      if next == current {
        completion(.success(persistResult(durable: persistedRevision == current.contextRevision)))
        return
      }
      let subjectChanged = next.subjectId != current.subjectId
      if subjectChanged { next.identityEpoch = bumpIdentityEpoch(from: current.identityEpoch) }
      commit(next)
      if critical || subjectChanged {
        if flushNow(durability: .critical) {
          completion(.success(persistResult(durable: true)))
        } else {
          completion(.failure(ArgusCaptureError(code: "ERR_ARGUS_PERSIST", message: "context snapshot could not be written")))
        }
      } else {
        scheduleFlush()
        completion(.success(persistResult(durable: false)))
      }
    }
  }

  /// Logout: advance the identity epoch FIRST, then clear subject/session/operation, durably.
  public func resetIdentity(completion: @escaping (Result<[String: Any], ArgusCaptureError>) -> Void) {
    queue.async { [self] in
      var next = current
      next.identityEpoch = bumpIdentityEpoch(from: current.identityEpoch)
      next.subjectId = ""
      next.sessionId = ""
      next.operationId = ""
      commit(next)
      if flushNow(durability: .critical) {
        completion(.success(persistResult(durable: true)))
      } else {
        completion(.failure(ArgusCaptureError(code: "ERR_ARGUS_PERSIST", message: "identity reset could not be written")))
      }
    }
  }

  private static func assign(_ snapshot: inout ContextSnapshot, _ key: String, _ value: String) {
    switch key {
    case "session_id": snapshot.sessionId = clip(value, ContextSnapshotCodec.maxIdBytes)
    case "operation_id": snapshot.operationId = clip(value, ContextSnapshotCodec.maxIdBytes)
    case "subject_id": snapshot.subjectId = clip(value, ContextSnapshotCodec.maxIdBytes)
    case "artifact_set_id": snapshot.artifactSetId = clip(value, ContextSnapshotCodec.maxIdBytes)
    case "release": snapshot.release = clip(value, ContextSnapshotCodec.maxReleaseBytes)
    default: break
    }
  }

  /// Clip in memory exactly as the codec would on disk, so "no change" detection stays truthful.
  private static func clip(_ value: String, _ maxBytes: Int) -> String {
    if value.utf8.count <= maxBytes { return value }
    return String(decoding: ContextSnapshotCodec.truncatedUTF8(value, maxBytes: maxBytes), as: UTF8.self)
  }

  private func commit(_ next: ContextSnapshot) {
    var next = next
    next.contextRevision = current.contextRevision + 1
    next.updatedAtMs = now()
    current = next
    collector?.recordRevision(next.contextRevision)
  }

  private func bumpIdentityEpoch(from epoch: UInt64) -> UInt64 {
    let next = epoch + 1
    if let paths = paths {
      do { try RunStore.writeIdentityEpoch(next, paths: paths) } catch { recordError("identity_epoch", String(describing: error)) }
    }
    return next
  }

  private func scheduleFlush() {
    if flushScheduled { return }
    flushScheduled = true
    // Bounded: the first pending update is on disk at most `debounceMs` later; later updates
    // inside the window ride along and do not push the deadline out.
    queue.asyncAfter(deadline: .now() + .milliseconds(debounceMs)) { [self] in
      flushScheduled = false
      if persistedRevision != current.contextRevision { _ = flushNow(durability: .normal) }
    }
  }

  private func flushNow(durability: ContextStore.Durability) -> Bool {
    guard let store = store else {
      bump("context_write_skipped")
      return false
    }
    do {
      try store.write(current, durability: durability)
      persistedRevision = current.contextRevision
      lastPersistAtMs = now()
      return true
    } catch {
      recordError("context_write", String(describing: error))
      return false
    }
  }

  private func persistResult(durable: Bool) -> [String: Any] {
    var out: [String: Any] = [
      "context_revision": Int64(clamping: current.contextRevision),
      "identity_epoch": Int64(clamping: current.identityEpoch),
      "durable": durable,
    ]
    if durable, let at = lastPersistAtMs { out["persisted_at"] = ArgusTime.iso8601(ms: at) }
    return out
  }

  // MARK: - install / run info

  public func install(options: [String: Any], completion: @escaping ([String: Any]) -> Void) {
    queue.async { [self] in
      if let ms = options["context_debounce_ms"] as? NSNumber { debounceMs = min(max(ms.intValue, 50), 5000) }
      completion(runInfoLocked())
    }
  }

  public func runInfo(completion: @escaping ([String: Any]) -> Void) {
    queue.async { [self] in completion(runInfoLocked()) }
  }

  private func runInfoLocked() -> [String: Any] {
    var out: [String: Any] = [
      "process_run_id": processRunId,
      "installation_id": installationId ?? NSNull(),
      "started_at": ArgusTime.iso8601(ms: startedAtMs),
      "platform": ArgusDevice.platform,
      "native_capture_installed": collectorInstalled,
      "installed_before_js": origin == .appLaunch,
      "context_revision": Int64(clamping: current.contextRevision),
      "identity_epoch": Int64(clamping: current.identityEpoch),
    ]
    if !current.artifactSetId.isEmpty { out["artifact_set_id"] = current.artifactSetId }
    if !current.release.isEmpty { out["release"] = current.release }
    return out
  }

  // MARK: - drain / ack

  private struct Pending {
    let storeId: Int64
    let runId: String?
    let fragment: [String: Any]
  }

  private func collectPending() -> [Pending] {
    guard let paths = paths, let installationId = installationId, let collector = collector, collectorInstalled else {
      return []
    }
    var out = [Pending]()
    for item in collector.pendingReports() {
      let extracted = KSCrashReportMapper.extract(report: item.report, storeId: item.storeId)
      var runId = extracted.argusRunId
      var certain = runId != nil
      if runId == nil, let collectorRunId = extracted.collectorRunId,
        let meta = RunStore.findRun(collectorRunId: collectorRunId, paths: paths)
      {
        runId = meta.processRunId
        certain = false
      }
      if runId == processRunId { continue }  // a report of the live run is not final yet
      let run = CrashedRun.load(runId: runId, paths: paths)
      let occurred =
        extracted.occurredAtMs ?? run.recovery?.snapshot.updatedAtMs ?? run.meta?.startedAtMs ?? now()
      let fragment = ReportFragment.build(
        ReportFragment.Input(
          installationId: installationId, processRunId: runId,
          collectorReportId: extracted.collectorReportId, occurredAtMs: occurred,
          platform: run.meta?.platform ?? ArgusDevice.platform,
          report: [
            "format": KSCrashReportMapper.format, "version": extracted.reportVersion,
            "payload": extracted.payload,
          ],
          run: run, revisionAtCrash: extracted.revisionAtCrash, runResolutionCertain: certain,
          disposition: .crash, reportTrimmed: extracted.trimmed,
          fallbackArtifactSetId: extracted.argusArtifactSetId, fallbackRelease: extracted.argusRelease))
      out.append(Pending(storeId: item.storeId, runId: runId, fragment: fragment))
    }
    return out
  }

  public func drainReports(completion: @escaping ([[String: Any]]) -> Void) {
    queue.async { [self] in
      purgeWithheld()
      let pending = collectPending()
      for item in pending {
        if let id = item.fragment["event_id"] as? String { eventIdToStoreId[id] = item.storeId }
      }
      completion(pending.map { $0.fragment })
    }
  }

  // MARK: - consent

  /// Persists the user's decision for the next launches (read before JavaScript) and for this run.
  public func setConsent(granted: Bool, completion: @escaping (Result<[String: Any], ArgusCaptureError>) -> Void) {
    queue.async { [self] in
      guard let paths = paths else {
        completion(.failure(ArgusCaptureError(code: "ERR_ARGUS_PERSIST", message: "native capture did not start")))
        return
      }
      do {
        let data = ConsentPolicy.encode(granted: granted)
        try AtomicFile.write(data, to: paths.consentFile)
        try FileManager.default.createDirectory(at: paths.runDir(processRunId), withIntermediateDirectories: true)
        try AtomicFile.write(data, to: paths.runConsentFile(processRunId))
        if !granted { purgeWithheld() }
        completion(.success(["consent": granted ? ConsentPolicy.granted : ConsentPolicy.withheld, "durable": true]))
      } catch {
        recordError("consent", String(describing: error))
        completion(.failure(ArgusCaptureError(code: "ERR_ARGUS_PERSIST", message: "consent could not be written")))
      }
    }
  }

  /// Deletes, unsent, every report that consent does not allow to leave the device (see
  /// `ConsentPolicy.mustDelete`). Runs before every drain and before the core takes reports.
  private func purgeWithheld() {
    guard let paths = paths else { return }
    let current = ConsentPolicy.read(paths.consentFile)
    var deleted = 0
    for item in collectPending() {
      let run = item.runId.flatMap { ConsentPolicy.read(paths.runConsentFile($0)) }
      guard ConsentPolicy.mustDelete(current: current, run: run) else { continue }
      collector?.deleteReport(storeId: item.storeId)
      if let id = item.fragment["event_id"] as? String { eventIdToStoreId.removeValue(forKey: id) }
      deleted += 1
      bump("consent_report_deleted")
    }
    if deleted > 0 {
      collector?.cleanupAfterAck()
      pruneRuns()
    }
  }

  /// The ONLY path that deletes a report from the local store.
  public func ackReports(ids: [String], completion: @escaping () -> Void) {
    queue.async { [self] in
      if ids.contains(where: { eventIdToStoreId[$0.lowercased()] == nil }) {
        // ACK without a drain in this process (e.g. ids persisted by JS across a restart).
        for item in collectPending() {
          if let id = item.fragment["event_id"] as? String { eventIdToStoreId[id] = item.storeId }
        }
      }
      var deleted = 0
      for id in ids {
        if let storeId = eventIdToStoreId.removeValue(forKey: id.lowercased()) {
          collector?.deleteReport(storeId: storeId)
          deleted += 1
        } else {
          bump("ack_unknown_id")
        }
      }
      if deleted > 0 {
        collector?.cleanupAfterAck()
        pruneRuns()
      }
      completion()
    }
  }

  private func pruneRuns() {
    guard let paths = paths else { return }
    let pinned = Set(collectPending().compactMap { $0.runId })
    let entries = RunStore.listRunIds(paths: paths).map { id -> RunRetention.Entry in
      let started =
        RunStore.readMeta(runId: id, paths: paths)?.startedAtMs
        ?? ((try? FileManager.default.attributesOfItem(atPath: paths.runDir(id).path)[.modificationDate] as? Date)
          .flatMap { $0 }.map { Int64($0.timeIntervalSince1970 * 1000) } ?? 0)
      return RunRetention.Entry(runId: id, startedAtMs: started, pinned: pinned.contains(id))
    }
    for id in RunRetention.runsToDelete(entries: entries, currentRunId: processRunId, nowMs: now()) {
      try? FileManager.default.removeItem(at: paths.runDir(id))
      bump("runs_pruned")
    }
  }

  // MARK: - health

  public func captureHealth(completion: @escaping ([String: Any]) -> Void) {
    queue.async { [self] in
      let collectorBytes = paths.map { RunStore.directorySize($0.collectorDir) } ?? 0
      let sidecarBytes = paths.map { RunStore.directorySize($0.runsDir) } ?? 0
      var out: [String: Any] = [
        "platform": ArgusDevice.platform,
        "capabilities": [
          "ios_kscrash": collectorInstalled,
          "android_uncaught": false,
          "android_exit_info": false,
          "android_tombstone": false,
        ],
        "native_capture_installed": collectorInstalled,
        "installed_before_js": origin == .appLaunch,
        "pending_report_count": collectorInstalled ? (collector?.pendingReportCount() ?? 0) : 0,
        "crash_store_bytes": [
          "collector": collectorBytes,
          "context_sidecars": sidecarBytes,
          "total": collectorBytes + sidecarBytes,
        ],
        "context_revision": Int64(clamping: current.contextRevision),
        "persisted_context_revision": Int64(clamping: persistedRevision),
        "identity_epoch": Int64(clamping: current.identityEpoch),
        "last_context_persist_at": lastPersistAtMs.map { ArgusTime.iso8601(ms: $0) as Any } ?? NSNull(),
        "counters": counters.merging(
          (collector?.unreadableDeleted ?? 0) > 0 ? ["unreadable_report_deleted": collector!.unreadableDeleted] : [:]
        ) { a, _ in a },
        "last_errors": errors,
        "core": coreHealth(),
        "consent": paths.flatMap { ConsentPolicy.read($0.consentFile) } ?? NSNull(),
      ]
      if let collector = collector {
        out["collector"] = ["name": collector.collectorName, "version": collector.collectorVersion]
      }
      completion(out)
    }
  }

  private func recordError(_ scope: String, _ message: String) {
    errors.append(["at": ArgusTime.iso8601(ms: now()), "scope": scope, "message": String(message.prefix(300))])
    if errors.count > 8 { errors.removeFirst(errors.count - 8) }
    bump("error:\(scope)")
  }

  private func bump(_ key: String) { counters[key, default: 0] += 1 }

  /// Test hook: run `body` after everything queued so far.
  func drainQueueForTesting() { queue.sync {} }
}

public enum ArgusDevice {
  public static var platform: String {
    #if os(iOS) || os(tvOS) || os(visionOS)
      return "ios"
    #else
      return "macos"
    #endif
  }

  public static func current() -> RunDevice {
    let v = ProcessInfo.processInfo.operatingSystemVersion
    #if os(iOS)
      let os = "iOS"
    #elseif os(tvOS)
      let os = "tvOS"
    #elseif os(visionOS)
      let os = "visionOS"
    #else
      let os = "macOS"
    #endif
    #if arch(arm64)
      let arch = "arm64"
    #elseif arch(x86_64)
      let arch = "x86_64"
    #else
      let arch = "unknown"
    #endif
    return RunDevice(
      os: os, osVersion: "\(v.majorVersion).\(v.minorVersion).\(v.patchVersion)", model: model(), arch: arch)
  }

  static func model() -> String {
    if let simulated = ProcessInfo.processInfo.environment["SIMULATOR_MODEL_IDENTIFIER"] { return simulated }
    var size = 0
    sysctlbyname("hw.machine", nil, &size, nil, 0)
    guard size > 0 else { return "unknown" }
    var buffer = [CChar](repeating: 0, count: size)
    sysctlbyname("hw.machine", &buffer, &size, nil, 0)
    return String(cString: buffer)
  }
}
