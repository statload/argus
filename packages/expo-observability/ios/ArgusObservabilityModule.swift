// JS surface. Deliberately thin: every function hops to ArgusCapture's private serial queue,
// so no file IO happens on the JS thread or the main thread.

import ExpoModulesCore

public class ArgusObservabilityModule: Module {
  public func definition() -> ModuleDefinition {
    Name("ArgusObservability")

    AsyncFunction("install") { (options: [String: Any], promise: Promise) in
      // No-op when the app-launch hook already ran; otherwise capture starts here (late).
      ArgusNative.ensureStarted(origin: .javascript)
      ArgusCapture.shared.install(options: options) { result in
        promise.resolve(result as Any)
      }
    }

    AsyncFunction("getRunInfo") { (promise: Promise) in
      ArgusNative.ensureStarted(origin: .javascript)
      ArgusCapture.shared.runInfo { result in
        promise.resolve(result as Any)
      }
    }

    AsyncFunction("persistContext") { (set: [String: String], clear: [String], critical: Bool, promise: Promise) in
      ArgusNative.ensureStarted(origin: .javascript)
      ArgusCapture.shared.persistContext(set: set, clear: clear, critical: critical) { result in
        switch result {
        case .success(let value): promise.resolve(value as Any)
        case .failure(let error): promise.reject(error.code, error.message)
        }
      }
    }

    AsyncFunction("resetIdentity") { (promise: Promise) in
      ArgusNative.ensureStarted(origin: .javascript)
      ArgusCapture.shared.resetIdentity { result in
        switch result {
        case .success(let value): promise.resolve(value as Any)
        case .failure(let error): promise.reject(error.code, error.message)
        }
      }
    }

    AsyncFunction("drainReports") { (promise: Promise) in
      ArgusNative.ensureStarted(origin: .javascript)
      ArgusCapture.shared.drainReports { reports in
        promise.resolve(reports as Any)
      }
    }

    AsyncFunction("ackReports") { (ids: [String], promise: Promise) in
      ArgusCapture.shared.ackReports(ids: ids) {
        promise.resolve()
      }
    }

    AsyncFunction("getCaptureHealth") { (promise: Promise) in
      ArgusCapture.shared.captureHealth { health in
        promise.resolve(health as Any)
      }
    }

    // Performance. Synchronous on purpose: the caller is timing something, and an async hop would
    // add the bridge's own latency to the number. Each call is a few clock reads under a lock.
    Function("getAppStartTiming") { () -> [String: Any] in
      ArgusPerformance.shared.appStartTiming()
    }

    Function("startHangMonitor") { (thresholdMs: Double, severeMs: Double) -> Bool in
      ArgusPerformance.shared.startHangMonitor(thresholdMs: thresholdMs, severeMs: severeMs)
    }

    Function("stopHangMonitor") {
      ArgusPerformance.shared.stopHangMonitor()
    }

    Function("takePerformanceSample") { () -> [String: Any] in
      ArgusPerformance.shared.takeSample()
    }
  }
}
