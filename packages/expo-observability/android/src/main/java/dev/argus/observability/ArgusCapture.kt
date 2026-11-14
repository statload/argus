package dev.argus.observability

import android.app.Application
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.os.Process
import android.os.SystemClock
import android.util.Base64
import dev.argus.observability.core.ArgusPaths
import dev.argus.observability.core.ArgusTime
import dev.argus.observability.core.Bounded
import dev.argus.observability.core.ConsentPolicy
import dev.argus.observability.core.ContextSnapshot
import dev.argus.observability.core.ContextSnapshotCodec
import dev.argus.observability.core.ContextStore
import dev.argus.observability.core.CoreException
import dev.argus.observability.core.CoreOp
import dev.argus.observability.core.EventId
import dev.argus.observability.core.EventQueue
import dev.argus.observability.core.ExitInfoDedup
import dev.argus.observability.core.ExitInfoPolicy
import dev.argus.observability.core.ExitRecord
import dev.argus.observability.core.NativeCore
import dev.argus.observability.core.ReportFragment
import dev.argus.observability.core.RunMeta
import dev.argus.observability.core.RunRetention
import dev.argus.observability.core.RunStore
import dev.argus.observability.core.UncaughtCandidate
import dev.argus.observability.core.UncaughtRecord
import dev.argus.observability.core.UncaughtRecordCodec
import java.io.File
import java.io.FileOutputStream
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.ScheduledThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong
import org.json.JSONArray
import org.json.JSONObject

/**
 * Coordinator for native capture on Android.
 *
 * Threading contract:
 *  - [start] runs on the main thread inside `Application.onCreate` and does only what must exist
 *    before any other code runs: read the manifest flags, create the run directory, pre-open the
 *    crash record file and install the uncaught-exception handler;
 *  - everything else (installation id, run descriptor, context sidecar, exit-info, drain, ack,
 *    retention) runs on one private single-thread executor;
 *  - the fatal path lives in [ArgusUncaughtHandler] and touches none of this object's state
 *    except one AtomicLong.
 */
object ArgusCapture {
  const val ORIGIN_APP_LAUNCH = "app_launch"
  const val ORIGIN_JAVASCRIPT = "javascript"

  const val META_ENABLED = "dev.argus.NATIVE_CAPTURE_ENABLED"
  const val META_ARTIFACT_SET_ID = "dev.argus.ARTIFACT_SET_ID"
  const val META_RELEASE = "dev.argus.RELEASE"
  /** Opt-in: the Rust mobile core owns the event queue (docs/adr/0009-mobile-rust-core.md). */
  const val META_RUST_CORE = "dev.argus.RUST_CORE_ENABLED"
  /** Environment stamped on crash reports that native code queues itself (core path only). */
  const val META_ENVIRONMENT = "dev.argus.ENVIRONMENT"
  /** Version of this package; reported as the SDK version of batches the core builds. */
  private const val SDK_VERSION = "0.7.0"
  /** The config plugin prefixes string meta-data so aapt never coerces "1.10" or "0123" to a number. */
  const val META_STRING_PREFIX = "argus:"

  private const val MAX_EXIT_RECORDS = 16
  private const val MAX_TRACE_TEXT_BYTES = 256 * 1024
  /** Raw tombstone cap: base64 inflates by 4/3 and the crash event limit is 512 KiB. */
  private const val MAX_TOMBSTONE_BYTES = 352 * 1024
  private const val MAX_PENDING_FILES = 32
  private const val MAX_PENDING_BYTES = 4L * 1024 * 1024
  private const val MAX_UNCAUGHT_FILE_BYTES = UncaughtRecordCodec.BUFFER_SIZE + 1024
  private val CONTEXT_KEYS = setOf("session_id", "operation_id", "subject_id", "artifact_set_id", "release")

  val processRunId: String = UUID.randomUUID().toString()

  private val executor = ScheduledThreadPoolExecutor(1) { runnable ->
    Thread(runnable, "argus-capture").apply { isDaemon = true }
  }
  private val inMemoryRevision = AtomicLong(0)
  private val startLock = Any()

  // Written once under startLock.
  @Volatile private var started = false
  @Volatile private var origin: String? = null
  @Volatile private var handlerInstalled = false
  @Volatile private var enabled = true
  private var appContext: Context? = null
  private var paths: ArgusPaths? = null
  private var startedAtMs = 0L
  private var pid = 0
  private var processName = ""
  private var configArtifactSetId = ""
  private var configRelease = ""
  private var startError: String? = null

  // Executor-confined state.
  private var installationId: String? = null
  private var store: ContextStore? = null
  private var current = ContextSnapshot(processRunId = processRunId)
  private var persistedRevision = 0L
  private var lastPersistAtMs: Long? = null
  private var flushScheduled = false
  private var debounceMs = 500L
  private val errors = ArrayList<Map<String, Any?>>()
  private val counters = HashMap<String, Int>()

  // The Rust core's queue (opt-in). `coreQueue` and the counters are executor-confined; the
  // decision whether this run uses the core is read from the JS thread too.
  private var rustCore = false
  private var configEnvironment = ""
  private var coreQueue: EventQueue? = null
  private var coreError: String? = null
  private var movedReports = 0
  private const val CORE_PENDING = 0
  private const val CORE_ON = 1
  private const val CORE_OFF = 2
  private val coreLock = Any()
  private var coreDecision = CORE_OFF
  private val coreDecided = CountDownLatch(1)

  class CaptureException(val code: String, message: String) : Exception(message)

