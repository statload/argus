package dev.argus.observability.core

import java.util.zip.CRC32

/** A decoded uncaught-exception record. Becomes the `argus_android_uncaught` payload. */
data class UncaughtRecord(
  val timestampMs: Long,
  val pid: Int,
  /** In-memory context revision when the handler ran (compared with the persisted sidecar). */
  val contextRevisionAtCrash: Long,
  val threadId: Long,
  val threadName: String,
  val processName: String,
  /** Build identity held in memory by the handler; fallback when the run left no descriptor. */
  val artifactSetId: String,
  val release: String,
  val exceptions: List<UncaughtException>,
  /** The bounded buffer filled up, or a chain/stack limit was hit. */
  val truncated: Boolean
)

data class UncaughtException(val className: String, val message: String?, val frames: List<UncaughtFrame>)

data class UncaughtFrame(val className: String, val method: String, val file: String?, val line: Int)

/**
 * Binary record written by the uncaught-exception handler ("AUCR" v1, little-endian):
 *
 *   0  4  magic "AUCR"        4  2  version = 1     6  2  flags (bit0 = truncated)
 *   8  4  body_len            12 4  crc32 over bytes[4..12) ++ body
 *   16 …  body:
 *     i64 timestamp_ms, i32 pid, i64 context_revision_at_crash, i64 thread_id,
 *     str thread_name, str process_name, str artifact_set_id, str release, u8 exception_count,
 *     per exception: str class, u8 has_message, [str message], u16 frame_count,
 *       per frame: str class, str method, u8 has_file, [str file], i32 line
 *   str = u16 byte_len + utf8 (truncated on a code-point boundary to the field limit)
 *
 * The encoder is written for the fatal path: it works on a caller-supplied, pre-allocated buffer,
 * encodes UTF-8 by hand (no String.toByteArray), never grows anything and never throws for
 * "does not fit" — it stops and sets the truncated flag instead. `Throwable.getStackTrace()` and
 * `getMessage()` may still allocate; that is unavoidable and the caller wraps the call in
 * try/catch(Throwable).
 */
object UncaughtRecordCodec {
  const val VERSION = 1
  const val HEADER_SIZE = 16
  const val BUFFER_SIZE = 128 * 1024
  /** Thrown exception + cause chain of at most 8 (wire-v1 §4). */
  const val MAX_EXCEPTIONS = 9
  const val MAX_FRAMES = 128
  const val MAX_NAME_BYTES = 512
  const val MAX_MESSAGE_BYTES = 2048
  const val MAX_THREAD_NAME_BYTES = 256
  private const val FLAG_TRUNCATED = 1

  private class Writer(val buf: ByteArray, var pos: Int) {
    var truncated = false

    fun fits(n: Int) = pos + n <= buf.size

    fun u8(v: Int) { buf[pos++] = v.toByte() }

    fun u16At(at: Int, v: Int) {
      buf[at] = v.toByte()
      buf[at + 1] = (v ushr 8).toByte()
    }

    fun i32At(at: Int, v: Int) {
      buf[at] = v.toByte()
      buf[at + 1] = (v ushr 8).toByte()
      buf[at + 2] = (v ushr 16).toByte()
      buf[at + 3] = (v ushr 24).toByte()
    }

    fun i32(v: Int) { i32At(pos, v); pos += 4 }

    fun i64(v: Long) {
      i32(v.toInt())
      i32((v ushr 32).toInt())
    }

    /** Worst-case bytes [str] may need for [value] with the given cap. */
    fun strBound(value: String?, maxBytes: Int): Int = 2 + minOf(maxBytes, (value?.length ?: 0) * 3)

