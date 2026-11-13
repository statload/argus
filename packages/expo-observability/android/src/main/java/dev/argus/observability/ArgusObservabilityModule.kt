package dev.argus.observability

import expo.modules.kotlin.Promise
import expo.modules.kotlin.exception.Exceptions
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition
import dev.argus.observability.core.CoreOp
import org.json.JSONArray
import org.json.JSONObject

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

  /** A JS number as JSON: nothing JSON cannot carry. */
  private fun number(value: Double): Any = if (value.isNaN() || value.isInfinite()) Double.MAX_VALUE else value

  /** Runs one core operation and resolves the promise with `map(response)`. */
  private fun core(operation: Int, request: String, promise: Promise, map: (String) -> Any?) {
    ArgusCapture.coreCall(operation, request) { response, error ->
      if (error != null || response == null) promise.reject(error?.code ?: "ERR_ARGUS_CORE", error?.message, null)
      else promise.resolve(map(response))
    }
  }

  private fun toMap(json: String): Map<String, Any?> {
    val out = LinkedHashMap<String, Any?>()
    val obj = JSONObject(json)
    for (key in obj.keys()) {
      val value = obj.get(key)
      out[key] = if (value is JSONObject) toMap(value.toString()) else if (value == JSONObject.NULL) null else value
    }
    return out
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

    AsyncFunction("setConsent") { granted: Boolean, promise: Promise ->
      ensureStarted()
      ArgusCapture.setConsent(granted) { result, error ->
        if (error != null) promise.reject(error.code, error.message, null) else promise.resolve(result)
      }
    }

    AsyncFunction("getCaptureHealth") { promise: Promise ->
      ArgusCapture.captureHealth { health -> promise.resolve(health) }
    }

    // The Rust core's queue (docs/adr/0009-mobile-rust-core.md). `isNativeQueueEnabled` is
    // synchronous: the JS SDK chooses its queue during `init`, and both sides must agree for the
    // whole run. The operations pass JSON text straight through to the core.
    Function("isNativeQueueEnabled") { crashReportsBeforeJs: Boolean ->
      ensureStarted()
      ArgusCapture.claimNativeQueue(crashReportsBeforeJs)
    }

    AsyncFunction("nativeQueuePut") { recordsJson: String, promise: Promise ->
      core(CoreOp.QUEUE_PUT, "{\"records\":$recordsJson}", promise) { null }
    }

    AsyncFunction("nativeQueuePeek") { maxEvents: Double, maxBytes: Double, promise: Promise ->
      val request = JSONObject().put("maxEvents", number(maxEvents)).put("maxBytes", number(maxBytes)).toString()
      core(CoreOp.QUEUE_PEEK, request, promise) { response ->
        // {"records":[...]} → the array, as text: the events are never re-encoded on the way.
        val prefix = "{\"records\":"
        if (response.startsWith(prefix) && response.endsWith("}")) response.substring(prefix.length, response.length - 1) else "[]"
      }
    }

    AsyncFunction("nativeQueueRemove") { ids: List<String>, promise: Promise ->
      core(CoreOp.QUEUE_REMOVE, JSONObject().put("ids", JSONArray(ids)).toString(), promise) { null }
    }

    AsyncFunction("nativeQueueSize") { promise: Promise ->
      core(CoreOp.QUEUE_SIZE, "{}", promise) { toMap(it) }
    }

    AsyncFunction("nativeQueuePrune") { now: Double, maxBytes: Double, maxEvents: Double, promise: Promise ->
      val request = JSONObject().put("now", number(now)).put("maxBytes", number(maxBytes)).put("maxEvents", number(maxEvents)).toString()
      core(CoreOp.QUEUE_PRUNE, request, promise) { toMap(it) }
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
