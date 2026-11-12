package dev.argus.example.crashlab

/** JNI entry into libcrashlab.so. Kept from R8 by consumer-rules.pro (JNI resolves it by name). */
object CrashLabNative {
  init {
    System.loadLibrary("crashlab")
  }

  @JvmStatic
  external fun nativeCrash()
}