  // ---------------------------------------------------------------------------------------------
  // start (main thread, process start)
  // ---------------------------------------------------------------------------------------------

  /** Idempotent; the first call wins. Returns true when this call performed the start. */
  @JvmStatic
  fun start(context: Context, origin: String): Boolean {
    synchronized(startLock) {
      if (started) return false
      started = true
      this.origin = origin
      val app = context.applicationContext ?: context
      appContext = app
      startedAtMs = System.currentTimeMillis()
      pid = Process.myPid()
      processName = currentProcessName(app)
      try {
        readManifestConfig(app)
        val root = File(app.noBackupFilesDir, "argus")
        val p = ArgusPaths(root)
        paths = p
        // One queue file, one owner: the process that runs JavaScript. Any other process of the
        // app leaves the core alone and its reports wait for the main process.
        if (enabled && rustCore && processName == app.packageName) setCoreDecision(CORE_PENDING)
        if (enabled) {
          val runDir = p.runDir(processRunId)
          runDir.mkdirs()
          // Synchronously, before anything can crash: this run starts with the consent the app last
          // set (`setConsent` updates it). A run that dies before JavaScript must still be judged by
          // the decision that held when it ran, not by whatever the next launch decides.
          ConsentPolicy.read(p.consentFile)?.let {
            try { p.runConsentFile(processRunId).writeText(it + "\n", Charsets.UTF_8) } catch (_: Exception) {}
          }
          // Pre-open the crash record so the fatal path never has to create a file.
          val out = try { FileOutputStream(p.uncaughtFile(processRunId)) } catch (_: Exception) { null }
          val previous = Thread.getDefaultUncaughtExceptionHandler()
          Thread.setDefaultUncaughtExceptionHandler(
            ArgusUncaughtHandler(previous, out, pid, processName, configArtifactSetId, configRelease, inMemoryRevision)
          )
          handlerInstalled = true
          if (out == null) startError = "uncaught record file could not be opened"
        }
      } catch (e: Throwable) {
        startError = e.toString()
      }
    }
    executor.execute { guarded("bootstrap") { bootstrap() } }
    return true
  }

  @Suppress("DEPRECATION")
  private fun readManifestConfig(app: Context) {
    val info = app.packageManager.getApplicationInfo(app.packageName, PackageManager.GET_META_DATA)
    val meta = info.metaData
    if (meta != null) {
      if (meta.containsKey(META_ENABLED)) enabled = meta.getBoolean(META_ENABLED, true)
      configArtifactSetId = metaString(meta.get(META_ARTIFACT_SET_ID))
      configRelease = metaString(meta.get(META_RELEASE))
      rustCore = meta.getBoolean(META_RUST_CORE, false)
      configEnvironment = metaString(meta.get(META_ENVIRONMENT))
    }
    if (configRelease.isEmpty()) {
      val pkg = app.packageManager.getPackageInfo(app.packageName, 0)
      configRelease = app.packageName + "@" + (pkg.versionName ?: "0") + "+" + versionCode(app)
    }
  }

  private fun metaString(value: Any?): String {
    val text = value?.toString() ?: return ""
    return if (text.startsWith(META_STRING_PREFIX)) text.substring(META_STRING_PREFIX.length) else text
  }

  @Suppress("DEPRECATION")
  private fun versionCode(app: Context): String {
    return try {
      val pkg = app.packageManager.getPackageInfo(app.packageName, 0)
      if (Build.VERSION.SDK_INT >= 28) pkg.longVersionCode.toString() else pkg.versionCode.toString()
    } catch (_: Exception) {
      "0"
    }
  }

  private fun currentProcessName(app: Context): String {
    if (Build.VERSION.SDK_INT >= 28) {
      try { return Application.getProcessName() } catch (_: Throwable) {}
    }
    return try {
      File("/proc/self/cmdline").readBytes().takeWhile { it.toInt() != 0 }.toByteArray().toString(Charsets.UTF_8)
    } catch (_: Throwable) {
      app.packageName
    }
  }

  private fun bootstrap() {
    startError?.let { recordError("start", it) }
    val p = paths ?: return
    val app = appContext ?: return
    if (!enabled) return
    p.runDir(processRunId).mkdirs()

    var appVersion = ""
    try { appVersion = app.packageManager.getPackageInfo(app.packageName, 0).versionName ?: "" } catch (_: Exception) {}
    RunStore.writeMeta(
      RunMeta(
        processRunId = processRunId, startedAtMs = startedAtMs, pid = pid, processName = processName,
        platform = "android", artifactSetId = configArtifactSetId, release = configRelease,
        os = "Android", osVersion = Build.VERSION.RELEASE ?: "", model = Build.MODEL ?: "",
        arch = Build.SUPPORTED_ABIS.firstOrNull() ?: "", apiLevel = Build.VERSION.SDK_INT,
        appVersion = appVersion, appBuild = versionCode(app)
      ),
      p
    ) // first: shrinks the "run without descriptor" window
    installationId = RunStore.loadOrCreateInstallationId(p)

    store = ContextStore(p.contextFile(processRunId))
    current = current.copy(
      artifactSetId = configArtifactSetId, release = configRelease,
      identityEpoch = RunStore.readLong(p.identityEpochFile) ?: 0L,
      contextRevision = 1, updatedAtMs = System.currentTimeMillis()
    )
    inMemoryRevision.set(1)
    flushNow(critical = false)

    // First run of this installation: exit records that predate the SDK are not ours to report.
    if (RunStore.readLong(p.exitStateFile) == null) RunStore.writeLong(p.exitStateFile, startedAtMs)
    openCore(p)
    // Before JavaScript exists: reports of previous runs go into the queue now — but only when
    // the JS SDK of this installation said so the last time it claimed the queue. Without a claim
    // nobody would ever send them; with a `beforeSend` hook JavaScript has to see them first.
    if (coreQueue != null && readClaim(p) == CLAIM_MOVES_REPORTS) guarded("core_move") { moveReportsToCore() }
    pruneRuns()
  }

