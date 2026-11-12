cmake_minimum_required(VERSION 3.22.1)
project(crashlab CXX)
add_library(crashlab SHARED crashlab.cpp)
# Keep frames recognisable in the release build: no inlining of the two test functions' callers.
target_compile_options(crashlab PRIVATE -g -O1 -fno-omit-frame-pointer)
target_link_options(crashlab PRIVATE -Wl,--build-id=sha1 -Wl,-z,max-page-size=16384)
