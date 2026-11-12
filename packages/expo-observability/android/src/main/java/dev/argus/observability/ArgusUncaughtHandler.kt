package dev.argus.observability

import dev.argus.observability.core.UncaughtRecordCodec
import java.io.FileOutputStream
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.zip.CRC32

/**
 * Process-wide `Thread.UncaughtExceptionHandler`.
 *
 * Contract:
 *  - everything it needs (file descriptor, buffer, CRC, pid, process name) is prepared at install
 *    time; the fatal path does one bounded serialisation, one `write` and one `fsync`;
 *  - no coroutines, no JS bridge, no network, no locks (a single CAS is the reentrancy guard);
 *  - the previous handler is ALWAYS invoked, from `finally`, even if our code throws — the
 *    platform's termination behaviour is never changed. We never swallow, rethrow or keep the
 *    process alive. If there was no previous handler we simply return, exactly as if we were absent.
 *
 * This is a Java-level handler, not a POSIX signal handler: C/C++ crashes never reach it.
 * A thread with its own `Thread.setUncaughtExceptionHandler` bypasses the default handler entirely.
 */
internal class ArgusUncaughtHandler(
  private val previous: Thread.UncaughtExceptionHandler?,
  private val out: FileOutputStream?,
  private val pid: Int,
  private val processName: String,
  private val artifactSetId: String,
  private val release: String,
  private val inMemoryRevision: AtomicLong
) : Thread.UncaughtExceptionHandler {
  private val entered = AtomicBoolean(false)
  private val buffer = ByteArray(UncaughtRecordCodec.BUFFER_SIZE)
  private val crc = CRC32()

  @Volatile
  var recordWritten = false
    private set

  override fun uncaughtException(thread: Thread, throwable: Throwable) {
    try {
      // Reentrancy guard: a second crash (another thread, or a failure inside this block) must
      // not run the capture path again — it goes straight to the previous handler.
      if (entered.compareAndSet(false, true)) {
        capture(thread, throwable)
      }
    } catch (_: Throwable) {
      // Includes OutOfMemoryError / StackOverflowError: capture is best effort, termination is not.
    } finally {
      previous?.uncaughtException(thread, throwable)
    }
  }

  private fun capture(thread: Thread, throwable: Throwable) {
    val stream = out ?: return
    val length = UncaughtRecordCodec.encode(
      buffer, crc, System.currentTimeMillis(), pid, inMemoryRevision.get(),
      thread.id, thread.name, processName, artifactSetId, release, throwable
    )
    stream.write(buffer, 0, length)
    stream.fd.sync()
    recordWritten = true
  }
}
