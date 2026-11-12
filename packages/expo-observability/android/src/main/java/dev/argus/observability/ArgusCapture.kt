package dev.argus.observability

import android.app.Application
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.os.Process
import android.util.Base64
import dev.argus.observability.core.ArgusPaths
import dev.argus.observability.core.ArgusTime
import dev.argus.observability.core.Bounded
import dev.argus.observability.core.ContextSnapshot
import dev.argus.observability.core.ContextSnapshotCodec
import dev.argus.observability.core.ContextStore
import dev.argus.observability.core.EventId
import dev.argus.observability.core.ExitInfoDedup
import dev.argus.observability.core.ExitInfoPolicy
import dev.argus.observability.core.ExitRecord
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
        if (enabled) {
          val runDir = p.runDir(processRunId)
          runDir.mkdirs()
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
    pruneRuns()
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

  fun drainReports(onResult: (List<Map<String, Any?>>) -> Unit) {
    executor.execute {
      val out = ArrayList<Map<String, Any?>>()
      try {
        val p = paths
        val installation = installationId
        if (p != null && installation != null && enabled) {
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
        }
      } catch (e: Throwable) {
        recordError("drain", e.toString())
      }
      onResult(out)
    }
  }

  /** The ONLY path that deletes a report from the local stores. */
  fun ackReports(ids: List<String>, onResult: () -> Unit) {
    executor.execute {
      try {
        val p = paths
        val installation = installationId
        if (p != null && installation != null) {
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
