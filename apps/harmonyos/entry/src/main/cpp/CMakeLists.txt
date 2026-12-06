cmake_minimum_required(VERSION 3.16)
project(astmora_ohos LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

set(RUST_BRIDGE_LIB "${CMAKE_CURRENT_SOURCE_DIR}/prebuilt/arm64-v8a/libastmora_mobile_bridge.a")
if(NOT EXISTS "${RUST_BRIDGE_LIB}")
    message(FATAL_ERROR "Missing Rust staticlib: ${RUST_BRIDGE_LIB}. Run scripts/build-harmonyos.sh first.")
endif()

add_library(astmora_ohos SHARED
    astmora_napi.cpp
    video_decoder.cpp
    audio_player.cpp
)

target_include_directories(astmora_ohos PRIVATE
    ${CMAKE_CURRENT_SOURCE_DIR}
    ${CMAKE_CURRENT_SOURCE_DIR}/../../../../../../crates/mobile-bridge/include
)

target_compile_options(astmora_ohos PRIVATE
    -O2
    -Wno-unused-parameter
)

target_link_options(astmora_ohos PRIVATE
    -Wl,--gc-sections
)

target_link_libraries(astmora_ohos PUBLIC
    ${RUST_BRIDGE_LIB}
    libace_napi.z.so
    libace_ndk.z.so
    libnative_window.so
    libnative_media_vdec.so
    libnative_media_codecbase.so
    libnative_media_core.so
    libohaudio.so
    libhilog_ndk.z.so
    libtime_service_ndk.so
    dl
    m
)
