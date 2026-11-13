package dev.argus.observability.core

import java.io.File
import java.io.FileOutputStream

/**
 * Immutable descriptor of one process run (runs/<process_run_id>/run.json).
 * Serialised by hand as flat JSON so this file stays free of org.json (plain-JUnit testable).
 */
data class RunMeta(
  val processRunId: String,
  val startedAtMs: Long,
  val pid: Int,
  val processName: String,
  val platform: String,
  /** Build identity known natively at process start (manifest meta-data). */
  val artifactSetId: String,
  val release: String,
  val os: String,
  val osVersion: String,
  val model: String,
  val arch: String,
  val apiLevel: Int,
  val appVersion: String,
  val appBuild: String
) {
  fun deviceWire(): Map<String, Any?> = linkedMapOf(
    "os" to os, "os_version" to osVersion, "model" to model, "arch" to arch, "api_level" to apiLevel
  )

  fun appWire(): Map<String, Any?> = linkedMapOf("version" to appVersion, "build" to appBuild)

  fun window() = RunWindow(processRunId, pid, processName, startedAtMs)

  fun toJson(): String = FlatJson.encode(
    linkedMapOf(
      "v" to "1", "process_run_id" to processRunId, "started_at_ms" to startedAtMs.toString(),
      "pid" to pid.toString(), "process_name" to processName, "platform" to platform,
      "artifact_set_id" to artifactSetId, "release" to release, "os" to os, "os_version" to osVersion,
      "model" to model, "arch" to arch, "api_level" to apiLevel.toString(),
      "app_version" to appVersion, "app_build" to appBuild
    )
  )

  companion object {
    fun fromJson(text: String): RunMeta? {
      val m = FlatJson.decode(text) ?: return null
      return try {
        RunMeta(
          processRunId = m["process_run_id"] ?: return null,
          startedAtMs = (m["started_at_ms"] ?: return null).toLong(),
          pid = (m["pid"] ?: return null).toInt(),
          processName = m["process_name"] ?: "",
          platform = m["platform"] ?: "android",
          artifactSetId = m["artifact_set_id"] ?: "",
          release = m["release"] ?: "",
          os = m["os"] ?: "Android",
          osVersion = m["os_version"] ?: "",
          model = m["model"] ?: "",
          arch = m["arch"] ?: "",
          apiLevel = (m["api_level"] ?: "0").toInt(),
          appVersion = m["app_version"] ?: "",
          appBuild = m["app_build"] ?: ""
        )
      } catch (_: NumberFormatException) {
        null
      }
    }
  }
}

/** Minimal codec for a flat JSON object whose values are all strings. */
object FlatJson {
  fun encode(map: Map<String, String>): String {
    val sb = StringBuilder("{")
    var first = true
    for ((key, value) in map) {
      if (!first) sb.append(',')
      first = false
      quote(sb, key)
      sb.append(':')
      quote(sb, value)
    }
    return sb.append('}').toString()
  }

  private fun quote(sb: StringBuilder, s: String) {
    sb.append('"')
    for (c in s) {
      when {
        c == '"' -> sb.append("\\\"")
        c == '\\' -> sb.append("\\\\")
        c.code < 0x20 -> sb.append(String.format(java.util.Locale.ROOT, "\\u%04x", c.code))
        else -> sb.append(c)
      }
    }
    sb.append('"')
  }

  fun decode(text: String): Map<String, String>? {
    val out = LinkedHashMap<String, String>()
    var i = skipWs(text, 0)
    if (i >= text.length || text[i] != '{') return null
    i = skipWs(text, i + 1)
    if (i < text.length && text[i] == '}') return out
    while (true) {
      val key = readString(text, i) ?: return null
      i = skipWs(text, key.second)
      if (i >= text.length || text[i] != ':') return null
      val value = readString(text, skipWs(text, i + 1)) ?: return null
      out[key.first] = value.first
      i = skipWs(text, value.second)
      if (i >= text.length) return null
      if (text[i] == '}') return out
      if (text[i] != ',') return null
      i = skipWs(text, i + 1)
    }
  }