  // ---------------------------------------------------------------------------------------------
  // Rust core (opt-in)
  // ---------------------------------------------------------------------------------------------

  private fun setCoreDecision(decision: Int) {
    synchronized(coreLock) { coreDecision = decision }
    if (decision != CORE_PENDING) coreDecided.countDown()
  }

  private fun coreIsOn(): Boolean = synchronized(coreLock) { coreDecision == CORE_ON }

  /** Opens the queue file. Whatever goes wrong, capture continues exactly as without the core. */
  private fun openCore(p: ArgusPaths) {
    if (synchronized(coreLock) { coreDecision } != CORE_PENDING) return
    try {
      p.coreDir.mkdirs()
      coreQueue = NativeCore.open(p.coreQueueFile.absolutePath, "argus-rn", SDK_VERSION, configEnvironment)
      setCoreDecision(CORE_ON)
    } catch (e: Throwable) {
      coreError = e.toString().take(300)
      recordError("core_open", e.toString())
      setCoreDecision(CORE_OFF)
    }
  }

  /** Content of the claim marker: may native code queue crash reports itself, before JS starts? */
  private const val CLAIM_MOVES_REPORTS = "crash_reports_before_js=1\n"
  private const val CLAIM_LEAVES_REPORTS = "crash_reports_before_js=0\n"

  private fun readClaim(p: ArgusPaths): String? =
    try { if (p.coreClaimedFile.isFile) p.coreClaimedFile.readText(Charsets.UTF_8) else null } catch (_: Exception) { null }

  /**
   * Asked by the JS SDK, synchronously, before it chooses its queue. True means: native code owns
   * the queue in this run and JS must use it. Waits (bounded) for the open attempt of this start;
   * an answer of false is final for the run, so both sides always agree.
   *
   * [crashReportsBeforeJs]: the SDK has no hook that must see crash reports first, so native code
   * may scrub and queue them itself — now, and before JavaScript on later launches (remembered in
   * the claim marker). False keeps them in the local stores for the SDK's drain.
   */
  fun claimNativeQueue(crashReportsBeforeJs: Boolean): Boolean {
    if (synchronized(coreLock) { coreDecision } == CORE_PENDING) {
      try { coreDecided.await(2, TimeUnit.SECONDS) } catch (_: InterruptedException) {}
      val timedOut = synchronized(coreLock) {
        if (coreDecision == CORE_PENDING) { coreDecision = CORE_OFF; true } else false // too slow: this run stays on the JS queue
      }
      if (timedOut) coreDecided.countDown()
    }
    if (!coreIsOn()) return false
    executor.execute {
      guarded("core_move") {
        val p = paths
        if (coreQueue != null && p != null) {
          val marker = if (crashReportsBeforeJs) CLAIM_MOVES_REPORTS else CLAIM_LEAVES_REPORTS
          if (readClaim(p) != marker) RunStore.atomicWrite(p.coreClaimedFile, marker.toByteArray(Charsets.UTF_8))
          if (crashReportsBeforeJs) moveReportsToCore()
        }
      }
    }
    return true
  }

  /**
   * Next-launch path with the core: every pending report of a previous run becomes a `crash`
   * event, is scrubbed and appended to the queue — all inside the core — and only then leaves the
   * local stores (through the same code as an ACK). A report the core did not take stays where it
   * is and is drained by JavaScript as before.
   */
  private fun moveReportsToCore() {
    val core = coreQueue ?: return
    val p = paths ?: return
    val installation = installationId ?: return
    if (!coreIsOn() || !enabled) return
    purgeWithheld(p, installation)
    val done = ArrayList<String>()
    for (fragment in collectReports(p, installation)) {
      val id = fragment["event_id"] as? String ?: continue
      val request = JSONObject()
      request.put("report", toJson(fragment))
      request.put("now_ms", System.currentTimeMillis())
      request.put("mono_ms", SystemClock.elapsedRealtime())
      try {
        val result = JSONObject(core.call(CoreOp.ENQUEUE_CRASH_REPORT, request.toString()))
        val reason = result.optString("reason", "")
        if (result.optString("status") == "queued") {
          movedReports++
        } else if (reason == "spool_error") {
          bump("core_report_kept:spool_error")
          continue // the queue could not take it now; it is still in the local store
        } else {
          // Not an event, or it cannot be made to fit: no later attempt would end differently.
          bump("core_report_dropped:$reason")
        }
      } catch (e: CoreException) {
        if (e.status != CoreException.INVALID_EVENT) {
          coreError = e.toString().take(300)
          recordError("core_enqueue", e.toString())
          break
        }
        bump("core_report_dropped:invalid_event")
      }
      done.add(id)
    }
    if (done.isNotEmpty()) removeReports(p, installation, done)
  }

