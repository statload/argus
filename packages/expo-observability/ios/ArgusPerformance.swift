// App-start and main-thread hang measurement (the native half of the SDK's mobile vitals).
//
// Always on, from the launch hook: a handful of timestamps and three notification observers —
// enough to tell a real cold start from a pre-warmed or background launch. Nothing is sampled.
// On demand, from JS (`startHangMonitor`): one CFRunLoopObserver on the main run loop. No thread,
// no timer, no stack capture; per run-loop activity it reads the clock once and compares.
//
// Nothing here is persisted or sent: JS pulls the numbers through synchronous module functions.

import Foundation
import QuartzCore
import UIKit

public final class ArgusPerformance: NSObject {
  public static let shared = ArgusPerformance()

  private let lock = NSLock()
  private var timeline = LaunchTimeline()
  private var started = false
  private var hookedAtLaunch = false
  private var nativeInitNs: UInt64?
  private var startConsumed = false
  private let processStartUnixMs = ArgusPerformance.processStartUnixMs()
  /// iOS 15+ may run the process up to (not including) `main` long before the user opens the app.
  private let prewarmed = ProcessInfo.processInfo.environment["ActivePrewarm"] == "1"

  // Main thread only.
  private var displayLink: CADisplayLink?
  private var gaps = RunLoopGapTracker()
  private var observer: CFRunLoopObserver?
  private var hangsPaused = false
  private var mainHangs: HangAccumulator?
  // Guarded by `lock` (same object as `mainHangs`, for the thread that takes the numbers).
  private var hangs: HangAccumulator?

  private static func nowNs() -> UInt64 { DispatchTime.now().uptimeNanoseconds }
  private static func nowUnixMs() -> Int64 { Int64(Date().timeIntervalSince1970 * 1000) }

  /// Process start as the kernel recorded it (`kinfo_proc.kp_proc.p_starttime`, wall clock).
  static func processStartUnixMs() -> Int64? {
    var mib: [Int32] = [CTL_KERN, KERN_PROC, KERN_PROC_PID, getpid()]
    var info = kinfo_proc()
    var size = MemoryLayout<kinfo_proc>.stride
    guard sysctl(&mib, UInt32(mib.count), &info, &size, nil, 0) == 0, size > 0 else { return nil }
    let tv = info.kp_proc.p_starttime
    guard tv.tv_sec > 0 else { return nil }
    return Int64(tv.tv_sec) * 1000 + Int64(tv.tv_usec) / 1000
  }

