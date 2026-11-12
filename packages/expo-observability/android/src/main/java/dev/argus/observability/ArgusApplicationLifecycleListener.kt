package dev.argus.observability

import android.app.Application
import expo.modules.core.interfaces.ApplicationLifecycleListener

/**
 * Starts native capture at process start, before the React host / JS runtime exists and
 * independent of any JS import. Runs in every process of the app that goes through
 * `Application.onCreate`; each process gets its own process_run_id and run directory.
 */
class ArgusApplicationLifecycleListener : ApplicationLifecycleListener {
  override fun onCreate(application: Application) {
    try {
      ArgusPerformance.start(application, true)
    } catch (_: Throwable) {
      // Measurement is optional; crash capture below must still start.
    }
    try {
      ArgusCapture.start(application, ArgusCapture.ORIGIN_APP_LAUNCH)
    } catch (_: Throwable) {
      // Capture must never take the host application down.
    }
  }
}