  private fun skipWs(text: String, from: Int): Int {
    var i = from
    while (i < text.length && text[i].isWhitespace()) i++
    return i
  }

  private fun readString(text: String, from: Int): Pair<String, Int>? {
    if (from >= text.length || text[from] != '"') return null
    val sb = StringBuilder()
    var i = from + 1
    while (i < text.length) {
      val c = text[i]
      when {
        c == '"' -> return Pair(sb.toString(), i + 1)
        c == '\\' -> {
          if (i + 1 >= text.length) return null
          when (val e = text[i + 1]) {
            'u' -> {
              if (i + 6 > text.length) return null
              sb.append(text.substring(i + 2, i + 6).toIntOrNull(16)?.toChar() ?: return null)
              i += 4
            }
            'n' -> sb.append('\n')
            't' -> sb.append('\t')
            'r' -> sb.append('\r')
            else -> sb.append(e)
          }
          i += 2
        }
        else -> { sb.append(c); i++ }
      }
    }
    return null
  }
}

/**
 * On-disk layout (same on iOS, see README):
 *
 *   <root>/installation_id                    lowercase UUID, created once
 *   <root>/identity_epoch                     decimal counter
 *   <root>/runs/<process_run_id>/run.json     immutable run descriptor
 *   <root>/runs/<process_run_id>/context.bin  two-slot ACTX sidecar
 *   <root>/runs/<process_run_id>/uncaught.rec AUCR record (empty unless the run crashed)
 *   <root>/runs/<process_run_id>/uncaught.acked  marker kept after ACK for exit-info dedup
 *   <root>/exit/state                         last processed ApplicationExitInfo timestamp
 *   <root>/exit/pending/<event_id>.json       materialised exit-info / tombstone reports
 *
 * There is deliberately no global "last context" file.
 */
class ArgusPaths(val root: File) {
  val installationIdFile get() = File(root, "installation_id")
  val identityEpochFile get() = File(root, "identity_epoch")
  val runsDir get() = File(root, "runs")
  val exitStateFile get() = File(File(root, "exit"), "state")
  val exitPendingDir get() = File(File(root, "exit"), "pending")
  /** The Rust core's queue (opt-in, docs/adr/0009-mobile-rust-core.md). */
  val coreDir get() = File(root, "core")
  val coreQueueFile get() = File(coreDir, "queue.log")
  /**
   * Written when a JS SDK of this installation claims the native queue; says whether crash
   * reports may be moved into it before JavaScript starts.
   */
  val coreClaimedFile get() = File(coreDir, "claimed")
  /**
   * The user's telemetry consent as the JS SDK last set it (`granted` / `withheld`); absent when
   * the app never used consent. Read before JavaScript starts.
   */
  val consentFile get() = File(root, "consent")

  fun runDir(runId: String) = File(runsDir, runId)
  fun runMetaFile(runId: String) = File(runDir(runId), "run.json")
  fun contextFile(runId: String) = File(runDir(runId), "context.bin")
  fun uncaughtFile(runId: String) = File(runDir(runId), "uncaught.rec")
  fun uncaughtAckedFile(runId: String) = File(runDir(runId), "uncaught.acked")
  /** Consent of one run: inherited from [consentFile] at start, updated when it changes. */
  fun runConsentFile(runId: String) = File(runDir(runId), "consent")
}

/** Consent rules for native crash reports, shared by the drain and the core's before-JS path. */
object ConsentPolicy {
  const val GRANTED = "granted"
  const val WITHHELD = "withheld"

  fun encode(granted: Boolean): ByteArray = ((if (granted) GRANTED else WITHHELD) + "\n").toByteArray(Charsets.UTF_8)

  /** `granted`, `withheld`, or null when the file is absent / unreadable / not one of the two. */
  fun read(file: File): String? {
    val text = try { if (file.isFile) file.readText(Charsets.UTF_8).trim() else return null } catch (_: Exception) { return null }
    return if (text == GRANTED || text == WITHHELD) text else null
  }

  /**
   * A report is deleted unsent when consent is withheld now, or was withheld when its run ended.
   * Nothing recorded means the app does not use consent: the report is sent as before.
   */
  fun mustDelete(current: String?, run: String?): Boolean = current == WITHHELD || run == WITHHELD
}