  /** One queue operation for the JS SDK (`nativeQueue*` of the module), on the capture thread. */
  fun coreCall(operation: Int, request: String, onResult: (String?, CaptureException?) -> Unit) {
    executor.execute {
      val core = coreQueue
      if (core == null || !coreIsOn()) {
        onResult(null, CaptureException("ERR_ARGUS_CORE_UNAVAILABLE", "the native queue is not open"))
        return@execute
      }
      try {
        onResult(core.call(operation, request), null)
      } catch (e: Throwable) {
        coreError = e.toString().take(300)
        bump("error:core_call")
        onResult(null, CaptureException("ERR_ARGUS_CORE", e.toString()))
      }
    }
  }

  private fun coreHealth(): Map<String, Any?> {
    val out = linkedMapOf<String, Any?>(
      "enabled" to rustCore,
      "available" to (coreQueue != null && coreIsOn()),
      "moved_reports" to movedReports,
      "last_error" to coreError
    )
    if (rustCore) NativeCore.abiVersion?.let { out["abi_version"] = it }
    val core = coreQueue
    if (core != null && coreIsOn()) {
      try {
        val size = JSONObject(core.call(CoreOp.QUEUE_SIZE, "{}"))
        out["queue"] = linkedMapOf<String, Any?>("count" to size.optLong("count"), "bytes" to size.optLong("bytes"))
      } catch (e: Throwable) {
        out["last_error"] = e.toString().take(300)
      }
    }
    return out
  }

  // ---------------------------------------------------------------------------------------------
  // context
  // ---------------------------------------------------------------------------------------------

  /**
   * [set] replaces fields, [clear] empties them, anything else is unchanged. A changed subject_id
   * bumps the identity epoch and is always written durably. [onResult] runs on the capture thread;
   * for `critical` it runs only after the snapshot has been forced to disk.
   */
  fun persistContext(
    set: Map<String, String>,
    clear: List<String>,
    critical: Boolean,
    onResult: (Map<String, Any?>?, CaptureException?) -> Unit
  ) {
    executor.execute {
      try {
        var next = current
        for ((key, value) in set) if (key in CONTEXT_KEYS) next = assign(next, key, value)
        for (key in clear) if (key in CONTEXT_KEYS) next = assign(next, key, "")
        if (next == current) {
          onResult(persistResult(persistedRevision == current.contextRevision), null)
          return@execute
        }
        val subjectChanged = next.subjectId != current.subjectId
        if (subjectChanged) next = next.copy(identityEpoch = bumpIdentityEpoch(current.identityEpoch))
        commit(next)
        if (critical || subjectChanged) {
          if (flushNow(critical = true)) onResult(persistResult(true), null)
          else onResult(null, CaptureException("ERR_ARGUS_PERSIST", "context snapshot could not be written"))
        } else {
          scheduleFlush()
          onResult(persistResult(false), null)
        }
      } catch (e: Throwable) {
        recordError("persist_context", e.toString())
        onResult(null, CaptureException("ERR_ARGUS_PERSIST", e.toString()))
      }
    }
  }

  /** Logout: advance the identity epoch FIRST, then clear subject/session/operation, durably. */
  fun resetIdentity(onResult: (Map<String, Any?>?, CaptureException?) -> Unit) {
    executor.execute {
      try {
        val epoch = bumpIdentityEpoch(current.identityEpoch)
        commit(current.copy(identityEpoch = epoch, subjectId = "", sessionId = "", operationId = ""))
        if (flushNow(critical = true)) onResult(persistResult(true), null)
        else onResult(null, CaptureException("ERR_ARGUS_PERSIST", "identity reset could not be written"))
      } catch (e: Throwable) {
        recordError("reset_identity", e.toString())
        onResult(null, CaptureException("ERR_ARGUS_PERSIST", e.toString()))
      }
    }
  }

  private fun assign(s: ContextSnapshot, key: String, value: String): ContextSnapshot = when (key) {
    "session_id" -> s.copy(sessionId = ContextSnapshotCodec.clip(value, ContextSnapshotCodec.MAX_ID_BYTES))
    "operation_id" -> s.copy(operationId = ContextSnapshotCodec.clip(value, ContextSnapshotCodec.MAX_ID_BYTES))
    "subject_id" -> s.copy(subjectId = ContextSnapshotCodec.clip(value, ContextSnapshotCodec.MAX_ID_BYTES))
    "artifact_set_id" -> s.copy(artifactSetId = ContextSnapshotCodec.clip(value, ContextSnapshotCodec.MAX_ID_BYTES))
    "release" -> s.copy(release = ContextSnapshotCodec.clip(value, ContextSnapshotCodec.MAX_RELEASE_BYTES))
    else -> s
  }

  private fun commit(next: ContextSnapshot) {
    current = next.copy(contextRevision = current.contextRevision + 1, updatedAtMs = System.currentTimeMillis())
    inMemoryRevision.set(current.contextRevision)
  }

  private fun bumpIdentityEpoch(epoch: Long): Long {
    val next = epoch + 1
    val p = paths
    if (p != null) {
      try { RunStore.writeLong(p.identityEpochFile, next) } catch (e: Exception) { recordError("identity_epoch", e.toString()) }
    }
    return next
  }

  private fun scheduleFlush() {
    if (flushScheduled) return
    flushScheduled = true
    // Bounded: the first pending update is on disk at most debounceMs later; later updates inside
    // the window ride along and do not push the deadline out.
    val flush = Runnable {
      flushScheduled = false
      if (persistedRevision != current.contextRevision) flushNow(critical = false)
    }
    executor.schedule(flush, debounceMs, TimeUnit.MILLISECONDS)
  }

