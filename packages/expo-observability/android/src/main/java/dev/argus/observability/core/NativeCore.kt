package dev.argus.observability.core

import java.nio.ByteBuffer
import java.nio.ByteOrder
import org.json.JSONObject

/** A failed call into the Rust core: an `ARGUS_*` status of argus_core.h, or -1 when it is not in this binary. */
class CoreException(val status: Int, message: String) : Exception("core status $status: $message") {
  companion object {
    const val INVALID_EVENT = 4
  }
}

/** Operation numbers of argus_core.h (`ARGUS_OP_*`). Request and response shapes: `src/ops.rs`. */
object CoreOp {
  const val ENQUEUE_CRASH_REPORT = 17
  const val QUEUE_PUT = 20
  const val QUEUE_PEEK = 21
  const val QUEUE_REMOVE = 22
  const val QUEUE_SIZE = 23
  const val QUEUE_PRUNE = 24
}

/**
 * One open queue. JSON text in, JSON text out. The seam the coordinator is used through
 * (the core in the app, a fake in unit tests).
 */
interface EventQueue {
  @Throws(CoreException::class)
  fun call(operation: Int, request: String): String
}

/**
 * The Rust mobile core (docs/adr/0009-mobile-rust-core.md): `libargus_core.so`, packaged only into
 * apps built with `rustCore: true`. The JNI functions are in crates/mobile-core/src/jni.rs; every
 * result is `status:i32le [handle:u64le — open only] payload`, so nothing here throws from native
 * code. Nothing is called at crash time.
 */
object NativeCore {
  /** The version of the C ABI this file was written against (`ARGUS_CORE_ABI_VERSION`). */
  const val EXPECTED_ABI_VERSION = 1

  @Volatile
  var loadError: String? = null
    private set

  /**
   * ABI version of the library, or null when it is not in this binary (app built without the
   * core, or an ABI the core is not built for): the caller then runs as without the core.
   */
  val abiVersion: Int? by lazy {
    try {
      System.loadLibrary("argus_core")
      nativeAbiVersion()
    } catch (e: Throwable) { // UnsatisfiedLinkError is an Error, not an Exception
      loadError = e.toString().take(300)
      null
    }
  }

  @JvmStatic private external fun nativeAbiVersion(): Int
  @JvmStatic private external fun nativeOpen(config: ByteArray): ByteArray?
  @JvmStatic private external fun nativeCall(handle: Long, operation: Int, input: ByteArray): ByteArray?
  @JvmStatic private external fun nativeClose(handle: Long): Int

  private fun errorOf(status: Int, payload: String): CoreException {
    val message = try { JSONObject(payload).optString("error", "no message") } catch (_: Exception) { "no message" }
    return CoreException(status, message)
  }

  /**
   * Opens (creating if needed) the queue file. Throws when the library is missing, its ABI is
   * another version, or the file cannot be opened (`ARGUS_BUSY`: another handle has it).
   */
  @Throws(CoreException::class)
  fun open(path: String, sdkName: String, sdkVersion: String, environment: String): EventQueue {
    val abi = abiVersion ?: throw CoreException(-1, "the Rust core is not in this binary (${loadError ?: "not loaded"})")
    if (abi != EXPECTED_ABI_VERSION) throw CoreException(-1, "ABI $abi, expected $EXPECTED_ABI_VERSION")
    val config = JSONObject()
    config.put("path", path)
    config.put("sdk", JSONObject().put("name", sdkName).put("version", sdkVersion))
    if (environment.isNotEmpty()) config.put("environment", environment)
    val result = nativeOpen(config.toString().toByteArray(Charsets.UTF_8)) ?: throw CoreException(-1, "out of memory")
    if (result.size < 12) throw CoreException(-1, "malformed result")
    val header = ByteBuffer.wrap(result).order(ByteOrder.LITTLE_ENDIAN)
    val status = header.int
    val handle = header.long
    val payload = String(result, 12, result.size - 12, Charsets.UTF_8)
    if (status != 0 || handle == 0L) throw errorOf(status, payload)
    return Queue(handle)
  }

  private class Queue(private val handle: Long) : EventQueue {
    override fun call(operation: Int, request: String): String {
      val result = nativeCall(handle, operation, request.toByteArray(Charsets.UTF_8)) ?: throw CoreException(-1, "out of memory")
      if (result.size < 4) throw CoreException(-1, "malformed result")
      val status = ByteBuffer.wrap(result).order(ByteOrder.LITTLE_ENDIAN).int
      val payload = String(result, 4, result.size - 4, Charsets.UTF_8)
      if (status != 0) throw errorOf(status, payload)
      return payload
    }

    @Suppress("unused") // the queue lives as long as the process; kept for completeness of the ABI
    fun close() {
      nativeClose(handle)
    }
  }
}
