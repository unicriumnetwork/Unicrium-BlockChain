# Rust: crates/stateless (block re-execution) built as a static library for xtensa-esp32s3 (see esp32/README.md)
idf_component_register(INCLUDE_DIRS "include" REQUIRES heap)
add_prebuilt_library(ucs "${CMAKE_CURRENT_SOURCE_DIR}/libucs.a" REQUIRES heap)
target_link_libraries(${COMPONENT_LIB} INTERFACE ucs)