  private fun flushNow(critical: Boolean): Boolean {
    val s = store
    if (s == null) {
      bump("context_write_skipped")
      return false
    }
    return try {
      s.write(current, critical)
      persistedRevision = current.contextRevision
      lastPersistAtMs = System.currentTimeMillis()
      true
    } catch (e: Exception) {
      recordError("context_write", e.toString())
      false
    }
  }

  private fun persistResult(durable: Boolean): Map<String, Any?> {
    val out = LinkedHashMap<String, Any?>()
    out["context_revision"] = current.contextRevision
    out["identity_epoch"] = current.identityEpoch
    out["durable"] = durable
    val at = lastPersistAtMs
    if (durable && at != null) out["persisted_at"] = ArgusTime.iso8601(at)
    return out
  }

  // ---------------------------------------------------------------------------------------------
  // install / run info
  // ---------------------------------------------------------------------------------------------

  fun install(options: Map<String, Any?>, onResult: (Map<String, Any?>) -> Unit) {
    executor.execute {
      (options["context_debounce_ms"] as? Number)?.let { debounceMs = it.toLong().coerceIn(50L, 5000L) }
      onResult(runInfoLocked())
    }
  }

  fun runInfo(onResult: (Map<String, Any?>) -> Unit) {
    executor.execute { onResult(runInfoLocked()) }
  }

  private fun runInfoLocked(): Map<String, Any?> {
    val out = LinkedHashMap<String, Any?>()
    out["process_run_id"] = processRunId
    out["installation_id"] = installationId
    out["started_at"] = ArgusTime.iso8601(startedAtMs)
    out["platform"] = "android"
    out["native_capture_installed"] = handlerInstalled
    out["installed_before_js"] = origin == ORIGIN_APP_LAUNCH
    out["context_revision"] = current.contextRevision
    out["identity_epoch"] = current.identityEpoch
    if (current.artifactSetId.isNotEmpty()) out["artifact_set_id"] = current.artifactSetId
    if (current.release.isNotEmpty()) out["release"] = current.release
    return out
  }

  // ---------------------------------------------------------------------------------------------
  // drain / ack
  // ---------------------------------------------------------------------------------------------

  private class UncaughtEntry(val runId: String, val record: UncaughtRecord, val eventId: String, val meta: RunMeta?)

  /** Decoded, not-yet-ACKed uncaught records of previous runs. */
  private fun collectUncaught(p: ArgusPaths, installation: String): List<UncaughtEntry> {
    val out = ArrayList<UncaughtEntry>()
    for (runId in RunStore.listRunIds(p)) {
      if (runId == processRunId) continue
      val file = p.uncaughtFile(runId)
      val size = file.length()
      if (size == 0L) continue // the run did not crash through our handler
      if (size > MAX_UNCAUGHT_FILE_BYTES) {
        quarantine(file, "oversized")
        continue
      }
      val record = try { UncaughtRecordCodec.decode(file.readBytes()) } catch (_: Exception) { null }
      if (record == null) {
        // Torn / corrupt record: it can never become a report. Keep the bytes out of the way.
        quarantine(file, "corrupt")
        continue
      }
      val collectorReportId = "uncaught:" + record.pid + ":" + record.timestampMs
      out.add(
        UncaughtEntry(
          runId, record, EventId.crashEventId(installation, runId, collectorReportId), RunStore.readMeta(runId, p)
        )
      )
    }
    return out
  }

  private fun quarantine(file: File, reason: String) {
    file.renameTo(File(file.parentFile, "uncaught.bad"))
    bump("uncaught_record_$reason")
  }

  private fun uncaughtFragment(entry: UncaughtEntry, p: ArgusPaths, installation: String): Map<String, Any?> {
    val record = entry.record
    return ReportFragment.build(
      ReportFragment.Input(
        installationId = installation,
        processRunId = entry.runId,
        collectorReportId = "uncaught:" + record.pid + ":" + record.timestampMs,
        occurredAtMs = record.timestampMs,
        platform = "android",
        report = linkedMapOf(
          "format" to "argus_android_uncaught",
          "version" to UncaughtRecordCodec.VERSION.toString(),
          "payload" to UncaughtRecordCodec.toPayload(record)
        ),
        run = RunStore.loadRun(entry.runId, p),
        revisionAtCrash = record.contextRevisionAtCrash,
        fallbackArtifactSetId = record.artifactSetId,
        fallbackRelease = record.release
      )
    )
  }

  /** Candidates for exit-info dedup: pending uncaught records plus markers of ACKed ones. */
  private fun dedupCandidates(p: ArgusPaths, pending: List<UncaughtEntry>): List<UncaughtCandidate> {
    val out = ArrayList<UncaughtCandidate>()
    for (entry in pending) {
      out.add(
        UncaughtCandidate(
          entry.eventId, entry.record.pid, entry.record.processName, entry.record.timestampMs, entry.meta?.startedAtMs
        )
      )
    }
    for (runId in RunStore.listRunIds(p)) {
      val marker = p.uncaughtAckedFile(runId)
      if (!marker.isFile) continue
      try {
        val json = JSONObject(marker.readText(Charsets.UTF_8))
        out.add(
          UncaughtCandidate(
            json.getString("event_id"), json.getInt("pid"), json.getString("process_name"),
            json.getLong("timestamp_ms"), RunStore.readMeta(runId, p)?.startedAtMs
          )
        )
      } catch (_: Exception) {
      }
    }
    return out
  }

