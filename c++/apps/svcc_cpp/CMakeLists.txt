add_executable(svcc-cpp
  main.cpp
)

target_link_libraries(svcc-cpp
  PRIVATE
    svcc::sc
    svcc::equiv
    sv::ir_rtl
    sv::sema
    sv::syntax
    sv::query
    sv::base
)

svcc_apply_strict_cxx(svcc-cpp)
