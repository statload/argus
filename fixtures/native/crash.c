// Native symbolication fixture. Built by build.sh; expectations come from Apple's `atos`.
#include <stdio.h>

static inline __attribute__((always_inline)) int read_through(volatile int *p) {
  return *p; // inlined into argus_fixture_crash
}

__attribute__((noinline)) int argus_fixture_crash(volatile int *p) {
  int v = read_through(p);
  return v + 1;
}

__attribute__((noinline)) int argus_fixture_caller(volatile int *p) {
  int r = argus_fixture_crash(p);
  printf("%d\n", r);
  return r;
}

int main(int argc, char **argv) {
  volatile int x = argc;
  return argus_fixture_caller(&x) > 100;
}
