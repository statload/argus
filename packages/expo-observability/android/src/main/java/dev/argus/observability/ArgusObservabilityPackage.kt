package dev.argus.observability

import android.content.Context
import expo.modules.core.interfaces.ApplicationLifecycleListener
import expo.modules.core.interfaces.Package

/**
 * Discovered by Expo autolinking (file name ends in `Package.kt` and imports
 * `expo.modules.core.interfaces.Package`; verified in expo-modules-autolinking 57.0.17,
 * build/platforms/android/android.js). `ApplicationLifecycleDispatcher.onApplicationCreate`,
 * called from the app's `MainApplication.onCreate`, asks every package for its listeners.
 */
class ArgusObservabilityPackage : Package {
  override fun createApplicationLifecycleListeners(context: Context): List<ApplicationLifecycleListener> {
    return listOf(ArgusApplicationLifecycleListener())
  }
}
