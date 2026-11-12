package dev.argus.observability.core

/** Plain copy of the `ApplicationExitInfo` fields we ship (wire-v1 `android_exit_info`). */
data class ExitRecord(
  val reasonCode: Int,
  val timestampMs: Long,
  val pid: Int,
  val processName: String,
  val description: String? = null,
  val importance: Int = 0,
  val pssKb: Long = 0,
  val rssKb: Long = 0,
  val status: Int = 0
) {
  /** Stable collector-native id: the OS keeps (pid, timestamp, reason) fixed for a record. */
  val collectorReportId: String get() = "exit:$pid:$timestampMs:$reasonCode"
  val tombstoneReportId: String get() = "tombstone:$pid:$timestampMs"
}

/** An uncaught-exception crash our own handler already captured (pending or already ACKed). */
data class UncaughtCandidate(
  val eventId: String,
  val pid: Int,
  val processName: String,
  val timestampMs: Long,
  /** Start of the run that wrote the record; null when the run descriptor is gone. */
  val runStartedAtMs: Long?
)

/** What we know about one process run, for joining exit records to runs. */
data class RunWindow(val processRunId: String, val pid: Int, val processName: String, val startedAtMs: Long)

object ExitInfoPolicy {
  // android.app.ApplicationExitInfo.REASON_* (constants are part of the public API contract).
  const val REASON_UNKNOWN = 0
  const val REASON_EXIT_SELF = 1
  const val REASON_SIGNALED = 2
  const val REASON_LOW_MEMORY = 3
  const val REASON_CRASH = 4
  const val REASON_CRASH_NATIVE = 5
  const val REASON_ANR = 6
  const val REASON_INITIALIZATION_FAILURE = 7
  const val REASON_PERMISSION_CHANGE = 8
  const val REASON_EXCESSIVE_RESOURCE_USAGE = 9
  const val REASON_USER_REQUESTED = 10
  const val REASON_USER_STOPPED = 11
  const val REASON_DEPENDENCY_DIED = 12
  const val REASON_OTHER = 13
  const val REASON_FREEZER = 14
  const val REASON_PACKAGE_STATE_CHANGE = 15
  const val REASON_PACKAGE_UPDATED = 16

  enum class Kind {
    /** The OS states the process crashed. The only kind that may become a crash. */
    CRASH,
    /** Abnormal end worth reporting, but NOT a crash: ANR, low-memory kill, signal, … */
    OBSERVATION,
    /** Ordinary process end (user swipe / stop, self exit, package update, …): not reported. */
    IGNORE
  }

  fun kind(reasonCode: Int): Kind = when (reasonCode) {
    REASON_CRASH, REASON_CRASH_NATIVE -> Kind.CRASH
    REASON_ANR, REASON_LOW_MEMORY, REASON_SIGNALED, REASON_EXCESSIVE_RESOURCE_USAGE,
    REASON_INITIALIZATION_FAILURE -> Kind.OBSERVATION
    else -> Kind.IGNORE
  }

  fun name(reasonCode: Int): String = when (reasonCode) {
    REASON_UNKNOWN -> "UNKNOWN"
    REASON_EXIT_SELF -> "EXIT_SELF"
    REASON_SIGNALED -> "SIGNALED"
    REASON_LOW_MEMORY -> "LOW_MEMORY"
    REASON_CRASH -> "CRASH"
    REASON_CRASH_NATIVE -> "CRASH_NATIVE"
    REASON_ANR -> "ANR"
    REASON_INITIALIZATION_FAILURE -> "INITIALIZATION_FAILURE"
    REASON_PERMISSION_CHANGE -> "PERMISSION_CHANGE"
    REASON_EXCESSIVE_RESOURCE_USAGE -> "EXCESSIVE_RESOURCE_USAGE"
    REASON_USER_REQUESTED -> "USER_REQUESTED"
    REASON_USER_STOPPED -> "USER_STOPPED"
    REASON_DEPENDENCY_DIED -> "DEPENDENCY_DIED"
    REASON_OTHER -> "OTHER"
    REASON_FREEZER -> "FREEZER"
    REASON_PACKAGE_STATE_CHANGE -> "PACKAGE_STATE_CHANGE"
    REASON_PACKAGE_UPDATED -> "PACKAGE_UPDATED"
    else -> "REASON_$reasonCode"
  }
}

/**
 * Decides whether an exit record is the same crash our uncaught handler already captured.
 * Pure logic; PID alone is never sufficient (PIDs are reused).
 */
object ExitInfoDedup {
  /** The OS writes the exit record shortly AFTER the handler ran. */
  const val STRICT_AFTER_MS = 10_000L
  /** Tolerated negative skew (handler timestamp taken slightly after the OS one). */
  const val STRICT_BEFORE_MS = 2_000L
  const val LOOSE_WINDOW_MS = 60_000L

  sealed class Match {
    /** Proven to be the same crash: exactly one candidate fits pid + process + time + run lifetime. */
    data class Same(val eventId: String) : Match()
    /** No plausible candidate: our handler did not capture this crash. */
    object None : Match()
    /** Plausible but not provable. Emitted as an uncertain observation, never as a second crash. */
    data class Ambiguous(val reason: String) : Match()
  }

  fun match(exit: ExitRecord, candidates: List<UncaughtCandidate>, alreadyMatched: Set<String> = emptySet()): Match {
    // Only a Java/Kotlin crash can have been seen by Thread.UncaughtExceptionHandler.
    if (exit.reasonCode != ExitInfoPolicy.REASON_CRASH) return Match.None

    val sameProcess = candidates.filter { c ->
      c.pid == exit.pid && c.processName == exit.processName &&
        // Run lifetime: the run that wrote the record must have started before the process died.
        (c.runStartedAtMs == null || c.runStartedAtMs <= exit.timestampMs + STRICT_BEFORE_MS)
    }
    val strict = sameProcess.filter { c ->
      val delta = exit.timestampMs - c.timestampMs
      delta >= -STRICT_BEFORE_MS && delta <= STRICT_AFTER_MS
    }
    if (strict.size == 1) {
      val id = strict[0].eventId
      return if (id in alreadyMatched) Match.Ambiguous("candidate_already_matched") else Match.Same(id)
    }
    if (strict.size > 1) return Match.Ambiguous("multiple_candidates")
    val loose = sameProcess.any { c -> Math.abs(exit.timestampMs - c.timestampMs) <= LOOSE_WINDOW_MS }
    return if (loose) Match.Ambiguous("outside_strict_time_window") else Match.None
  }

  /**
   * Finds the run an exit record belongs to: same pid + process name, started before the exit;
   * the latest such run wins. The live run can never own an exit record.
   */
  fun resolveRun(exit: ExitRecord, runs: List<RunWindow>, currentRunId: String): RunWindow? {
    var best: RunWindow? = null
    for (run in runs) {
      if (run.processRunId == currentRunId) continue
      if (run.pid != exit.pid || run.processName != exit.processName) continue
      if (run.startedAtMs > exit.timestampMs + STRICT_BEFORE_MS) continue
      if (best == null || run.startedAtMs > best.startedAtMs) best = run
    }
    return best
  }
}

object Bounded {
  /** Truncates UTF-8 text to [maxBytes] on a code-point boundary. */
  fun utf8(text: String, maxBytes: Int): String {
    val bytes = ContextSnapshotCodec.truncatedUtf8(text, maxBytes)
    return String(bytes, Charsets.UTF_8)
  }
}
