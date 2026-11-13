// Pre-JS crash: when armed, crash inside `didFinishLaunchingWithOptions`, i.e. during application
// start and before React Native has loaded the JS bundle. Argus' own subscriber starts capture in
// `subscriberDidRegister()`, which runs earlier than any `UIApplicationDelegate` callback.

import ExpoModulesCore
import UIKit

public class CrashLabAppDelegateSubscriber: ExpoAppDelegateSubscriber {
  public func application(
    _ application: UIApplication,
    didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
  ) -> Bool {
    let defaults = UserDefaults.standard
    if defaults.bool(forKey: CrashLab.corruptReportsKey) {
      defaults.removeObject(forKey: CrashLab.corruptReportsKey)
      defaults.synchronize()
      // Before JavaScript drains them: Argus reads the report store only from its drain (or,
      // with the Rust core, from its own start, which has already run — see the matrix note).
      let reports = CrashLab.applicationSupport.appendingPathComponent("argus/kscrash/Reports", isDirectory: true)
      for url in CrashLab.files(below: reports) where url.pathExtension == "json" { CrashLab.corrupt(url) }
    }
    if defaults.bool(forKey: CrashLab.preJsKey) {
      // Disarm first, and make sure that is on disk, so the launch after the crash is normal.
      defaults.removeObject(forKey: CrashLab.preJsKey)
      defaults.synchronize()
      CrashLab.crashNow()
    }
    return true
  }
}
