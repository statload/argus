package dev.argus.observability.core

import java.security.MessageDigest

/** Deterministic crash event ids (wire-v1 §5). Pure JVM. */
object EventId {
  /** RFC 4122 URL namespace, fixed by wire-v1. */
  const val NAMESPACE = "6ba7b811-9dad-11d1-80b4-00c04fd430c8"
  /** Placeholder used in the name when the crashed run could not be identified. */
  const val UNKNOWN_RUN = "unknown"

  /** UUIDv5(namespace, "<installation_id>/<process_run_id>/<collector_report_id>"), lowercase. */
  fun crashEventId(installationId: String, processRunId: String?, collectorReportId: String): String {
    val run = if (processRunId.isNullOrEmpty()) UNKNOWN_RUN else processRunId
    return uuidV5(NAMESPACE, "$installationId/$run/$collectorReportId")
  }

  fun uuidV5(namespace: String, name: String): String {
    val digest = MessageDigest.getInstance("SHA-1")
    digest.update(uuidBytes(namespace))
    digest.update(name.toByteArray(Charsets.UTF_8))
    val hash = digest.digest().copyOf(16)
    hash[6] = ((hash[6].toInt() and 0x0F) or 0x50).toByte()
    hash[8] = ((hash[8].toInt() and 0x3F) or 0x80).toByte()
    val hex = StringBuilder(36)
    for (i in 0 until 16) {
      if (i == 4 || i == 6 || i == 8 || i == 10) hex.append('-')
      val v = hash[i].toInt() and 0xFF
      hex.append(HEX[v ushr 4]).append(HEX[v and 0x0F])
    }
    return hex.toString()
  }

  private const val HEX = "0123456789abcdef"

  private fun uuidBytes(uuid: String): ByteArray {
    val hex = uuid.replace("-", "")
    require(hex.length == 32) { "not a uuid" }
    return ByteArray(16) { i -> hex.substring(i * 2, i * 2 + 2).toInt(16).toByte() }
  }

  /** Canonical 36-char UUID check; ids are used as file / directory names. */
  fun isUuid(value: String): Boolean {
    if (value.length != 36) return false
    for (i in value.indices) {
      val c = value[i]
      val dash = i == 8 || i == 13 || i == 18 || i == 23
      if (dash) {
        if (c != '-') return false
      } else if (!(c in '0'..'9' || c in 'a'..'f' || c in 'A'..'F')) {
        return false
      }
    }
    return true
  }
}

object ArgusTime {
  /** RFC 3339 UTC with millisecond precision. Pure arithmetic (minSdk 24 has no java.time). */
  fun iso8601(ms: Long): String {
    val seconds = Math.floorDiv(ms, 1000L)
    val millis = Math.floorMod(ms, 1000L)
    val days = Math.floorDiv(seconds, 86_400L)
    val rem = Math.floorMod(seconds, 86_400L)
    // Civil-from-days (Howard Hinnant).
    val z = days + 719_468
    val era = Math.floorDiv(z, 146_097L)
    val doe = z - era * 146_097
    val yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365
    val doy = doe - (365 * yoe + yoe / 4 - yoe / 100)
    val mp = (5 * doy + 2) / 153
    val day = doy - (153 * mp + 2) / 5 + 1
    val month = if (mp < 10) mp + 3 else mp - 9
    val year = yoe + era * 400 + (if (month <= 2) 1 else 0)
    return String.format(
      java.util.Locale.ROOT, "%04d-%02d-%02dT%02d:%02d:%02d.%03dZ",
      year, month, day, rem / 3600, (rem % 3600) / 60, rem % 60, millis
    )
  }
}
