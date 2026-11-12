// Starts native capture from the application lifecycle, independent of any JS import.
// Registered through `apple.appDelegateSubscribers` in expo-module.config.json; Expo autolinking
// puts it into the generated ExpoModulesProvider, and ExpoAppDelegate instantiates it.
//
// Verified against expo-modules-core 57.0.25, ios/AppDelegates/ExpoAppDelegateSubscriber.swift:
// `subscriberDidRegister()` "is executed just before the main code of the app, thus even before
// any other UIApplicationDelegate function"; `didFinishLaunchingWithOptions` is the documented
// fallback and is idempotent here.

import ExpoModulesCore
import UIKit

public class ArgusAppDelegateSubscriber: ExpoAppDelegateSubscriber {
  public func subscriberDidRegister() {
    ArgusPerformance.shared.start(atLaunch: true)
    ArgusNative.ensureStarted(origin: .appLaunch)
  }

  public func application(
    _ application: UIApplication,
    didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
  ) -> Bool {
    ArgusNative.ensureStarted(origin: .appLaunch)
    // Here, not earlier: only now does UIKit know whether this launch is in the background.
    ArgusPerformance.shared.didFinishLaunching(application)
    return true
  }
}
