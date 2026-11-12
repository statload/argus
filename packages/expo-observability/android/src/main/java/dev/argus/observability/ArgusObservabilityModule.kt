package dev.argus.observability

import expo.modules.kotlin.Promise
import expo.modules.kotlin.exception.Exceptions
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition

/**
 * JS surface. Deliberately thin: every function hands off to ArgusCapture's private executor, so
 * no file IO happens on the JS thread or the main thread.
 */
class ArgusObservabilityModule : Module() {
  private fun ensureStarted() {
    // No-op when Application.onCreate already started capture; otherwise capture starts here (late).
    val context = appContext.reactContext ?: throw Exceptions.ReactContextLost()
    ArgusCapture.start(context, ArgusCapture.ORIGIN_JAVASCRIPT)
  }

  override fun definition() = ModuleDefinition {
    Name("ArgusObservability")

    AsyncFunction("install") { options: Map<String, Any?>, promise: Promise ->
      ensureStarted()
      ArgusCapture.install(options) { result -> promise.resolve(result) }
    }

    AsyncFunction("getRunInfo") { promise: Promise ->
      ensureStarted()
      ArgusCapture.runInfo { result -> promise.resolve(result) }
    }

    AsyncFunction("persistContext") { set: Map<String, String>, clear: List<String>, critical: Boolean, promise: Promise ->
      ensureStarted()
      ArgusCapture.persistContext(set, clear, critical) { result, error ->
        if (error != null) promise.reject(error.code, error.message, null) else promise.resolve(result)
      }
    }

    AsyncFunction("resetIdentity") { promise: Promise ->
      ensureStarted()
      ArgusCapture.resetIdentity { result, error ->
        if (error != null) promise.reject(error.code, error.message, null) else promise.resolve(result)
      }
    }

    AsyncFunction("drainReports") { promise: Promise ->
      ensureStarted()
      ArgusCapture.drainReports { reports -> promise.resolve(reports) }
    }

    AsyncFunction("ackReports") { ids: List<String>, promise: Promise ->
      ArgusCapture.ackReports(ids) { promise.resolve() }
    }

    AsyncFunction("getCaptureHealth") { promise: Promise ->
      ArgusCapture.captureHealth { health -> promise.resolve(health) }
    }

    // Performance. Synchronous on purpose: the caller is timing something, and an async hop would
    // add the bridge's own latency to the number. Each call is a few clock reads under a lock.
    Function("getAppStartTiming") { ->
      ArgusPerformance.appStartTiming(appContext.reactContext)
    }

    Function("startHangMonitor") { thresholdMs: Double, severeMs: Double ->
      ArgusPerformance.startHangMonitor(appContext.reactContext, thresholdMs.toLong(), severeMs.toLong())
    }

    Function("stopHangMonitor") { ->
      ArgusPerformance.stopHangMonitor()
    }

    Function("takePerformanceSample") { ->
      ArgusPerformance.takeSample()
    }
  }
}
