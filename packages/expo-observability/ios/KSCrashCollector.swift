// The only file that touches KSCrash. API verified against the KSCrash 2.6.1 tag
// (Sources/KSCrashRecording/include/{KSCrash,KSCrashConfiguration,KSCrashReportStore,
// KSCrashMonitorType,KSCrash+UserInfo,KSCrashC}.h).
//
// Crash-time behaviour: NO Argus callback is registered (willWrite/isWriting/didWrite are left
// NULL). Correlation is data-only:
//   * `userInfoJSON` puts `argus_process_run_id` (+ static build identity) into the report's `user`
//     section at install time;
//   * the per-key user-info API (an mmap'd sidecar KSCrash stitches in when the report is read)
//     carries the newest in-memory `argus_context_revision`.
// Both are written during normal execution; nothing of ours runs in the crash handler.

import Foundation

#if canImport(KSCrashRecording)
  import KSCrashRecording  // Swift Package Manager product name
#elseif canImport(KSCrash)
  import KSCrash  // CocoaPods module name
#endif

final class KSCrashCollector: ArgusCrashCollector {
  /// Keep in sync with the `KSCrash/Recording` pin in ArgusObservability.podspec.
  static let pinnedVersion = "2.6.1"

  private var currentCollectorRunId: String?
  private(set) var unreadableDeleted = 0

  var collectorName: String { "kscrash" }
  var collectorVersion: String { KSCrashCollector.pinnedVersion }

  func install(installPath: String, processRunId: String, buildInfo: [String: String], maxReports: Int) throws
    -> String?
  {
    let config = KSCrashConfiguration()
    // App-private, non-purgeable (the KSCrash default is Library/Caches, which iOS may evict).
    config.installPath = installPath

    // Fatal crash detectors only. Deliberately NOT enabled:
    //   .watchdog (hang detection / watchdog terminations), .termination (OOM & resource
    //   terminations — an OS kill is not a crash), .zombie, .userReported, profiler/MetricKit plugins.
    // KSCrash force-enables its infrastructure monitors (system, application state, user info,
    // resource snapshot); with `enableCPUExceptionReporting = false` they emit no reports.
    config.monitors = [.machException, .signal, .cppException, .nsException]

    config.enableMemoryIntrospection = false  // no ObjC object / C string contents near registers
    config.doNotIntrospectClasses = nil
    config.enableQueueNameSearch = false
    config.addConsoleLogToReport = false
    config.printPreviousLogOnStartup = false
    config.enableHangReporting = false
    config.enableCPUExceptionReporting = false
    // React Native / Hermes throw C++ exceptions on normal (non-crash) paths; swapping __cxa_throw
    // would capture a backtrace on every throw.
    config.enableSwapCxaThrow = false
    // Only images referenced by a backtrace: all that symbolication needs, and it keeps the
    // report under the 512 KiB crash-event limit.
    config.enableCompactBinaryImages = true
    config.plugins = nil

    var userInfo: [String: Any] = buildInfo
    userInfo[KSCrashReportMapper.userKeyRunId] = processRunId
    config.userInfoJSON = userInfo

    // Size cap of the crash store. Reports are only ever deleted by `ackReports`, or by KSCrash
    // itself when this cap is exceeded (oldest first).
    config.reportStoreConfiguration.maxReportCount = maxReports
    config.reportStoreConfiguration.reportCleanupPolicy = .never

    try KSCrash.shared.install(with: config)
    let runId = String(cString: kscrash_getRunID())
    currentCollectorRunId = runId.isEmpty ? nil : runId
    return currentCollectorRunId
  }

  func recordRevision(_ revision: UInt64) {
    KSCrash.shared.setUserInfo(UInt(truncatingIfNeeded: revision), forKey: KSCrashReportMapper.userKeyRevision)
  }

  func pendingReports() -> [(storeId: Int64, report: [String: Any])] {
    guard let store = KSCrash.shared.reportStore else { return [] }
    var out = [(storeId: Int64, report: [String: Any])]()
    for number in store.reportIDs {
      let id = number.int64Value
      guard let report = store.report(for: id)?.value else {
        // Unreadable (overwritten, torn, not JSON): it can never become a report, and left in
        // place it would count as pending forever and take a slot of `maxReportCount`.
        store.deleteReport(with: id)
        unreadableDeleted += 1
        continue
      }
      // A report that belongs to the live run may still be updated; never hand it out.
      if let runId = (report["report"] as? [String: Any])?["run_id"] as? String, runId == currentCollectorRunId {
        continue
      }
      out.append((storeId: id, report: report))
    }
    return out
  }

  func pendingReportCount() -> Int {
    guard let store = KSCrash.shared.reportStore else { return 0 }
    return store.reportCount
  }

  func deleteReport(storeId: Int64) {
    KSCrash.shared.reportStore?.deleteReport(with: storeId)
  }

  func cleanupAfterAck() {
    // We deliver reports ourselves, so KSCrash's own per-run sidecars must be collected manually.
    KSCrash.shared.reportStore?.cleanupOrphanedRunSidecars()
  }
}

/// Entry point shared by the app-launch hook and the JS module.
public enum ArgusNative {
  /// Version of this package; reported as the SDK version of batches the core builds.
  static let sdkVersion = "0.6.0-rc.0"

  @discardableResult
  public static func ensureStarted(origin: ArgusCapture.StartOrigin) -> Bool {
    let config = ArgusNativeConfig.from(info: Bundle.main.infoDictionary, bundleId: Bundle.main.bundleIdentifier)
    return ArgusCapture.shared.start(
      config: config, collector: KSCrashCollector(), origin: origin,
      coreOpener: { path, config in
        try ArgusCoreQueue.open(
          path: path, sdkName: "argus-rn", sdkVersion: ArgusNative.sdkVersion, environment: config.environment)
      })
  }
}
