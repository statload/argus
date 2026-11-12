package dev.argus.observability

import dev.argus.observability.core.UncaughtRecordCodec
import java.io.File
import java.io.FileOutputStream
import java.util.concurrent.atomic.AtomicLong
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Plain-JVM JUnit 4 tests of the handler's delegation contract (the handler has no Android
 * imports). Real process termination and the platform's KillApplicationHandler are device checks.
 */
class ArgusUncaughtHandlerTest {
  private class Recording : Thread.UncaughtExceptionHandler {
    val seen = ArrayList<Throwable>()
    override fun uncaughtException(t: Thread, e: Throwable) { seen.add(e) }
  }

  private fun tempFile(): File = File.createTempFile("argus-uncaught", ".rec").also { it.deleteOnExit() }

  private fun handler(previous: Thread.UncaughtExceptionHandler?, out: FileOutputStream?) =
    ArgusUncaughtHandler(previous, out, 4321, "com.example.app", "android-1.2.0-34", "app@1.2.0+34", AtomicLong(9))

  @Test fun writesRecordThenDelegatesToPreviousHandler() {
    val file = tempFile()
    val previous = Recording()
    val handler = handler(previous, FileOutputStream(file))
    val error = IllegalStateException("boom")
    handler.uncaughtException(Thread.currentThread(), error)

    assertEquals(1, previous.seen.size)
    assertSame(error, previous.seen[0])
    assertTrue(handler.recordWritten)
    val record = UncaughtRecordCodec.decode(file.readBytes())!!
    assertEquals("boom", record.exceptions[0].message)
    assertEquals(9L, record.contextRevisionAtCrash)
    assertEquals(4321, record.pid)
    assertEquals(Thread.currentThread().name, record.threadName)
  }

  @Test fun delegatesEvenWhenCaptureThrows() {
    val file = tempFile()
    val closed = FileOutputStream(file).also { it.close() } // every write now throws IOException
    val previous = Recording()
    val handler = handler(previous, closed)
    handler.uncaughtException(Thread.currentThread(), RuntimeException("x"))
    assertEquals(1, previous.seen.size)
    assertFalse(handler.recordWritten)

    // No file at all (could not be opened at install): still delegates.
    val previous2 = Recording()
    handler(previous2, null).uncaughtException(Thread.currentThread(), RuntimeException("y"))
    assertEquals(1, previous2.seen.size)
  }

  @Test fun reentrantCrashSkipsCaptureButStillDelegates() {
    val file = tempFile()
    val previous = Recording()
    val handler = handler(previous, FileOutputStream(file))
    handler.uncaughtException(Thread.currentThread(), RuntimeException("first"))
    val sizeAfterFirst = file.length()
    handler.uncaughtException(Thread.currentThread(), RuntimeException("second"))
    assertEquals(2, previous.seen.size)
    assertEquals("only the first crash is recorded", sizeAfterFirst, file.length())
    assertEquals("first", UncaughtRecordCodec.decode(file.readBytes())!!.exceptions[0].message)
  }

  @Test fun previousHandlerFailurePropagatesUnchanged() {
    val failing = Thread.UncaughtExceptionHandler { _, _ -> throw IllegalArgumentException("from previous") }
    val handler = handler(failing, FileOutputStream(tempFile()))
    try {
      handler.uncaughtException(Thread.currentThread(), RuntimeException("x"))
      throw AssertionError("expected the previous handler's exception")
    } catch (e: IllegalArgumentException) {
      assertEquals("from previous", e.message)
    }
    assertTrue(handler.recordWritten)
  }

  @Test fun withoutPreviousHandlerItSimplyReturns() {
    handler(null, FileOutputStream(tempFile())).uncaughtException(Thread.currentThread(), RuntimeException("x"))
  }
}