  /**
   * Turns new `ApplicationExitInfo` records into pending report files, then advances the cursor.
   * Order matters: files first (deterministic names → idempotent if we die in between), cursor last.
   */
  private fun processExitInfo(p: ArgusPaths, installation: String, pendingUncaught: List<UncaughtEntry>) {
    if (Build.VERSION.SDK_INT < 30) return
    val app = appContext ?: return
    val cursor = RunStore.readLong(p.exitStateFile) ?: return // bootstrap has not initialised it
    val entries = ExitInfoReader.read(app, MAX_EXIT_RECORDS)
      .filter { it.record.timestampMs > cursor }
      .sortedBy { it.record.timestampMs }
    if (entries.isEmpty()) return

    val candidates = dedupCandidates(p, pendingUncaught)
    val runs = RunStore.listRunIds(p).mapNotNull { RunStore.readMeta(it, p)?.window() }
    val matched = HashSet<String>()
    var newest = cursor

    for (entry in entries) {
      val exit = entry.record
      newest = maxOf(newest, exit.timestampMs)
      val kind = ExitInfoPolicy.kind(exit.reasonCode)
      if (kind == ExitInfoPolicy.Kind.IGNORE) {
        bump("exit_ignored:" + ExitInfoPolicy.name(exit.reasonCode))
        continue
      }
      val runWindow = ExitInfoDedup.resolveRun(exit, runs, processRunId)
      val run = RunStore.loadRun(runWindow?.processRunId, p)

      var disposition = ReportFragment.DISPOSITION_OBSERVATION
      var duplicateOf: String? = null
      var matchedUncaught: String? = null
      val uncertain = ArrayList<String>()

      if (kind == ExitInfoPolicy.Kind.CRASH) {
        when (val match = ExitInfoDedup.match(exit, candidates, matched)) {
          is ExitInfoDedup.Match.Same -> {
            matched.add(match.eventId)
            matchedUncaught = match.eventId
            duplicateOf = match.eventId
            disposition = ReportFragment.DISPOSITION_DUPLICATE
          }
          is ExitInfoDedup.Match.Ambiguous -> {
            // Not provably the same crash, not provably a new one: an observation, never a 2nd crash.
            uncertain.add("exit_match_ambiguous:" + match.reason)
          }
          ExitInfoDedup.Match.None -> disposition = ReportFragment.DISPOSITION_CRASH
        }
      }

      val payload = LinkedHashMap<String, Any?>()
      payload["reason"] = ExitInfoPolicy.name(exit.reasonCode)
      payload["reason_code"] = exit.reasonCode
      if (exit.description != null) payload["description"] = Bounded.utf8(exit.description, 2048)
      payload["timestamp_ms"] = exit.timestampMs
      payload["pid"] = exit.pid
      payload["process_name"] = exit.processName
      payload["importance"] = exit.importance
      payload["pss_kb"] = exit.pssKb
      payload["rss_kb"] = exit.rssKb
      payload["status"] = exit.status
      payload["matched_uncaught_event_id"] = matchedUncaught
      // Plausibly the crash our handler captured, not provably: the server must not count it as a
      // second crash (the disposition above is bookkeeping and does not travel). Seen on a phone:
      // the "app has stopped" dialog keeps the crashed process alive until it is answered, so the
      // OS exit record can come more than STRICT_AFTER_MS after the handler ran.
      uncertain.firstOrNull { it.startsWith("exit_match_ambiguous:") }?.let { payload["match_uncertain"] = it.substringAfter(':') }

      if (exit.reasonCode == ExitInfoPolicy.REASON_ANR) {
        val trace = entry.readTrace(MAX_TRACE_TEXT_BYTES, truncate = true)
        if (trace != null && trace.isNotEmpty()) {
          payload["trace_text"] = Bounded.utf8(String(trace, Charsets.UTF_8), MAX_TRACE_TEXT_BYTES)
        }
      }

      // Native tombstone (API 31+): a separate report. When we have it, IT is the crash and the
      // exit-info record becomes its companion, so one native crash is still one crash.
      if (exit.reasonCode == ExitInfoPolicy.REASON_CRASH_NATIVE && Build.VERSION.SDK_INT >= 31) {
        val tombstone = entry.readTrace(MAX_TOMBSTONE_BYTES, truncate = false)
        if (tombstone != null && tombstone.isNotEmpty()) {
          val fragment = ReportFragment.build(
            ReportFragment.Input(
              installationId = installation,
              processRunId = runWindow?.processRunId,
              collectorReportId = exit.tombstoneReportId,
              occurredAtMs = exit.timestampMs,
              platform = "android",
              report = linkedMapOf(
                "format" to "android_tombstone_pb",
                "version" to "1",
                "payload_b64" to Base64.encodeToString(tombstone, Base64.NO_WRAP)
              ),
              run = run,
              disposition = ReportFragment.DISPOSITION_CRASH
            )
          )
          val tombstoneEventId = fragment["event_id"] as String
          writePending(p, tombstoneEventId, fragment)
          disposition = ReportFragment.DISPOSITION_DUPLICATE
          duplicateOf = tombstoneEventId
        } else {
          bump("tombstone_unavailable")
        }
      }

      val fragment = ReportFragment.build(
        ReportFragment.Input(
          installationId = installation,
          processRunId = runWindow?.processRunId,
          collectorReportId = exit.collectorReportId,
          occurredAtMs = exit.timestampMs,
          platform = "android",
          report = linkedMapOf("format" to "android_exit_info", "version" to "1", "payload" to payload),
          run = run,
          disposition = disposition,
          duplicateOfEventId = duplicateOf,
          extraUncertainReasons = uncertain
        )
      )
      writePending(p, fragment["event_id"] as String, fragment)
    }

    RunStore.writeLong(p.exitStateFile, newest)
    enforcePendingQuota(p)
  }