object RunStore {
  /** write tmp → fsync → rename: the destination is the old or the new content, never torn. */
  fun atomicWrite(file: File, bytes: ByteArray) {
    file.parentFile?.mkdirs()
    val tmp = File(file.parentFile, "." + file.name + ".tmp")
    FileOutputStream(tmp).use { out ->
      out.write(bytes)
      out.fd.sync()
    }
    if (!tmp.renameTo(file)) {
      tmp.delete()
      throw java.io.IOException("rename failed: " + file.name)
    }
  }

  fun writeMeta(meta: RunMeta, paths: ArgusPaths) =
    atomicWrite(paths.runMetaFile(meta.processRunId), meta.toJson().toByteArray(Charsets.UTF_8))

  fun readMeta(runId: String, paths: ArgusPaths): RunMeta? {
    if (!EventId.isUuid(runId)) return null
    return try {
      val meta = RunMeta.fromJson(paths.runMetaFile(runId).readText(Charsets.UTF_8))
      if (meta?.processRunId == runId) meta else null
    } catch (_: Exception) {
      null
    }
  }

  fun listRunIds(paths: ArgusPaths): List<String> =
    (paths.runsDir.list() ?: emptyArray()).filter { EventId.isUuid(it) }

  fun loadRun(runId: String?, paths: ArgusPaths): CrashedRun {
    if (runId == null || !EventId.isUuid(runId)) return CrashedRun(null, null)
    return CrashedRun(readMeta(runId, paths), ContextStore.read(paths.contextFile(runId), runId))
  }

  fun loadOrCreateInstallationId(paths: ArgusPaths): String {
    try {
      val existing = paths.installationIdFile.readText(Charsets.UTF_8).trim().lowercase()
      if (EventId.isUuid(existing)) return existing
    } catch (_: Exception) {
    }
    val id = java.util.UUID.randomUUID().toString()
    atomicWrite(paths.installationIdFile, id.toByteArray(Charsets.UTF_8))
    // Two processes of the same app may race on the very first launch: converge on what is on disk.
    return try {
      val onDisk = paths.installationIdFile.readText(Charsets.UTF_8).trim().lowercase()
      if (EventId.isUuid(onDisk)) onDisk else id
    } catch (_: Exception) {
      id
    }
  }

  fun readLong(file: File): Long? = try {
    file.readText(Charsets.UTF_8).trim().toLongOrNull()
  } catch (_: Exception) {
    null
  }

  fun writeLong(file: File, value: Long) = atomicWrite(file, value.toString().toByteArray(Charsets.UTF_8))

  fun directorySize(dir: File): Long {
    var total = 0L
    val children = dir.listFiles() ?: return 0L
    for (child in children) total += if (child.isDirectory) directorySize(child) else child.length()
    return total
  }
}

/** Bounded retention of old run directories. Pure decision logic. */
object RunRetention {
  data class Entry(val runId: String, val startedAtMs: Long, val pinned: Boolean)

  const val DEFAULT_MAX_RUNS = 24
  /** The server rejects crashes older than 8 days (`too_old`); 14 days leaves margin for skew. */
  const val DEFAULT_MAX_AGE_MS = 14L * 24 * 3600 * 1000

  fun runsToDelete(
    entries: List<Entry>,
    currentRunId: String,
    nowMs: Long,
    maxRuns: Int = DEFAULT_MAX_RUNS,
    maxAgeMs: Long = DEFAULT_MAX_AGE_MS
  ): List<String> {
    val delete = ArrayList<String>()
    var keptUnpinned = 0
    val sorted = entries.filter { it.runId != currentRunId }
      .sortedWith(compareByDescending<Entry> { it.startedAtMs }.thenBy { it.runId })
    for (entry in sorted) {
      if (nowMs - entry.startedAtMs > maxAgeMs) {
        delete.add(entry.runId) // even when pinned: the report can no longer be accepted
      } else if (entry.pinned) {
        continue
      } else if (keptUnpinned >= maxRuns) {
        delete.add(entry.runId)
      } else {
        keptUnpinned++
      }
    }
    return delete
  }
}
