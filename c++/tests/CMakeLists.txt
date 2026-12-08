add_executable(svcc_cpp_test
  test_svcc.cpp
)

target_link_libraries(svcc_cpp_test
  PRIVATE
    svcc::sc
    svcc::equiv
    sv::ir_rtl
    sv::sema
    sv::syntax
    sv::query
    sv::base
)

svcc_apply_strict_cxx(svcc_cpp_test)

add_test(NAME svcc_cpp_test COMMAND svcc_cpp_test)