  private fun writePending(p: ArgusPaths, eventId: String, fragment: Map<String, Any?>) {
    RunStore.atomicWrite(File(p.exitPendingDir, "$eventId.json"), toJson(fragment).toString().toByteArray(Charsets.UTF_8))
  }

  private fun pendingFiles(p: ArgusPaths): List<File> =
    (p.exitPendingDir.listFiles() ?: emptyArray()).filter { it.isFile && it.name.endsWith(".json") }

  /** Separate, strict quota for the exit-info / tombstone store: oldest files are dropped first. */
  private fun enforcePendingQuota(p: ArgusPaths) {
    val files = pendingFiles(p).sortedBy { it.lastModified() }.toMutableList()
    var bytes = files.sumOf { it.length() }
    while (files.isNotEmpty() && (files.size > MAX_PENDING_FILES || bytes > MAX_PENDING_BYTES)) {
      val victim = files.removeAt(0)
      bytes -= victim.length()
      victim.delete()
      bump("exit_report_dropped_quota")
    }
  }

  /** Every report of a previous run, as wire-v1 crash event fragments (the drain, and the core path). */
  private fun collectReports(p: ArgusPaths, installation: String): List<Map<String, Any?>> {
    val out = ArrayList<Map<String, Any?>>()
    val uncaught = collectUncaught(p, installation)
    guarded("exit_info") { processExitInfo(p, installation, uncaught) }
    for (entry in uncaught) out.add(uncaughtFragment(entry, p, installation))
    for (file in pendingFiles(p).sortedBy { it.name }) {
      try {
        @Suppress("UNCHECKED_CAST")
        out.add(fromJson(JSONObject(file.readText(Charsets.UTF_8))) as Map<String, Any?>)
      } catch (e: Exception) {
        file.delete()
        bump("exit_report_corrupt")
      }
    }
    return out
  }

  fun drainReports(onResult: (List<Map<String, Any?>>) -> Unit) {
    executor.execute {
      var out: List<Map<String, Any?>> = emptyList()
      try {
        val p = paths
        val installation = installationId
        if (p != null && installation != null && enabled) {
          purgeWithheld(p, installation)
          out = collectReports(p, installation)
        }
      } catch (e: Throwable) {
        recordError("drain", e.toString())
      }
      onResult(out)
    }
  }

  /** Persists the user's decision for the next launches (read before JavaScript) and for this run. */
  fun setConsent(granted: Boolean, onResult: (Map<String, Any?>?, CaptureException?) -> Unit) {
    executor.execute {
      val p = paths
      val installation = installationId
      if (p == null) {
        onResult(null, CaptureException("ERR_ARGUS_PERSIST", "native capture did not start"))
        return@execute
      }
      try {
        val bytes = ConsentPolicy.encode(granted)
        RunStore.atomicWrite(p.consentFile, bytes)
        RunStore.atomicWrite(p.runConsentFile(processRunId), bytes)
        if (!granted && installation != null) purgeWithheld(p, installation)
        onResult(linkedMapOf("consent" to (if (granted) ConsentPolicy.GRANTED else ConsentPolicy.WITHHELD), "durable" to true), null)
      } catch (e: Throwable) {
        recordError("consent", e.toString())
        onResult(null, CaptureException("ERR_ARGUS_PERSIST", "consent could not be written"))
      }
    }
  }

  /**
   * Deletes, unsent, every report that consent does not allow to leave the device (see
   * [ConsentPolicy.mustDelete]). Runs before every drain and before the core takes reports.
   */
  private fun purgeWithheld(p: ArgusPaths, installation: String) {
    val current = ConsentPolicy.read(p.consentFile)
    val doomed = ArrayList<String>()
    for (fragment in collectReports(p, installation)) {
      val id = fragment["event_id"] as? String ?: continue
      val run = (fragment["process_run_id"] as? String)?.takeIf { it.isNotEmpty() }?.let { ConsentPolicy.read(p.runConsentFile(it)) }
      if (ConsentPolicy.mustDelete(current, run)) doomed.add(id)
    }
    if (doomed.isEmpty()) return
    removeReports(p, installation, doomed)
    for (i in doomed.indices) bump("consent_report_deleted")
  }

  /**
   * The ONLY code that deletes a report from the local stores: after the server confirmed it
   * ([ackReports]) or after the core's durable queue took it over ([moveReportsToCore]).
   */
  private fun removeReports(p: ArgusPaths, installation: String, ids: List<String>) {
    val uncaught = collectUncaught(p, installation).associateBy { it.eventId }
    var deleted = 0
    for (raw in ids) {
      val id = raw.lowercase()
      if (!EventId.isUuid(id)) { // ids become file names
        bump("ack_invalid_id")
        continue
      }
      val entry = uncaught[id]
      val pending = File(p.exitPendingDir, "$id.json")
      if (entry != null) {
        // Keep a tiny marker so a later exit-info record is still recognised as this crash.
        val marker = JSONObject()
        marker.put("event_id", id)
        marker.put("pid", entry.record.pid)
        marker.put("process_name", entry.record.processName)
        marker.put("timestamp_ms", entry.record.timestampMs)
        RunStore.atomicWrite(p.uncaughtAckedFile(entry.runId), marker.toString().toByteArray(Charsets.UTF_8))
        p.uncaughtFile(entry.runId).delete()
        deleted++
      } else if (pending.isFile) {
        pending.delete()
        deleted++
      } else {
        bump("ack_unknown_id")
      }
    }
    if (deleted > 0) pruneRuns()
  }