    /** Writes u16 length + UTF-8, cutting at [maxBytes] on a code-point boundary. Caller checked [fits]. */
    fun str(value: String?, maxBytes: Int) {
      val lengthAt = pos
      pos += 2
      val start = pos
      if (value != null) {
        var i = 0
        val n = value.length
        while (i < n) {
          var cp = value[i].code
          var units = 1
          if (cp in 0xD800..0xDBFF && i + 1 < n) {
            val low = value[i + 1].code
            if (low in 0xDC00..0xDFFF) {
              cp = 0x10000 + ((cp - 0xD800) shl 10) + (low - 0xDC00)
              units = 2
            } else {
              cp = 0xFFFD
            }
          } else if (cp in 0xD800..0xDFFF) {
            cp = 0xFFFD
          }
          val need = if (cp < 0x80) 1 else if (cp < 0x800) 2 else if (cp < 0x10000) 3 else 4
          if (pos - start + need > maxBytes) {
            break
          }
          when (need) {
            1 -> buf[pos++] = cp.toByte()
            2 -> {
              buf[pos++] = (0xC0 or (cp ushr 6)).toByte()
              buf[pos++] = (0x80 or (cp and 0x3F)).toByte()
            }
            3 -> {
              buf[pos++] = (0xE0 or (cp ushr 12)).toByte()
              buf[pos++] = (0x80 or ((cp ushr 6) and 0x3F)).toByte()
              buf[pos++] = (0x80 or (cp and 0x3F)).toByte()
            }
            else -> {
              buf[pos++] = (0xF0 or (cp ushr 18)).toByte()
              buf[pos++] = (0x80 or ((cp ushr 12) and 0x3F)).toByte()
              buf[pos++] = (0x80 or ((cp ushr 6) and 0x3F)).toByte()
              buf[pos++] = (0x80 or (cp and 0x3F)).toByte()
            }
          }
          i += units
        }
      }
      u16At(lengthAt, pos - start)
    }
  }

  /**
   * Serialises [throwable] into [buf]. Returns the number of bytes to write to the file.
   * @param crc a pre-allocated CRC32 (it is reset here) so nothing is allocated for it at crash time.
   */
  fun encode(
    buf: ByteArray,
    crc: CRC32,
    timestampMs: Long,
    pid: Int,
    contextRevisionAtCrash: Long,
    threadId: Long,
    threadName: String?,
    processName: String?,
    artifactSetId: String?,
    release: String?,
    throwable: Throwable
  ): Int {
    val w = Writer(buf, HEADER_SIZE)
    w.i64(timestampMs)
    w.i32(pid)
    w.i64(contextRevisionAtCrash)
    w.i64(threadId)
    w.str(threadName, MAX_THREAD_NAME_BYTES)
    w.str(processName, MAX_THREAD_NAME_BYTES)
    w.str(artifactSetId, ContextSnapshotCodec.MAX_ID_BYTES)
    w.str(release, ContextSnapshotCodec.MAX_RELEASE_BYTES)
    val countAt = w.pos
    w.u8(0)

    var exceptionCount = 0
    var current: Throwable? = throwable
    while (current != null) {
      if (exceptionCount >= MAX_EXCEPTIONS) {
        w.truncated = true
        break
      }
      val className = current.javaClass.name
      val message: String? = try { current.message } catch (_: Throwable) { null }
      if (!w.fits(w.strBound(className, MAX_NAME_BYTES) + 1 + w.strBound(message, MAX_MESSAGE_BYTES) + 2)) {
        w.truncated = true
        break
      }
      w.str(className, MAX_NAME_BYTES)
      if (message == null) {
        w.u8(0)
      } else {
        w.u8(1)
        w.str(message, MAX_MESSAGE_BYTES)
      }
      val frameCountAt = w.pos
      w.pos += 2
      var frameCount = 0
      val frames: Array<StackTraceElement>? = try { current.stackTrace } catch (_: Throwable) { null }
      if (frames != null) {
        for (frame in frames) {
          if (frameCount >= MAX_FRAMES) {
            w.truncated = true
            break
          }
          val file = frame.fileName
          val need = w.strBound(frame.className, MAX_NAME_BYTES) + w.strBound(frame.methodName, MAX_NAME_BYTES) +
            1 + w.strBound(file, MAX_NAME_BYTES) + 4
          if (!w.fits(need)) {
            w.truncated = true
            break
          }
          w.str(frame.className, MAX_NAME_BYTES)
          w.str(frame.methodName, MAX_NAME_BYTES)
          if (file == null) {
            w.u8(0)
          } else {
            w.u8(1)
            w.str(file, MAX_NAME_BYTES)
          }
          w.i32(frame.lineNumber)
          frameCount++
        }
      }
      w.u16At(frameCountAt, frameCount)
      exceptionCount++
      val cause = current.cause
      // A self-referential cause would otherwise only be stopped by MAX_EXCEPTIONS.
      current = if (cause === current || cause === throwable) null else cause
    }
    buf[countAt] = exceptionCount.toByte()

    val bodyLength = w.pos - HEADER_SIZE
    buf[0] = 0x41; buf[1] = 0x55; buf[2] = 0x43; buf[3] = 0x52 // "AUCR"
    w.u16At(4, VERSION)
    w.u16At(6, if (w.truncated) FLAG_TRUNCATED else 0)
    w.i32At(8, bodyLength)
    crc.reset()
    crc.update(buf, 4, 8)
    crc.update(buf, HEADER_SIZE, bodyLength)
    w.i32At(12, crc.value.toInt())
    return w.pos
  }

