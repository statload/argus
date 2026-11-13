// Test-only crash triggers. Never ship this module in a real app.

import ExpoModulesCore
import Foundation

enum CrashLab {
  static let preJsKey = "dev.argus.example.crashlab.preJsCrash"
  static let corruptReportsKey = "dev.argus.example.crashlab.corruptReports"

  /// A genuine native crash: write through an invalid pointer (EXC_BAD_ACCESS / SIGSEGV).
  /// `@inline(never)` keeps a recognisable frame for the dSYM check.
  @inline(never)
  static func crashNow() {
    let pointer = UnsafeMutablePointer<Int>(bitPattern: 0x10)!
    pointer.pointee = 42
  }

  static var applicationSupport: URL {
    FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
  }
  static var documents: URL {
    FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
  }

  /// Overwrites the start of `url` with bytes that are no valid header of anything (SQLite, MMKV,
  /// the core's log, a KSCrash JSON report). The file keeps its length.
  @discardableResult
  static func corrupt(_ url: URL) -> Bool {
    guard let handle = try? FileHandle(forWritingTo: url) else { return false }
    defer { try? handle.close() }
    let size = (try? FileManager.default.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.intValue ?? 0
    let garbage = Data((0..<max(64, min(size, 4096))).map { UInt8(truncatingIfNeeded: ($0 &* 131) ^ 0x5A) })
    try? handle.seek(toOffset: 0)
    handle.write(garbage)
    handle.synchronizeFile()
    return true
  }

  /// Every regular file below `dir` (bounded depth), for "corrupt every report".
  static func files(below dir: URL) -> [URL] {
    guard let walker = FileManager.default.enumerator(at: dir, includingPropertiesForKeys: [.isRegularFileKey]) else { return [] }
    return walker.compactMap { $0 as? URL }.filter { (try? $0.resourceValues(forKeys: [.isRegularFileKey]).isRegularFile) == true }
  }
}

public class CrashLabModule: Module {
  public func definition() -> ModuleDefinition {
    Name("CrashLab")

    Function("crashNative") {
      DispatchQueue.main.async { CrashLab.crashNow() }
    }

    // An uncaught NSException whose reason carries personal data: the scrubber's test case.
    Function("crashWithPersonalData") {
      DispatchQueue.main.async {
        NSException(
          name: NSExceptionName("ArgusCrashLabException"),
          reason: "Argus crash lab: payment failed for qa.person@example.com, card 4111 1111 1111 1111", userInfo: nil
        ).raise()
      }
    }

    // A real main-thread hang (not a crash): the main run loop does not turn for `ms`.
    Function("blockMainThread") { (ms: Double) in
      DispatchQueue.main.async { Thread.sleep(forTimeInterval: ms / 1000) }
    }

    // An ordinary process end: `exit(0)`, the way an app quits itself. Not a crash.
    Function("exitClean") {
      DispatchQueue.main.async { exit(0) }
    }

    // Automation hook: `SIMCTL_CHILD_ARGUS_SCENARIO=native xcrun simctl launch …` runs one row of
    // the crash matrix without touching the screen.
    Function("scenario") { () -> String in
      ProcessInfo.processInfo.environment["ARGUS_SCENARIO"] ?? ""
    }

    // Automation hook: the matrix configuration of this launch (`ARGUS_CONFIG`, see src/argus.ts).
    Function("config") { () -> String in
      ProcessInfo.processInfo.environment["ARGUS_CONFIG"] ?? ""
    }

    Function("armPreJsCrash") {
      UserDefaults.standard.set(true, forKey: CrashLab.preJsKey)
      UserDefaults.standard.synchronize()
    }

    // The NEXT launch overwrites every stored crash report before anything reads it.
    Function("armCorruptReports") {
      UserDefaults.standard.set(true, forKey: CrashLab.corruptReportsKey)
      UserDefaults.standard.synchronize()
    }

    // Corrupts one of the queues in place and ends the process, so nothing rewrites the file
    // before the next launch opens it. `target`: sqlite | mmkv | core.
    Function("corruptQueueAndExit") { (target: String) -> Bool in
      var urls: [URL] = []
      switch target {
      case "sqlite": urls = [CrashLab.documents.appendingPathComponent("SQLite/argus-spool.db")]
      case "mmkv": urls = [CrashLab.documents.appendingPathComponent("mmkv/argus-spool")]
      case "core": urls = [CrashLab.applicationSupport.appendingPathComponent("argus/core/queue.log")]
      default: return false
      }
      let done = urls.filter { FileManager.default.fileExists(atPath: $0.path) }.map(CrashLab.corrupt).contains(true)
      DispatchQueue.main.async { exit(0) }
      return done
    }
  }
}
