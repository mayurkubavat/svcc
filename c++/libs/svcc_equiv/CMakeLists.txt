add_library(svcc_equiv STATIC
  src/z3_equiv.cpp
)
add_library(svcc::equiv ALIAS svcc_equiv)

target_include_directories(svcc_equiv
  PUBLIC
    "${CMAKE_CURRENT_SOURCE_DIR}/include"
)

target_link_libraries(svcc_equiv
  PUBLIC
    sv::ir_rtl
    sv::base
  PRIVATE
    z3::c
)

svcc_apply_strict_cxx(svcc_equiv)