  private class Reader(val buf: ByteArray, var pos: Int, val end: Int) {
    fun need(n: Int) { if (pos + n > end) throw IllegalStateException("record truncated") }
    fun u8(): Int { need(1); return buf[pos++].toInt() and 0xFF }
    fun u16(): Int { need(2); val v = (buf[pos].toInt() and 0xFF) or ((buf[pos + 1].toInt() and 0xFF) shl 8); pos += 2; return v }
    fun i32(): Int {
      need(4)
      val v = (buf[pos].toInt() and 0xFF) or ((buf[pos + 1].toInt() and 0xFF) shl 8) or
        ((buf[pos + 2].toInt() and 0xFF) shl 16) or ((buf[pos + 3].toInt() and 0xFF) shl 24)
      pos += 4
      return v
    }
    fun i64(): Long { val lo = i32().toLong() and 0xFFFFFFFFL; val hi = i32().toLong(); return (hi shl 32) or lo }
    fun str(): String { val n = u16(); need(n); val s = String(buf, pos, n, Charsets.UTF_8); pos += n; return s }
  }

  /** Returns null for an empty, torn, corrupt or unknown-version record. */
  fun decode(bytes: ByteArray): UncaughtRecord? {
    try {
      if (bytes.size < HEADER_SIZE) return null
      if (bytes[0].toInt() != 0x41 || bytes[1].toInt() != 0x55 || bytes[2].toInt() != 0x43 || bytes[3].toInt() != 0x52) return null
      val header = Reader(bytes, 4, HEADER_SIZE)
      if (header.u16() != VERSION) return null
      val flags = header.u16()
      val bodyLength = header.i32()
      val stored = header.i32().toLong() and 0xFFFFFFFFL
      if (bodyLength < 0 || HEADER_SIZE + bodyLength > bytes.size) return null
      val crc = CRC32()
      crc.update(bytes, 4, 8)
      crc.update(bytes, HEADER_SIZE, bodyLength)
      if (crc.value != stored) return null

      val r = Reader(bytes, HEADER_SIZE, HEADER_SIZE + bodyLength)
      val timestampMs = r.i64()
      val pid = r.i32()
      val revision = r.i64()
      val threadId = r.i64()
      val threadName = r.str()
      val processName = r.str()
      val artifactSetId = r.str()
      val release = r.str()
      val exceptionCount = r.u8()
      val exceptions = ArrayList<UncaughtException>(exceptionCount)
      for (e in 0 until exceptionCount) {
        val className = r.str()
        val message = if (r.u8() == 1) r.str() else null
        val frameCount = r.u16()
        val frames = ArrayList<UncaughtFrame>(frameCount)
        for (f in 0 until frameCount) {
          val frameClass = r.str()
          val method = r.str()
          val file = if (r.u8() == 1) r.str() else null
          frames.add(UncaughtFrame(frameClass, method, file, r.i32()))
        }
        exceptions.add(UncaughtException(className, message, frames))
      }
      return UncaughtRecord(
        timestampMs, pid, revision, threadId, threadName, processName, artifactSetId, release, exceptions,
        (flags and FLAG_TRUNCATED) != 0
      )
    } catch (_: Exception) {
      return null
    }
  }

  /** wire-v1 `argus_android_uncaught` payload (v1). */
  fun toPayload(record: UncaughtRecord): Map<String, Any?> {
    val exceptions = record.exceptions.map { exception ->
      val out = LinkedHashMap<String, Any?>()
      out["class"] = exception.className
      if (exception.message != null) out["message"] = exception.message
      out["frames"] = exception.frames.map { frame ->
        val f = LinkedHashMap<String, Any?>()
        f["class"] = frame.className
        f["method"] = frame.method
        if (frame.file != null) f["file"] = frame.file
        f["line"] = frame.line
        f
      }
      out
    }
    val payload = LinkedHashMap<String, Any?>()
    payload["thread"] = linkedMapOf<String, Any?>("name" to record.threadName, "id" to record.threadId)
    payload["exceptions"] = exceptions
    payload["timestamp_ms"] = record.timestampMs
    payload["pid"] = record.pid
    payload["process_name"] = record.processName
    if (record.truncated) payload["truncated"] = true
    return payload
  }
}
