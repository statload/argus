package dev.argus.example.crashlab

import android.app.Application
import android.content.Context
import expo.modules.core.interfaces.ApplicationLifecycleListener
import expo.modules.core.interfaces.Package

/**
 * Pre-JS crash: when armed, the crash is posted from `Application.onCreate`. The posted task runs
 * as soon as `onCreate` returned — after every lifecycle listener (including Argus' capture
 * start) and before the React host has loaded the JS bundle.
 */
class CrashLabPackage : Package {
  override fun createApplicationLifecycleListeners(context: Context): List<ApplicationLifecycleListener> {
    return listOf(object : ApplicationLifecycleListener {
      override fun onCreate(application: Application) {
        val prefs = application.getSharedPreferences(CrashLab.PREFS, Context.MODE_PRIVATE)
        if (prefs.getBoolean(CrashLab.CORRUPT_REPORTS_KEY, false)) {
          prefs.edit().remove(CrashLab.CORRUPT_REPORTS_KEY).commit()
          // Before JavaScript drains them (Argus reads its stores only from the drain, or — with
          // the Rust core — on its own start, which may already have run: see the matrix note).
          for (file in CrashLab.reportFiles(application)) CrashLab.corrupt(file)
        }
        if (prefs.getBoolean(CrashLab.PRE_JS_KEY, false)) {
          // Disarm first (synchronously), so the launch after the crash is normal.
          prefs.edit().remove(CrashLab.PRE_JS_KEY).commit()
          CrashLab.crashOnMainThread("Argus crash lab: pre-JS crash")
        }
      }
    })
  }
}