  /// Idempotent. `atLaunch` is true only for the app delegate hook; a start from JS cannot know
  /// how the process was launched.
  public func start(atLaunch: Bool) {
    lock.lock()
    if started {
      lock.unlock()
      return
    }
    started = true
    hookedAtLaunch = atLaunch
    if atLaunch { nativeInitNs = ArgusPerformance.nowNs() }
    lock.unlock()

    let center = NotificationCenter.default
    center.addObserver(
      self, selector: #selector(onDidEnterBackground), name: UIApplication.didEnterBackgroundNotification, object: nil)
    center.addObserver(
      self, selector: #selector(onWillEnterForeground), name: UIApplication.willEnterForegroundNotification, object: nil)
    center.addObserver(
      self, selector: #selector(onDidBecomeActive), name: UIApplication.didBecomeActiveNotification, object: nil)
  }

  /// From `application(_:didFinishLaunchingWithOptions:)`: the one place that knows whether the
  /// user is looking at this launch.
  public func didFinishLaunching(_ application: UIApplication) {
    start(atLaunch: true)
    let background = application.applicationState == .background
    lock.lock()
    if timeline.launchedInBackground == nil { timeline.didFinishLaunching(inBackground: background) }
    lock.unlock()
  }

  @objc private func onDidEnterBackground() {
    lock.lock()
    timeline.didEnterBackground()
    lock.unlock()
    displayLink?.invalidate()
    displayLink = nil
    hangsPaused = true
    gaps.reset()
  }

  @objc private func onWillEnterForeground() {
    lock.lock()
    timeline.willEnterForeground(nowNs: ArgusPerformance.nowNs())
    lock.unlock()
    hangsPaused = false
    gaps.reset()
  }

  @objc private func onDidBecomeActive() {
    lock.lock()
    let wantsFrame = timeline.didBecomeActive()
    lock.unlock()
    guard wantsFrame, displayLink == nil else { return }
    // The next display refresh the app takes part in: the first frame after activation.
    let link = CADisplayLink(target: self, selector: #selector(onFrame))
    link.add(to: .main, forMode: .common)
    displayLink = link
  }

  @objc private func onFrame() {
    displayLink?.invalidate()
    displayLink = nil
    lock.lock()
    timeline.frame(
      nowNs: ArgusPerformance.nowNs(), nowUnixMs: ArgusPerformance.nowUnixMs(), processStartUnixMs: processStartUnixMs)
    lock.unlock()
  }

  // MARK: - JS surface (any thread)

  /// Everything JS needs to decide what the start was, measured at the moment of the call.
  /// The first call consumes the cold start: a JS reload in the same process gets `consumed`.
  public func appStartTiming() -> [String: Any] {
    start(atLaunch: false)
    let nowNs = ArgusPerformance.nowNs()
    let nowUnixMs = ArgusPerformance.nowUnixMs()
    lock.lock()
    defer { lock.unlock() }
    var out: [String: Any] = [
      "platform": "ios",
      "consumed": startConsumed,
      "prewarmed": prewarmed,
      "background_count": timeline.backgroundCount,
      "launch_hook": hookedAtLaunch,
    ]
    startConsumed = true
    if let start = processStartUnixMs, nowUnixMs >= start {
      out["process_start_unix_ms"] = Double(start)
      out["since_process_start_ms"] = Double(nowUnixMs - start)
      out["process_start_source"] = "sysctl_kinfo_proc"
    }
    if let initNs = nativeInitNs, nowNs >= initNs { out["since_native_init_ms"] = Double(nowNs - initNs) / 1_000_000 }
    if let background = timeline.launchedInBackground { out["launched_in_background"] = background }
    if let foreground = timeline.foreground { out["foreground"] = foreground }
    if let frame = timeline.firstFrameMs { out["first_frame_ms"] = frame }
    return out
  }

  /// Starts (or re-arms with new thresholds) the main run-loop observer. Returns false when it
  /// could not be installed.
  @discardableResult
  public func startHangMonitor(thresholdMs: Double, severeMs: Double) -> Bool {
    start(atLaunch: false)
    let accumulator = HangAccumulator(thresholdMs: thresholdMs, severeMs: severeMs)
    lock.lock()
    hangs = accumulator
    lock.unlock()
    DispatchQueue.main.async { [self] in
      mainHangs = accumulator
      guard observer == nil else { return }
      gaps.reset()
      hangsPaused = UIApplication.shared.applicationState == .background
      let created = CFRunLoopObserverCreateWithHandler(nil, CFRunLoopActivity.allActivities.rawValue, true, 0) {
        [weak self] _, activity in
        self?.onRunLoop(activity)
      }
      guard let created = created else { return }
      observer = created
      CFRunLoopAddObserver(CFRunLoopGetMain(), created, .commonModes)
    }
    return true
  }

  public func stopHangMonitor() {
    lock.lock()
    hangs = nil
    lock.unlock()
    DispatchQueue.main.async { [self] in
      mainHangs = nil
      guard let installed = observer else { return }
      CFRunLoopRemoveObserver(CFRunLoopGetMain(), installed, .commonModes)
      observer = nil
    }
  }

  private func onRunLoop(_ activity: CFRunLoopActivity) {
    if hangsPaused { return }
    let kind: RunLoopGapTracker.Activity =
      activity == .beforeWaiting ? .beforeWaiting : activity == .afterWaiting ? .afterWaiting : .other
    guard let gap = gaps.observe(kind, nowNs: ArgusPerformance.nowNs()) else { return }
    // The accumulator locks only when it stores a hang; an ordinary turn ends here.
    mainHangs?.record(gapMs: gap)
  }

  /// Hangs and warm starts since the previous call. One consumer.
  public func takeSample() -> [String: Any] {
    lock.lock()
    let accumulator = hangs
    let warm = timeline.takeWarmStarts()
    lock.unlock()
    var out: [String: Any] = [
      "warm_starts": warm.map { ["at_unix_ms": Double($0.atUnixMs), "duration_ms": $0.durationMs] as [String: Any] }
    ]
    if let stats = accumulator?.take() {
      out["hangs"] =
        [
          "count": stats.count, "severe_count": stats.severeCount, "total_ms": stats.totalMs, "max_ms": stats.maxMs,
        ] as [String: Any]
    }
    return out
  }
}
