package dev.argus.observability.core

import java.io.File
import java.io.RandomAccessFile

/**
 * Two-slot on-disk context sidecar for ONE process run (runs/<process_run_id>/context.bin).
 *
 * The writer alternates slots, so the slot holding the previous valid revision is never touched
 * by the write in progress: a torn write costs at most the newest revision.
 * Not thread-safe; confined to the capture executor.
 */
class ContextStore(val file: File) {
  private var raf: RandomAccessFile? = RandomAccessFile(file, "rw")
  private var nextSlot = 0

  /**
   * @param critical true → `force(true)` (data + metadata) before returning; false → `force(false)`.
   * The slot index only advances after a fully successful write.
   */
  fun write(snapshot: ContextSnapshot, critical: Boolean) {
    val handle = raf ?: throw IllegalStateException("context store closed")
    val bytes = ContextSnapshotCodec.encode(snapshot)
    handle.seek((nextSlot * ContextSnapshotCodec.SLOT_SIZE).toLong())
    handle.write(bytes)
    handle.channel.force(critical)
    nextSlot = 1 - nextSlot
  }

  fun close() {
    try { raf?.close() } catch (_: Exception) {}
    raf = null
  }

  companion object {
    /** Reads a run's sidecar; null when the file is missing or no slot validates. */
    fun read(file: File, expectedRunId: String?): ContextSnapshotCodec.Recovery? {
      return try {
        if (!file.isFile) return null
        val limit = ContextSnapshotCodec.SLOT_SIZE * 2
        val bytes = file.inputStream().use { input ->
          val buffer = ByteArray(limit)
          var total = 0
          while (total < limit) {
            val n = input.read(buffer, total, limit - total)
            if (n < 0) break
            total += n
          }
          buffer.copyOf(total)
        }
        ContextSnapshotCodec.recover(bytes, expectedRunId)
      } catch (_: Exception) {
        null
      }
    }
  }
}
