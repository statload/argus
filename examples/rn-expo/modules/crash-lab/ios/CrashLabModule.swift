// Test-only crash triggers. Never ship this module in a real app.

import ExpoModulesCore
import Foundation

enum CrashLab {
  static let preJsKey = "dev.argus.example.crashlab.preJsCrash"

  /// A genuine native crash: write through an invalid pointer (EXC_BAD_ACCESS / SIGSEGV).
  /// `@inline(never)` keeps a recognisable frame for the dSYM check.
  @inline(never)
  static func crashNow() {
    let pointer = UnsafeMutablePointer<Int>(bitPattern: 0x10)!
    pointer.pointee = 42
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

    // Automation hook: `SIMCTL_CHILD_ARGUS_SCENARIO=native xcrun simctl launch …` runs one row of
    // the crash matrix without touching the screen.
    Function("scenario") { () -> String in
      ProcessInfo.processInfo.environment["ARGUS_SCENARIO"] ?? ""
    }

    Function("armPreJsCrash") {
      UserDefaults.standard.set(true, forKey: CrashLab.preJsKey)
      UserDefaults.standard.synchronize()
    }
  }
}
