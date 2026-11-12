package dev.argus.observability

import android.app.ActivityManager
import android.app.ApplicationExitInfo
import android.content.Context
import android.os.Build
import androidx.annotation.RequiresApi
import dev.argus.observability.core.ExitRecord
import java.io.ByteArrayOutputStream
import java.io.InputStream

/**
 * `ActivityManager.getHistoricalProcessExitReasons` (API 30+). Kept in its own class so that
 * devices below API 30 never load a class that references `ApplicationExitInfo`.
 */
@RequiresApi(Build.VERSION_CODES.R)
internal object ExitInfoReader {
  class Entry(val record: ExitRecord, private val info: ApplicationExitInfo) {
    /**
     * Trace attached by the OS: ANR dump text for REASON_ANR (API 30+), tombstone protobuf for
     * REASON_CRASH_NATIVE (API 31+). Returns null when absent, unreadable or larger than [maxBytes]
     * (a protobuf cannot be cut; an oversized text trace is cut by the caller instead).
     */
    fun readTrace(maxBytes: Int, truncate: Boolean): ByteArray? {
      return try {
        val stream: InputStream = info.traceInputStream ?: return null
        stream.use { input ->
          val out = ByteArrayOutputStream()
          val chunk = ByteArray(16 * 1024)
          while (true) {
            val n = input.read(chunk)
            if (n < 0) break
            val room = maxBytes - out.size()
            if (n > room) {
              if (!truncate) return null
              out.write(chunk, 0, room)
              break
            }
            out.write(chunk, 0, n)
          }
          out.toByteArray()
        }
      } catch (_: Exception) {
        null
      }
    }
  }

  /** Newest first, as returned by the OS. Empty on any failure. */
  fun read(context: Context, max: Int): List<Entry> {
    return try {
      val manager = context.getSystemService(Context.ACTIVITY_SERVICE) as? ActivityManager ?: return emptyList()
      manager.getHistoricalProcessExitReasons(context.packageName, 0, max).map { info ->
        Entry(
          ExitRecord(
            reasonCode = info.reason,
            timestampMs = info.timestamp,
            pid = info.pid,
            processName = info.processName ?: "",
            description = info.description,
            importance = info.importance,
            pssKb = info.pss,
            rssKb = info.rss,
            status = info.status
          ),
          info
        )
      }
    } catch (_: Exception) {
      emptyList()
    }
  }
}
