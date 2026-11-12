// A real native crash from the app's own shared library, for the ELF symbolication check.
// The stripped libcrashlab.so ships in the APK; the unstripped one (with DWARF + the same GNU
// build id) is uploaded to Argus as an `elf` artifact.
#include <jni.h>

namespace crashlab {

__attribute__((noinline)) int read_through(volatile int* pointer) {
  return *pointer; // SIGSEGV: the pointer is null
}

__attribute__((noinline)) int crash_in_native_library(int depth) {
  volatile int* pointer = nullptr;
  if (depth > 0) {
    return crash_in_native_library(depth - 1) + 1;
  }
  return read_through(pointer) + depth;
}

} // namespace crashlab

extern "C" JNIEXPORT void JNICALL Java_dev_argus_example_crashlab_CrashLabNative_nativeCrash(JNIEnv*, jclass) {
  crashlab::crash_in_native_library(0);
}
