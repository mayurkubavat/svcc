add_library(svcc_sc STATIC
  src/systemc.cpp
  src/uvm_emit.cpp
)
add_library(svcc::sc ALIAS svcc_sc)

target_include_directories(svcc_sc
  PUBLIC
    "${CMAKE_CURRENT_SOURCE_DIR}/include"
)

target_link_libraries(svcc_sc
  PUBLIC
    sv::ir_rtl
    sv::syntax
    sv::base
)

svcc_apply_strict_cxx(svcc_sc)
