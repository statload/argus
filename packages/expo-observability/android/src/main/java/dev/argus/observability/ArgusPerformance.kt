package dev.argus.observability

import android.app.Activity
import android.app.ActivityManager
import android.app.Application
import android.content.Context
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.Process
import android.os.SystemClock
import android.view.Choreographer
import dev.argus.observability.core.HangAccumulator
import dev.argus.observability.core.LaunchTimeline
import dev.argus.observability.core.LooperLagSampler

/**
 * App-start and main-thread hang measurement (the native half of the SDK's mobile vitals).
 *
 * Always on, from `Application.onCreate`: a few timestamps and one `ActivityLifecycleCallbacks` —
 * enough to tell a real cold start from a background launch. On demand, from JS
 * ([startHangMonitor]): one message posted to the main looper every [PING_INTERVAL_MS] while the
 * app is on screen, measuring how late it runs. No thread, no stack capture, no `Printer` on the
 * looper (that one costs a string per message and there is only one slot). ANRs proper are a
 * different signal and already arrive through `ApplicationExitInfo`.
 *
 * Nothing here is persisted or sent: JS pulls the numbers through synchronous module functions.
 */
object ArgusPerformance : Application.ActivityLifecycleCallbacks {
  const val PING_INTERVAL_MS = 100L

  private val lock = Any()
  private val timeline = LaunchTimeline()
  private var started = false
  private var hookedAtLaunch = false
  private var nativeInitMs = -1L
  private var startConsumed = false

  /** `elapsedRealtime` at fork. API 24+, which is this module's minSdk: no fallback is needed. */
  private val processStartMs: Long = Process.getStartElapsedRealtime()

  private val main = Handler(Looper.getMainLooper())

  // Main thread only.
  private val sampler = LooperLagSampler(PING_INTERVAL_MS)
  private var pinging = false

  @Volatile private var hangs: HangAccumulator? = null

  private val ping = object : Runnable {
    override fun run() {
      val lag = sampler.ran(SystemClock.uptimeMillis())
      val accumulator = hangs
      if (accumulator == null || !pinging) {
        pinging = false
        return
      }
      if (lag >= accumulator.thresholdMs) accumulator.record(lag)
      schedulePing()
    }
  }

  private fun schedulePing() {
    sampler.scheduled(SystemClock.uptimeMillis())
    main.postDelayed(ping, PING_INTERVAL_MS)
  }

  /** Idempotent. [atLaunch] is true only for the application hook. */
  @JvmStatic
  fun start(context: Context, atLaunch: Boolean) {
    synchronized(lock) {
      if (started) return
      started = true
      hookedAtLaunch = atLaunch
      if (atLaunch) {
        nativeInitMs = SystemClock.elapsedRealtime()
        // A process created for a receiver, service or job has no foreground importance yet; one
        // created because the user opened the app does.
        val state = ActivityManager.RunningAppProcessInfo()
        val known = try {
          ActivityManager.getMyMemoryState(state)
          true
        } catch (_: Throwable) {
          false
        }
        if (known) {
          timeline.applicationCreated(state.importance != ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND)
        }
      }
    }
    (context.applicationContext as? Application)?.registerActivityLifecycleCallbacks(this)
  }

  // --- activity lifecycle (main thread) ---------------------------------------------------------

  override fun onActivityCreated(activity: Activity, savedInstanceState: Bundle?) {
    synchronized(lock) { timeline.activityCreated(SystemClock.elapsedRealtime()) }
  }

  override fun onActivityStarted(activity: Activity) {
    synchronized(lock) { timeline.activityStarted(SystemClock.elapsedRealtime()) }
    resumePings()
  }

  override fun onActivityResumed(activity: Activity) {
    val wantsFrame = synchronized(lock) { timeline.activityResumed() }
    if (!wantsFrame) return
    // The next frame the app draws: the first one after it came (back) on screen.
    Choreographer.getInstance().postFrameCallback {
      synchronized(lock) { timeline.frame(SystemClock.elapsedRealtime(), System.currentTimeMillis(), processStartMs) }
    }
  }

  override fun onActivityStopped(activity: Activity) {
    val background = synchronized(lock) {
      timeline.activityStopped(activity.isChangingConfigurations)
      timeline.foreground == false
    }
    if (background) pausePings()
  }

  override fun onActivityPaused(activity: Activity) {}

  override fun onActivitySaveInstanceState(activity: Activity, outState: Bundle) {}

  override fun onActivityDestroyed(activity: Activity) {}

  private fun pausePings() {
    pinging = false
    main.removeCallbacks(ping)
    sampler.reset()
  }

  private fun resumePings() {
    if (pinging || hangs == null) return
    pinging = true
    schedulePing()
  }

  // --- JS surface (any thread) ------------------------------------------------------------------

  /**
   * Everything JS needs to decide what the start was, measured at the moment of the call. The
   * first call consumes the cold start: a JS reload in the same process gets `consumed`.
   */
  fun appStartTiming(context: Context?): Map<String, Any?> {
    if (context != null) start(context, false)
    val now = SystemClock.elapsedRealtime()
    return synchronized(lock) {
      val out = HashMap<String, Any?>()
      out["platform"] = "android"
      out["consumed"] = startConsumed
      startConsumed = true
      out["prewarmed"] = false
      out["background_count"] = timeline.backgroundCount
      out["launch_hook"] = hookedAtLaunch
      if (now >= processStartMs) {
        out["process_start_unix_ms"] = (System.currentTimeMillis() - (now - processStartMs)).toDouble()
        out["since_process_start_ms"] = (now - processStartMs).toDouble()
        out["process_start_source"] = "process_start_elapsed_realtime"
      }
      if (nativeInitMs >= 0) out["since_native_init_ms"] = (now - nativeInitMs).toDouble()
      timeline.launchedInBackground?.let { out["launched_in_background"] = it }
      timeline.foreground?.let { out["foreground"] = it }
      timeline.firstFrameMs?.let { out["first_frame_ms"] = it.toDouble() }
      out
    }
  }

  /** Starts (or re-arms with new thresholds) the main-looper lag sampler. */
  fun startHangMonitor(context: Context?, thresholdMs: Long, severeMs: Long): Boolean {
    if (context != null) start(context, false)
    hangs = HangAccumulator(thresholdMs, severeMs)
    main.post {
      // Without the application hook the foreground state is unknown: JS is running, assume on screen.
      val foreground = synchronized(lock) { timeline.foreground } ?: true
      if (foreground) resumePings()
    }
    return true
  }

  fun stopHangMonitor() {
    hangs = null
    main.post { pausePings() }
  }

  /** Hangs and warm starts since the previous call. One consumer. */
  fun takeSample(): Map<String, Any?> {
    val out = HashMap<String, Any?>()
    val warm = synchronized(lock) { timeline.takeWarmStarts() }
    out["warm_starts"] = warm.map {
      mapOf("at_unix_ms" to it.atUnixMs.toDouble(), "duration_ms" to it.durationMs.toDouble(), "activity_recreated" to it.activityRecreated)
    }
    hangs?.take()?.let {
      out["hangs"] = mapOf(
        "count" to it.count,
        "severe_count" to it.severeCount,
        "total_ms" to it.totalMs.toDouble(),
        "max_ms" to it.maxMs.toDouble(),
      )
    }
    return out
  }
}
