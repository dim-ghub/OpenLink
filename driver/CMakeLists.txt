cmake_minimum_required(VERSION 3.20)
project(openlink_driver LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

# The pure codec and pose math are tested without SteamVR.
add_executable(codec_test tests/codec_test.cpp)
target_include_directories(codec_test PRIVATE src)

add_executable(pose_math_test tests/pose_math_test.cpp)
target_include_directories(pose_math_test PRIVATE src)
target_include_directories(pose_math_test SYSTEM PRIVATE include)

add_executable(rate_control_test tests/rate_control_test.cpp)
target_include_directories(rate_control_test PRIVATE src)

# Winsock on Windows; a thread library everywhere (std::thread in the link client).
find_package(Threads REQUIRED)
if(WIN32)
  set(OPENLINK_SOCKET_LIBS ws2_32)
else()
  set(OPENLINK_SOCKET_LIBS Threads::Threads)
endif()

add_executable(target_test tests/target_test.cpp src/link/link_client.cpp)
target_include_directories(target_test PRIVATE src)
target_link_libraries(target_test PRIVATE ${OPENLINK_SOCKET_LIBS})

enable_testing()
add_test(NAME codec_test COMMAND codec_test)
add_test(NAME pose_math_test COMMAND pose_math_test)
add_test(NAME target_test COMMAND target_test)
add_test(NAME rate_control_test COMMAND rate_control_test)

# Run by crates/openlink-server/tests/cpp_interop.rs against the real Rust listener (not a ctest:
# it needs that server side).
add_executable(interop_client tests/interop_client.cpp src/link/link_client.cpp)
target_include_directories(interop_client PRIVATE src)
target_link_libraries(interop_client PRIVATE ${OPENLINK_SOCKET_LIBS})

if(NOT WIN32)
  # Linux display probe (driver/linux_probe): a throwaway SteamVR driver for finding out how SteamVR
  # on Linux hands a driver its frames. `cmake --install` lays it out as <prefix>/openlink_probe.
  find_package(Vulkan REQUIRED)
  add_library(driver_openlink_probe SHARED linux_probe/probe_driver.cpp src/linux/dmabuf_images.cpp)
  target_include_directories(driver_openlink_probe PRIVATE src)
  target_include_directories(driver_openlink_probe SYSTEM PRIVATE include)
  target_link_libraries(driver_openlink_probe PRIVATE Vulkan::Vulkan)
  set_target_properties(driver_openlink_probe PROPERTIES PREFIX "" CXX_VISIBILITY_PRESET hidden)
  # Needs a GPU, so not a ctest: allocates and reads back a DMA-BUF image like the driver does.
  add_executable(dmabuf_images_probe tests/dmabuf_images_probe.cpp src/linux/dmabuf_images.cpp)
  target_include_directories(dmabuf_images_probe PRIVATE src)
  target_link_libraries(dmabuf_images_probe PRIVATE Vulkan::Vulkan)
  # HEVC headers for the VA-API encoder (pure), and the encoder itself, probed on a GPU by hand.
  add_executable(hevc_headers_test tests/hevc_headers_test.cpp src/linux/hevc_headers.cpp)
  target_include_directories(hevc_headers_test PRIVATE src)
  add_test(NAME hevc_headers_test COMMAND hevc_headers_test)
  find_package(PkgConfig REQUIRED)
  pkg_check_modules(LIBVA REQUIRED IMPORTED_TARGET libva libva-drm)
  add_executable(vaapi_encoder_probe tests/vaapi_encoder_probe.cpp src/linux/vaapi_encoder.cpp
                 src/linux/hevc_headers.cpp src/linux/dmabuf_images.cpp)
  target_include_directories(vaapi_encoder_probe PRIVATE src)
  target_link_libraries(vaapi_encoder_probe PRIVATE Vulkan::Vulkan PkgConfig::LIBVA)
  # The driver itself on Linux: SteamVR loads driver_openlink.so from <package>/bin/linux64. Direct
  # mode with DMA-BUF images and VA-API encoding (docs/linux-driver.md). libva is found inside
  # Steam's runtime container through its graphics-driver overrides.
  add_library(driver_openlink SHARED
    src/driver.cpp
    src/link/link_client.cpp
    src/linux/direct_display.cpp
    src/linux/dmabuf_images.cpp
    src/linux/vaapi_encoder.cpp
    src/linux/hevc_headers.cpp)
  target_include_directories(driver_openlink PRIVATE src)
  target_include_directories(driver_openlink SYSTEM PRIVATE include)
  target_link_libraries(driver_openlink PRIVATE Vulkan::Vulkan PkgConfig::LIBVA Threads::Threads)
  set_target_properties(driver_openlink PROPERTIES PREFIX "" CXX_VISIBILITY_PRESET hidden)
  target_link_options(driver_openlink PRIVATE -Wl,--no-undefined)
  install(TARGETS driver_openlink LIBRARY DESTINATION openlink/bin/linux64)
  # The manifest without the display redirect: Linux uses direct mode on the headset device.
  install(DIRECTORY manifest/ DESTINATION openlink PATTERN driver.vrdrivermanifest EXCLUDE)
  install(FILES linux_manifest/driver.vrdrivermanifest DESTINATION openlink)
  install(TARGETS driver_openlink_probe LIBRARY DESTINATION openlink_probe/bin/linux64)
  install(DIRECTORY linux_probe/manifest/ DESTINATION openlink_probe)
endif()

if(WIN32)

# The performance panel, drawn by a small overlay application the driver starts. The import
# library for SteamVR's openvr_api.dll is generated from a list of its exports, so no binary is
# kept in the repository; the DLL itself is found in SteamVR's folder at run time.
add_library(overlay_render STATIC overlay/overlay_render.cpp)
target_include_directories(overlay_render PUBLIC src overlay)
target_link_libraries(overlay_render PUBLIC gdi32 user32)
add_executable(overlay_render_test tests/overlay_render_test.cpp)
target_link_libraries(overlay_render_test PRIVATE overlay_render)
add_test(NAME overlay_render_test COMMAND overlay_render_test)

add_custom_command(OUTPUT ${CMAKE_CURRENT_BINARY_DIR}/openvr_api.lib
  COMMAND ${CMAKE_AR} /nologo /def:${CMAKE_CURRENT_SOURCE_DIR}/overlay/openvr_api.def /machine:x64
          /out:${CMAKE_CURRENT_BINARY_DIR}/openvr_api.lib
  DEPENDS overlay/openvr_api.def VERBATIM)
add_custom_target(openvr_api_lib DEPENDS ${CMAKE_CURRENT_BINARY_DIR}/openvr_api.lib)
add_executable(openlink_overlay WIN32 overlay/overlay_main.cpp)
add_dependencies(openlink_overlay openvr_api_lib)
target_include_directories(openlink_overlay SYSTEM PRIVATE include)
target_link_libraries(openlink_overlay PRIVATE overlay_render ${CMAKE_CURRENT_BINARY_DIR}/openvr_api.lib delayimp)
target_link_options(openlink_overlay PRIVATE /DELAYLOAD:openvr_api.dll)

# The driver itself: SteamVR loads driver_openlink.dll from <package>/bin/win64.
add_library(driver_openlink SHARED
  src/driver.cpp
  src/link/link_client.cpp
  src/video/virtual_display.cpp
  src/video/frame_encoder.cpp
  src/video/mf_encoder.cpp)
target_include_directories(driver_openlink PRIVATE src)
target_include_directories(driver_openlink SYSTEM PRIVATE include)
target_link_libraries(driver_openlink PRIVATE ws2_32 d3d11 dxgi mfplat mf mfuuid strmiids ole32 oleaut32)
if(MSVC)
  target_compile_options(driver_openlink PRIVATE /W4 /permissive-)
endif()
set_target_properties(driver_openlink PROPERTIES PREFIX "")

# `cmake --install build --config Release --prefix <dir>` lays out a package SteamVR can load
# with `vrpathreg adddriver <dir>/openlink`.
install(TARGETS driver_openlink openlink_overlay RUNTIME DESTINATION openlink/bin/win64)
install(DIRECTORY manifest/ DESTINATION openlink)

# Needs a GPU with a hardware HEVC encoder, so it is not a ctest. Writes an Annex B file.
add_executable(encoder_probe tests/encoder_probe.cpp src/video/frame_encoder.cpp src/video/mf_encoder.cpp)
target_include_directories(encoder_probe PRIVATE src)
target_link_libraries(encoder_probe PRIVATE d3d11 dxgi mfplat mf mfuuid strmiids ole32 oleaut32)
endif()  # WIN32
