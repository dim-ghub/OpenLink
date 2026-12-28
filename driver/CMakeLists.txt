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

add_executable(exit_watch_test tests/exit_watch_test.cpp)
target_include_directories(exit_watch_test PRIVATE src)

find_package(Threads REQUIRED)
set(OPENLINK_SOCKET_LIBS Threads::Threads)

add_executable(target_test tests/target_test.cpp src/link/link_client.cpp)
target_include_directories(target_test PRIVATE src)
target_link_libraries(target_test PRIVATE ${OPENLINK_SOCKET_LIBS})

add_executable(chaperone_test tests/chaperone_test.cpp)
target_include_directories(chaperone_test PRIVATE src)

add_executable(input_profile_test tests/input_profile_test.cpp)
target_include_directories(input_profile_test PRIVATE src)

enable_testing()
add_test(NAME codec_test COMMAND codec_test)
add_test(NAME pose_math_test COMMAND pose_math_test)
add_test(NAME target_test COMMAND target_test)
add_test(NAME rate_control_test COMMAND rate_control_test)
add_test(NAME exit_watch_test COMMAND exit_watch_test)
add_test(NAME chaperone_test COMMAND chaperone_test)
add_test(NAME input_profile_test COMMAND input_profile_test)

# Run by crates/openlink-server/tests/cpp_interop.rs against the real Rust listener (not a ctest:
# it needs that server side).
add_executable(interop_client tests/interop_client.cpp src/link/link_client.cpp)
target_include_directories(interop_client PRIVATE src)
target_link_libraries(interop_client PRIVATE ${OPENLINK_SOCKET_LIBS})

find_package(Vulkan REQUIRED)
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
install(DIRECTORY manifest/ DESTINATION openlink)
