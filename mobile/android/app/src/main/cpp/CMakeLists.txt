cmake_minimum_required(VERSION 3.22.1)
project(rdesk_jni C)

set(RDESK_FFI_INCLUDE "${CMAKE_CURRENT_SOURCE_DIR}/../../../../../../crates/rdesk-mobile-ffi/include")
set(RDESK_JNILIBS "${CMAKE_CURRENT_SOURCE_DIR}/../jniLibs/${ANDROID_ABI}")

add_library(rdesk_mobile_ffi SHARED IMPORTED)
set_target_properties(rdesk_mobile_ffi PROPERTIES
    IMPORTED_LOCATION "${RDESK_JNILIBS}/librdesk_mobile_ffi.so"
)

add_library(rdesk_jni SHARED rdesk_jni.c)
target_include_directories(rdesk_jni PRIVATE "${RDESK_FFI_INCLUDE}")
target_link_libraries(rdesk_jni rdesk_mobile_ffi log)
