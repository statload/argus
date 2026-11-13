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

    AsyncFunction("setConsent") { (granted: Bool, promise: Promise) in
      ArgusNative.ensureStarted(origin: .javascript)
      ArgusCapture.shared.setConsent(granted: granted) { result in
        switch result {
        case .success(let value): promise.resolve(value as Any)
        case .failure(let error): promise.reject(error.code, error.message)
        }
      }
    }

    AsyncFunction("getCaptureHealth") { (promise: Promise) in
      ArgusCapture.shared.captureHealth { health in
        promise.resolve(health as Any)
      }
    }

    // The Rust core's queue (docs/adr/0009-mobile-rust-core.md). `isNativeQueueEnabled` is
    // synchronous: the JS SDK chooses its queue during `init`, and both sides must agree for the
    // whole run. The operations pass JSON text straight through to the core.
    Function("isNativeQueueEnabled") { (crashReportsBeforeJs: Bool) -> Bool in
      ArgusNative.ensureStarted(origin: .javascript)
      return ArgusCapture.shared.claimNativeQueue(crashReportsBeforeJs: crashReportsBeforeJs)
    }

    AsyncFunction("nativeQueuePut") { (recordsJson: String, promise: Promise) in
      ArgusObservabilityModule.core(ArgusCoreOp.queuePut, "{\"records\":" + recordsJson + "}", promise) { _ in nil }
    }

    AsyncFunction("nativeQueuePeek") { (maxEvents: Double, maxBytes: Double, promise: Promise) in
      let request = "{\"maxEvents\":\(ArgusObservabilityModule.number(maxEvents)),\"maxBytes\":\(ArgusObservabilityModule.number(maxBytes))}"
      ArgusObservabilityModule.core(ArgusCoreOp.queuePeek, request, promise) { response in
        // {"records":[...]} → the array, as text: the events are never re-encoded on the way.
        let prefix = "{\"records\":"
        guard response.hasPrefix(prefix), response.hasSuffix("}") else { return "[]" }
        return String(response.dropFirst(prefix.count).dropLast())
      }
    }

    AsyncFunction("nativeQueueRemove") { (ids: [String], promise: Promise) in
      let data = (try? JSONSerialization.data(withJSONObject: ["ids": ids], options: [])) ?? Data("{\"ids\":[]}".utf8)
      ArgusObservabilityModule.core(ArgusCoreOp.queueRemove, String(decoding: data, as: UTF8.self), promise) { _ in nil }
    }

    AsyncFunction("nativeQueueSize") { (promise: Promise) in
      ArgusObservabilityModule.core(ArgusCoreOp.queueSize, "{}", promise) { ArgusObservabilityModule.object($0) }
    }

    AsyncFunction("nativeQueuePrune") { (now: Double, maxBytes: Double, maxEvents: Double, promise: Promise) in
      let n = ArgusObservabilityModule.number
      let request = "{\"now\":\(n(now)),\"maxBytes\":\(n(maxBytes)),\"maxEvents\":\(n(maxEvents))}"
      ArgusObservabilityModule.core(ArgusCoreOp.queuePrune, request, promise) { ArgusObservabilityModule.object($0) }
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

  /// A JS number as JSON: whole numbers without a fraction, nothing JSON cannot carry.
  static func number(_ value: Double) -> String {
    guard value.isFinite else { return "1.7976931348623157e308" }
    return value == value.rounded() && abs(value) < 9e15 ? String(Int64(value)) : String(value)
  }

  static func object(_ json: String) -> Any? {
    (try? JSONSerialization.jsonObject(with: Data(json.utf8), options: [])) ?? [String: Any]()
  }

  /// Runs one core operation and resolves the promise with `map(response)`.
  static func core(_ operation: UInt32, _ request: String, _ promise: Promise, _ map: @escaping (String) -> Any?) {
    ArgusCapture.shared.coreCall(operation, Data(request.utf8)) { result in
      switch result {
      case .success(let data): promise.resolve(map(String(decoding: data, as: UTF8.self)))
      case .failure(let error): promise.reject(error.code, error.message)
      }
    }
  }
}