  fun ackReports(ids: List<String>, onResult: () -> Unit) {
    executor.execute {
      try {
        val p = paths
        val installation = installationId
        if (p != null && installation != null) removeReports(p, installation, ids)
      } catch (e: Throwable) {
        recordError("ack", e.toString())
      }
      onResult()
    }
  }

  private fun pruneRuns() {
    val p = paths ?: return
    val now = System.currentTimeMillis()
    val pinnedByPending = HashSet<String>()
    for (file in pendingFiles(p)) {
      try {
        val runId = JSONObject(file.readText(Charsets.UTF_8)).optString("process_run_id", "")
        if (runId.isNotEmpty()) pinnedByPending.add(runId)
      } catch (_: Exception) {
      }
    }
    val entries = RunStore.listRunIds(p).map { runId ->
      val started = RunStore.readMeta(runId, p)?.startedAtMs ?: p.runDir(runId).lastModified()
      val pinned = p.uncaughtFile(runId).length() > 0L || runId in pinnedByPending
      RunRetention.Entry(runId, started, pinned)
    }
    for (runId in RunRetention.runsToDelete(entries, processRunId, now)) {
      p.runDir(runId).deleteRecursively()
      bump("runs_pruned")
    }
  }

  // ---------------------------------------------------------------------------------------------
  // health
  // ---------------------------------------------------------------------------------------------

  fun captureHealth(onResult: (Map<String, Any?>) -> Unit) {
    executor.execute {
      val out = LinkedHashMap<String, Any?>()
      try {
        val p = paths
        val installation = installationId
        var pendingCount = 0
        var uncaughtBytes = 0L
        var sidecarBytes = 0L
        var exitBytes = 0L
        if (p != null) {
          for (runId in RunStore.listRunIds(p)) {
            val record = p.uncaughtFile(runId).length()
            uncaughtBytes += record
            sidecarBytes += RunStore.directorySize(p.runDir(runId)) - record
          }
          exitBytes = RunStore.directorySize(p.exitPendingDir)
          pendingCount = pendingFiles(p).size
          if (installation != null) pendingCount += collectUncaught(p, installation).size
        }
        out["platform"] = "android"
        out["capabilities"] = linkedMapOf<String, Any?>(
          "ios_kscrash" to false,
          "android_uncaught" to handlerInstalled,
          "android_exit_info" to (enabled && Build.VERSION.SDK_INT >= 30),
          "android_tombstone" to (enabled && Build.VERSION.SDK_INT >= 31)
        )
        out["native_capture_installed"] = handlerInstalled
        out["installed_before_js"] = origin == ORIGIN_APP_LAUNCH
        out["pending_report_count"] = pendingCount
        out["crash_store_bytes"] = linkedMapOf<String, Any?>(
          "collector" to (uncaughtBytes + exitBytes),
          "android_uncaught" to uncaughtBytes,
          "android_exit_reports" to exitBytes,
          "context_sidecars" to sidecarBytes,
          "total" to (uncaughtBytes + exitBytes + sidecarBytes)
        )
        out["context_revision"] = current.contextRevision
        out["persisted_context_revision"] = persistedRevision
        out["identity_epoch"] = current.identityEpoch
        out["last_context_persist_at"] = lastPersistAtMs?.let { ArgusTime.iso8601(it) }
        out["counters"] = HashMap<String, Any?>(counters)
        out["last_errors"] = ArrayList(errors)
        out["collector"] = linkedMapOf<String, Any?>("name" to "argus-android", "version" to UncaughtRecordCodec.VERSION.toString())
        out["api_level"] = Build.VERSION.SDK_INT
        out["core"] = coreHealth()
        out["consent"] = p?.let { ConsentPolicy.read(it.consentFile) }
      } catch (e: Throwable) {
        recordError("health", e.toString())
      }
      onResult(out)
    }
  }

  private fun guarded(scope: String, block: () -> Unit) {
    try {
      block()
    } catch (e: Throwable) {
      recordError(scope, e.toString())
    }
  }

  private fun recordError(scope: String, message: String) {
    errors.add(
      linkedMapOf("at" to ArgusTime.iso8601(System.currentTimeMillis()), "scope" to scope, "message" to message.take(300))
    )
    while (errors.size > 8) errors.removeAt(0)
    bump("error:$scope")
  }

  private fun bump(key: String) {
    counters[key] = (counters[key] ?: 0) + 1
  }

  // ---------------------------------------------------------------------------------------------
  // org.json <-> plain collections (pending report files)
  // ---------------------------------------------------------------------------------------------

  private fun toJson(value: Any?): Any = when (value) {
    null -> JSONObject.NULL
    is Map<*, *> -> JSONObject().also { obj -> for ((k, v) in value) obj.put(k.toString(), toJson(v)) }
    is Collection<*> -> JSONArray().also { arr -> for (v in value) arr.put(toJson(v)) }
    is String, is Number, is Boolean -> value
    else -> value.toString()
  }

  private fun fromJson(value: Any?): Any? = when (value) {
    null, JSONObject.NULL -> null
    is JSONObject -> LinkedHashMap<String, Any?>().also { map ->
      val keys = value.keys()
      while (keys.hasNext()) {
        val key = keys.next()
        map[key] = fromJson(value.get(key))
      }
    }
    is JSONArray -> ArrayList<Any?>().also { list -> for (i in 0 until value.length()) list.add(fromJson(value.get(i))) }
    else -> value
  }
}
