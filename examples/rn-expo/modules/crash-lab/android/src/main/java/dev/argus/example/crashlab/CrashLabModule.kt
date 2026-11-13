package dev.argus.example.crashlab

import android.content.Context
import android.os.Handler
import android.os.Looper
import expo.modules.kotlin.exception.Exceptions
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition

/** Test-only crash triggers. Never ship this module in a real app. */
object CrashLab {
  const val PREFS = "argus_crash_lab"
  const val PRE_JS_KEY = "pre_js_crash"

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

    // A real main-thread hang (not a crash, far below the 5 s ANR bar): the main looper is busy for `ms`.
    Function("blockMainThread") { ms: Double ->
      Handler(Looper.getMainLooper()).post { android.os.SystemClock.sleep(ms.toLong()) }
    }

    // Automation hook: `adb shell am start -n <pkg>/.MainActivity --es ARGUS_SCENARIO native`.
    Function("scenario") {
      appContext.currentActivity?.intent?.getStringExtra("ARGUS_SCENARIO") ?: ""
    }

    Function("armPreJsCrash") {
      val context = appContext.reactContext ?: throw Exceptions.ReactContextLost()
      // commit(): synchronous, the flag must survive the user killing the app right away.
      context.getSharedPreferences(CrashLab.PREFS, Context.MODE_PRIVATE).edit().putBoolean(CrashLab.PRE_JS_KEY, true).commit()
    }
  }
}
