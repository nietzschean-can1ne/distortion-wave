# Wraps the already-built distortion_wave.clap as an AUv2 (.component) with free-audio/clap-wrapper.
# The CLAP is copied *into* the component (Contents/PlugIns/Distortion Wave.clap), so users do not
# install a separate .clap. macOS only; driven by .github/workflows/release.yml.
#
#   cmake -S packaging/macos-au -B build-au -G Ninja -DDW_CLAP_BUNDLE=$PWD/target/bundled/distortion_wave.clap
cmake_minimum_required(VERSION 3.21)
project(distortion_wave_auv2 VERSION 0.1.0 LANGUAGES C CXX OBJC OBJCXX)
set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

set(DW_CLAP_BUNDLE "" CACHE PATH "Built distortion_wave.clap bundle to embed")
if(NOT IS_DIRECTORY "${DW_CLAP_BUNDLE}")
  message(FATAL_ERROR "DW_CLAP_BUNDLE must point at the built .clap bundle directory (got '${DW_CLAP_BUNDLE}')")
endif()

# Every source dependency is pinned to a full commit SHA (no tags or branches). clap-wrapper's own
# CPM download (CLAP_WRAPPER_DOWNLOAD_DEPENDENCIES) is left off because it fetches by mutable tag.
# SOURCE_SUBDIR points at a directory with no CMakeLists.txt so these are downloaded, not added.
include(FetchContent)
FetchContent_Declare(clap_sdk
  GIT_REPOSITORY https://github.com/free-audio/clap.git
  GIT_TAG 195b42a004144fab0b3cf95e9c067187d15365b7 # 1.2.10
  SOURCE_SUBDIR none
)
FetchContent_Declare(audiounit_sdk
  GIT_REPOSITORY https://github.com/apple/AudioUnitSDK.git
  GIT_TAG 53a9a2008aae7fb1b0a9f093dd523b9b12f6c0d9 # AudioUnitSDK-1.1.0
  SOURCE_SUBDIR none
)
FetchContent_Declare(clap_wrapper
  GIT_REPOSITORY https://github.com/free-audio/clap-wrapper.git
  GIT_TAG c3a2531a5e66572b4246fc64271e2103d0de37bb # v0.18.0
)
FetchContent_MakeAvailable(clap_sdk audiounit_sdk)
set(CLAP_SDK_ROOT "${clap_sdk_SOURCE_DIR}" CACHE PATH "" FORCE)
set(AUDIOUNIT_SDK_ROOT "${audiounit_sdk_SOURCE_DIR}" CACHE PATH "" FORCE)
FetchContent_MakeAvailable(clap_wrapper)
# AU identity. Type aufx = effect. Manufacturer must contain an uppercase letter (Apple rule).
set(DW_AU_TYPE "aufx")
set(DW_AU_SUBTYPE "DsWv")
set(DW_AU_MANUFACTURER "Dwav")

add_library(distortion_wave_as_auv2 MODULE)
target_add_auv2_wrapper(
  TARGET distortion_wave_as_auv2
  OUTPUT_NAME "Distortion Wave"
  BUNDLE_IDENTIFIER "io.github.nietzschean-can1ne.distortion-wave"
  BUNDLE_VERSION "${PROJECT_VERSION}"
  INSTRUMENT_TYPE "${DW_AU_TYPE}"
  SUBTYPE_CODE "${DW_AU_SUBTYPE}"
  MANUFACTURER_CODE "${DW_AU_MANUFACTURER}"
  MANUFACTURER_NAME "Distortion Wave"
  MACOS_EMBEDDED_CLAP_LOCATION "${DW_CLAP_BUNDLE}"
)
set_target_properties(distortion_wave_as_auv2 PROPERTIES LIBRARY_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/out")
