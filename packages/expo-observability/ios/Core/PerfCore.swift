// Pure (Foundation-only) logic of mobile performance measurement: hang accounting, the run-loop
// gap rule and the launch / foreground timeline. No UIKit here, so it runs under `swift test` on
// macOS; the glue that feeds it real run-loop activities and notifications is
// ios/ArgusPerformance.swift.

import Foundation

/// Main-thread hangs since the last `take()`.
public struct HangStats: Equatable {
  public var count = 0
  /// Subset of `count` at or above the severe threshold.
  public var severeCount = 0
  public var totalMs = 0.0
  public var maxMs = 0.0

  public init(count: Int = 0, severeCount: Int = 0, totalMs: Double = 0, maxMs: Double = 0) {
    self.count = count
    self.severeCount = severeCount
    self.totalMs = totalMs
    self.maxMs = maxMs
  }
}

/// Counts unresponsive stretches of one thread. Only stretches at or above `thresholdMs` are kept:
/// the fast path (every ordinary run-loop turn) takes no lock and stores nothing.
public final class HangAccumulator {
  public let thresholdMs: Double
  public let severeMs: Double
  /// Longer than this is not a hang but a process that was not running (suspended, debugger).
  public static let implausibleMs = 60_000.0

  private let lock = NSLock()
  private var stats = HangStats()

  public init(thresholdMs: Double, severeMs: Double) {
    self.thresholdMs = max(1, thresholdMs)
    self.severeMs = max(self.thresholdMs, severeMs)
  }

  @discardableResult
  public func record(gapMs: Double) -> Bool {
    guard gapMs >= thresholdMs, gapMs < HangAccumulator.implausibleMs else { return false }
    lock.lock()
    stats.count += 1
    if gapMs >= severeMs { stats.severeCount += 1 }
    stats.totalMs += gapMs
    stats.maxMs = max(stats.maxMs, gapMs)
    lock.unlock()
    return true
  }

  /// Returns what accumulated and starts over. One consumer (the JS SDK) owns the windows.
  public func take() -> HangStats {
    lock.lock()
    defer { lock.unlock() }
    let out = stats
    stats = HangStats()
    return out
  }
}

/// Turns run-loop observer activities into "the main thread was busy for N ms without returning
/// to the run loop". Every activity is a point where the loop is in control, so the time between
/// two consecutive activities is one uninterrupted piece of work (a timer, a batch of sources, a
/// main-queue drain) — except the stretch between `beforeWaiting` and `afterWaiting`, which is
/// sleep. Main thread only; not thread-safe by design.
public struct RunLoopGapTracker {
  public enum Activity {
    case beforeWaiting
    case afterWaiting
    case other
  }

  private var lastNs: UInt64?

  public init() {}

  /// Returns the busy gap in ms that just ended, if any.
  public mutating func observe(_ activity: Activity, nowNs: UInt64) -> Double? {
    defer { lastNs = nowNs }
    // Waking up starts a new measurement: the time since `beforeWaiting` was idle, not busy.
    if activity == .afterWaiting { return nil }
    guard let last = lastNs, nowNs >= last else { return nil }
    return Double(nowNs - last) / 1_000_000
  }

  /// Background / foreground edges: whatever was being measured is not a hang.
  public mutating func reset() { lastNs = nil }
}

/// What happened between process start and now, as far as app-start measurement cares.
/// Fed from the app delegate hook and UIApplication notifications; all times are caller-supplied.
public struct LaunchTimeline {
  public struct WarmStart: Equatable {
    public let atUnixMs: Int64
    public let durationMs: Double
  }

  /// nil: the launch hook did not run (module started from JS), so this is not known.
  public private(set) var launchedInBackground: Bool?
  public private(set) var backgroundCount = 0
  public private(set) var foreground: Bool?
  /// Process start → first frame after the first activation. nil until then.
  public private(set) var firstFrameMs: Double?
  public private(set) var warmStarts = [WarmStart]()

  private var enteredForegroundNs: UInt64?
  private var awaitingFrame = false
  private var everActive = false
  static let maxPendingWarmStarts = 8

  public init() {}

  public mutating func didFinishLaunching(inBackground: Bool) {
    launchedInBackground = inBackground
    foreground = !inBackground
  }

  public mutating func didEnterBackground() {
    backgroundCount += 1
    foreground = false
    enteredForegroundNs = nil
    awaitingFrame = false
  }

  /// Not sent for the launch itself: only when a process that was in the background comes back.
  public mutating func willEnterForeground(nowNs: UInt64) {
    enteredForegroundNs = nowNs
  }

  /// Returns true when the caller should request one frame callback and report it via `frame`.
  public mutating func didBecomeActive() -> Bool {
    foreground = true
    // Returning from `inactive` (system alert, app switcher peek) is not a start.
    guard !everActive || enteredForegroundNs != nil else { return false }
    awaitingFrame = true
    return true
  }

  public mutating func frame(nowNs: UInt64, nowUnixMs: Int64, processStartUnixMs: Int64?) {
    guard awaitingFrame else { return }
    awaitingFrame = false
    if let entered = enteredForegroundNs {
      enteredForegroundNs = nil
      if nowNs >= entered {
        if warmStarts.count >= LaunchTimeline.maxPendingWarmStarts { warmStarts.removeFirst() }
        warmStarts.append(WarmStart(atUnixMs: nowUnixMs, durationMs: Double(nowNs - entered) / 1_000_000))
      }
    } else if !everActive, let start = processStartUnixMs, nowUnixMs >= start {
      firstFrameMs = Double(nowUnixMs - start)
    }
    everActive = true
  }

  public mutating func takeWarmStarts() -> [WarmStart] {
    defer { warmStarts.removeAll() }
    return warmStarts
  }
}
