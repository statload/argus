package dev.argus.observability.core

/*
 * Pure logic of mobile performance measurement (no Android classes, so it runs as a plain JVM
 * test): hang accounting, the main-looper lag rule and the launch / foreground timeline. The glue
 * that feeds it real callbacks is `ArgusPerformance.kt`.
 */

/** Main-thread hangs since the last [HangAccumulator.take]. */
data class HangStats(val count: Int = 0, val severeCount: Int = 0, val totalMs: Long = 0, val maxMs: Long = 0)

/** Counts unresponsive stretches at or above [thresholdMs]; anything shorter costs one comparison. */
class HangAccumulator(thresholdMs: Long, severeMs: Long) {
  val thresholdMs: Long = maxOf(1, thresholdMs)
  val severeMs: Long = maxOf(this.thresholdMs, severeMs)
  private var count = 0
  private var severe = 0
  private var total = 0L
  private var max = 0L

  fun record(lagMs: Long): Boolean {
    // Longer than a minute is not a hang but a process that was not running (frozen, debugger).
    if (lagMs < thresholdMs || lagMs >= IMPLAUSIBLE_MS) return false
    synchronized(this) {
      count++
      if (lagMs >= severeMs) severe++
      total += lagMs
      if (lagMs > max) max = lagMs
    }
    return true
  }

  /** Returns what accumulated and starts over. One consumer (the JS SDK) owns the windows. */
  fun take(): HangStats = synchronized(this) {
    val out = HangStats(count, severe, total, max)
    count = 0
    severe = 0
    total = 0
    max = 0
    out
  }

  companion object {
    const val IMPLAUSIBLE_MS = 60_000L
  }
}

/**
 * A message is posted to the main looper to run [intervalMs] from now; how much later than that
 * it actually runs is how long the looper could not take new work. A block of length D that
 * starts x ms after the post (x < interval) reads as D + x - interval: lag under-reads by up to
 * one interval and never over-reads. Main thread only.
 */
class LooperLagSampler(val intervalMs: Long) {
  private var expectedAt = -1L

  /** The ping was (re)posted at [nowMs]. */
  fun scheduled(nowMs: Long) {
    expectedAt = nowMs + intervalMs
  }

  /** The ping ran at [nowMs]. Returns the lag in ms (0 when on time or when there is no baseline). */
  fun ran(nowMs: Long): Long {
    val expected = expectedAt
    expectedAt = -1L
    return if (expected < 0 || nowMs <= expected) 0 else nowMs - expected
  }

  /** Background / foreground edges: whatever was pending is not a hang. */
  fun reset() {
    expectedAt = -1L
  }
}

/**
 * What happened between process start and now, as far as app-start measurement cares. Fed from
 * `Application.onCreate` and the activity lifecycle; all times are caller-supplied
 * (`SystemClock.elapsedRealtime()`).
 */
class LaunchTimeline {
  data class WarmStart(val atUnixMs: Long, val durationMs: Long, val activityRecreated: Boolean)

  /** null: the application hook did not run (module started from JS), so this is not known. */
  var launchedInBackground: Boolean? = null
    private set
  var backgroundCount = 0
    private set
  var foreground: Boolean? = null
    private set

  /** Process start → first frame after the first activity resumed. null until then. */
  var firstFrameMs: Long? = null
    private set

  private var started = 0
  private var everForeground = false
  private var enteredAt = -1L
  private var recreated = false
  private var awaitingFrame = false
  private var rebuilding = false
  private val warm = ArrayList<WarmStart>()

  fun applicationCreated(inBackground: Boolean) {
    launchedInBackground = inBackground
    if (inBackground) foreground = false
  }

  /** A foreground entry that is not the launch itself starts here when the activity is rebuilt. */
  fun activityCreated(nowMs: Long) {
    if (started == 0 && !rebuilding && isReentry() && enteredAt < 0) {
      enteredAt = nowMs
      recreated = true
    }
  }

  fun activityStarted(nowMs: Long) {
    started++
    if (started != 1) return
    foreground = true
    if (rebuilding) {
      rebuilding = false
      return
    }
    if (isReentry() && enteredAt < 0) {
      enteredAt = nowMs
      recreated = false
    }
  }

  /** Returns true when the caller should request one frame callback and report it via [frame]. */
  fun activityResumed(): Boolean {
    if (awaitingFrame) return false
    if (everForeground && enteredAt < 0) return false // pause → resume without leaving the foreground
    awaitingFrame = true
    return true
  }

  /** [changingConfiguration]: a rotation rebuilds the activity without the app leaving the screen. */
  fun activityStopped(changingConfiguration: Boolean) {
    if (started > 0) started--
    if (started != 0) return
    if (changingConfiguration) {
      rebuilding = true // the replacement activity's onCreate / onStart are not a return
      return
    }
    foreground = false
    backgroundCount++
    enteredAt = -1L
    awaitingFrame = false
    everForeground = true // whatever comes next is a re-entry, even if the first frame never came
  }

  fun frame(nowMs: Long, nowUnixMs: Long, processStartMs: Long) {
    if (!awaitingFrame) return
    awaitingFrame = false
    if (enteredAt >= 0) {
      if (nowMs >= enteredAt) {
        if (warm.size >= MAX_PENDING) warm.removeAt(0)
        warm.add(WarmStart(nowUnixMs, nowMs - enteredAt, recreated))
      }
      enteredAt = -1L
    } else if (!everForeground && nowMs >= processStartMs) {
      firstFrameMs = nowMs - processStartMs
    }
    everForeground = true
  }

  fun takeWarmStarts(): List<WarmStart> {
    val out = ArrayList(warm)
    warm.clear()
    return out
  }

  /** The process was already alive without being on screen: a background launch, or a return. */
  private fun isReentry(): Boolean = everForeground || launchedInBackground == true

  companion object {
    const val MAX_PENDING = 8
  }
}
