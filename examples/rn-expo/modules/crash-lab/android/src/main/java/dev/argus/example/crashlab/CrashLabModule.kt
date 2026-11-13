package dev.argus.example.crashlab

import android.content.Context
import android.os.Handler
import android.os.Looper
import expo.modules.kotlin.exception.Exceptions
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition
import java.io.File
import java.io.RandomAccessFile

/** Test-only crash triggers. Never ship this module in a real app. */
object CrashLab {
  const val PREFS = "argus_crash_lab"
  const val PRE_JS_KEY = "pre_js_crash"
  const val CORRUPT_REPORTS_KEY = "corrupt_reports"

  /**
   * An uncaught Java exception with a cause chain, thrown on the main thread. It is posted to the
   * main looper so it is NOT thrown inside the Expo function call (which would turn it into a JS
   * exception instead of an uncaught one).
   */
  fun crashOnMainThread(message: String) {
    Handler(Looper.getMainLooper()).post {
      throw RuntimeException(message, IllegalStateException("Argus crash lab: root cause"))
    }
  }

  /** A real java.lang.OutOfMemoryError on the main thread: allocate until the heap is exhausted. */
  fun oomOnMainThread() {
    Handler(Looper.getMainLooper()).post {
      val hold = ArrayList<ByteArray>()
      while (true) hold.add(ByteArray(8 * 1024 * 1024))
    }
  }

  /**
   * Overwrites the start of [file] with bytes that are no valid header of anything (SQLite, MMKV,
   * the core's log, an uncaught record, a JSON report). The file keeps its length.
   */
  fun corrupt(file: File): Boolean {
    if (!file.isFile) return false
    return try {
      RandomAccessFile(file, "rw").use { raf ->
        val n = maxOf(64, minOf(raf.length(), 4096L).toInt())
        raf.seek(0)
        raf.write(ByteArray(n) { i -> ((i * 131) xor 0x5A).toByte() })
        raf.fd.sync()
      }
      true
    } catch (_: Exception) {
      false
    }
  }

  /** Every stored crash report of Argus (uncaught records and exit-info / tombstone reports). */
  fun reportFiles(context: Context): List<File> {
    val root = File(context.noBackupFilesDir, "argus")
    val uncaught = File(root, "runs").listFiles()?.map { File(it, "uncaught.rec") }?.filter { it.isFile && it.length() > 0 } ?: emptyList()
    val pending = File(File(root, "exit"), "pending").listFiles()?.filter { it.isFile && it.name.endsWith(".json") } ?: emptyList()
    return uncaught + pending
  }
}

class CrashLabModule : Module() {
  override fun definition() = ModuleDefinition {
    Name("CrashLab")

    Function("crashJava") {
      CrashLab.crashOnMainThread("Argus crash lab: Java crash")
    }

    // An uncaught exception whose message carries personal data: the scrubber's test case.
    Function("crashWithPersonalData") {
      CrashLab.crashOnMainThread("Argus crash lab: payment failed for qa.person@example.com, card 4111 1111 1111 1111")
    }

    // A real native signal: the OS writes a tombstone and records REASON_CRASH_NATIVE (API 30+/31+).
    // There is no NDK code in this app, so the signal is raised against our own process.
    Function("crashSignal") {
      android.system.Os.kill(android.os.Process.myPid(), android.system.OsConstants.SIGSEGV)
    }

    // A crash inside the app's own shared library (null dereference in C++). On API 31+ the OS
    // tombstone carries the frames with the library's build id; Argus resolves them with the
    // unstripped .so.
    Function("crashNativeLib") {
      android.os.Handler(android.os.Looper.getMainLooper()).post { CrashLabNative.nativeCrash() }
    }

    // java.lang.OutOfMemoryError, uncaught, on the main thread (a Java heap OOM: a crash with a stack,
    // unlike a low-memory kill by the OS).
    Function("crashOom") {
      CrashLab.oomOnMainThread()
    }

    // A real main-thread hang (not a crash; long enough for an ANR when input arrives meanwhile).
    Function("blockMainThread") { ms: Double ->
      Handler(Looper.getMainLooper()).post { android.os.SystemClock.sleep(ms.toLong()) }
    }

    // An ordinary process end: the app quits itself (REASON_EXIT_SELF). Not a crash.
    Function("exitClean") {
      Handler(Looper.getMainLooper()).post { System.exit(0) }
    }

    // Automation hook: `adb shell am start -n <pkg>/.MainActivity --es ARGUS_SCENARIO native`.
    Function("scenario") {
      appContext.currentActivity?.intent?.getStringExtra("ARGUS_SCENARIO") ?: ""
    }

    // Automation hook: the matrix configuration of this launch (`--es ARGUS_CONFIG …`, see src/argus.ts).
    Function("config") {
      appContext.currentActivity?.intent?.getStringExtra("ARGUS_CONFIG") ?: ""
    }

    Function("armPreJsCrash") {
      val context = appContext.reactContext ?: throw Exceptions.ReactContextLost()
      // commit(): synchronous, the flag must survive the user killing the app right away.
      context.getSharedPreferences(CrashLab.PREFS, Context.MODE_PRIVATE).edit().putBoolean(CrashLab.PRE_JS_KEY, true).commit()
    }

    // The NEXT launch overwrites every stored crash report before anything reads it.
    Function("armCorruptReports") {
      val context = appContext.reactContext ?: throw Exceptions.ReactContextLost()
      context.getSharedPreferences(CrashLab.PREFS, Context.MODE_PRIVATE).edit().putBoolean(CrashLab.CORRUPT_REPORTS_KEY, true).commit()
    }

    // Corrupts one of the queues in place and ends the process, so nothing rewrites the file
    // before the next launch opens it. `target`: sqlite | mmkv | core.
    Function("corruptQueueAndExit") { target: String ->
      val context = appContext.reactContext ?: throw Exceptions.ReactContextLost()
      val file = when (target) {
        "sqlite" -> File(File(context.filesDir, "SQLite"), "argus-spool.db")
        "mmkv" -> File(File(context.filesDir, "mmkv"), "argus-spool")
        "core" -> File(File(File(context.noBackupFilesDir, "argus"), "core"), "queue.log")
        else -> null
      }
      val done = file != null && CrashLab.corrupt(file)
      Handler(Looper.getMainLooper()).post { System.exit(0) }
      done
    }
  }
}
