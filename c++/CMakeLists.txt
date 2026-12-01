cmake_minimum_required(VERSION 3.25)

project(svcc_cpp
  VERSION 0.1.3
  DESCRIPTION "svcc C++23 bidirectional SystemVerilog <-> SystemC compiler & Z3 equivalence prover over svlang/c++"
  LANGUAGES CXX
)

set(CMAKE_CXX_STANDARD 23)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

option(SVCC_BUILD_TESTS "Build svcc/c++ unit and corpus tests" ON)
option(SVCC_ENABLE_WARNINGS_AS_ERRORS "Treat compiler warnings as errors" ON)
option(SVCC_ENABLE_ASAN_UBSAN "Enable AddressSanitizer + UndefinedBehaviorSanitizer" OFF)
option(SVCC_REQUIRE_INSTALLED_SVLANG "Require installed find_package(svlang 0.6 CONFIG)" OFF)

function(svcc_apply_strict_cxx target)
  target_compile_features(${target} PUBLIC cxx_std_23)
  target_compile_options(${target} PRIVATE
    -fno-exceptions
    -fno-rtti
    -Wall
    -Wextra
    -Wpedantic
    -Wshadow
    -Wconversion
    -Wsign-conversion
    -Wnull-dereference
    -Wimplicit-fallthrough
    -Wnon-virtual-dtor
    -Woverloaded-virtual
    -Wno-missing-designated-field-initializers
  )
  if(SVCC_ENABLE_WARNINGS_AS_ERRORS)
    target_compile_options(${target} PRIVATE -Werror)
  endif()
  if(SVCC_ENABLE_ASAN_UBSAN)
    target_compile_options(${target} PRIVATE -fsanitize=address,undefined -fno-omit-frame-pointer)
    target_link_options(${target} PRIVATE -fsanitize=address,undefined)
  endif()
endfunction()

# -----------------------------------------------------------------------------
# Resolve svlang C++23 spine (`sv::base`, `sv::syntax`, `sv::sema`, `sv::ir_rtl`)
# -----------------------------------------------------------------------------
if(SVCC_REQUIRE_INSTALLED_SVLANG)
  find_package(svlang 0.6 CONFIG REQUIRED)
else()
  find_package(svlang 0.6 CONFIG QUIET)
  if(NOT TARGET sv::ir_rtl)
    set(_svlang_sibling_sdk "${CMAKE_CURRENT_SOURCE_DIR}/../../svlang/sdk")
    set(_svlang_sibling_cpp "${CMAKE_CURRENT_SOURCE_DIR}/../../svlang/c++")
    if(DEFINED ENV{SVLANG_SDK_DIR} AND EXISTS "$ENV{SVLANG_SDK_DIR}/CMakeLists.txt")
      set(_svlang_src "$ENV{SVLANG_SDK_DIR}")
    elseif(DEFINED ENV{SVLANG_CPP_DIR} AND EXISTS "$ENV{SVLANG_CPP_DIR}/CMakeLists.txt")
      set(_svlang_src "$ENV{SVLANG_CPP_DIR}")
    elseif(EXISTS "${_svlang_sibling_sdk}/CMakeLists.txt")
      set(_svlang_src "${_svlang_sibling_sdk}")
    elseif(EXISTS "${_svlang_sibling_cpp}/CMakeLists.txt")
      set(_svlang_src "${_svlang_sibling_cpp}")
    else()
      message(FATAL_ERROR "svcc/c++: Could not find installed svlang 0.6 CONFIG or sibling ../../svlang/sdk. Install svlang/sdk or set CMAKE_PREFIX_PATH / SVLANG_SDK_DIR.")
    endif()
    message(STATUS "svcc/c++: Using sibling svlang/sdk at ${_svlang_src}")
    set(SVLANG_BUILD_TESTS OFF CACHE BOOL "" FORCE)
    set(SVLANG_INSTALL OFF CACHE BOOL "" FORCE)
    set(SVLANG_VERIFY_INTERFACE_HEADER_SETS OFF CACHE BOOL "" FORCE)
    add_subdirectory("${_svlang_src}" "${CMAKE_BINARY_DIR}/_deps/svlang-build" EXCLUDE_FROM_ALL)
  endif()
endif()

# -----------------------------------------------------------------------------
# Resolve pure-C Z3 (`z3.h` + `libz3`) — never uses C++ z3++.h (exceptions/RTTI)
# -----------------------------------------------------------------------------
find_path(Z3_INCLUDE_DIR
  NAMES z3.h
  PATHS
    /opt/homebrew/opt/z3/include
    /opt/homebrew/include
    /usr/local/include
    /usr/include
  NO_DEFAULT_PATH
)
if(NOT Z3_INCLUDE_DIR)
  find_path(Z3_INCLUDE_DIR NAMES z3.h)
endif()
find_library(Z3_LIBRARY
  NAMES z3 libz3
  PATHS
    /opt/homebrew/opt/z3/lib
    /opt/homebrew/lib
    /usr/local/lib
    /usr/lib
  NO_DEFAULT_PATH
)
if(NOT Z3_LIBRARY)
  find_library(Z3_LIBRARY NAMES z3 libz3)
endif()
if(NOT Z3_INCLUDE_DIR OR NOT Z3_LIBRARY)
  message(FATAL_ERROR "svcc/c++: Pure-C Z3 (z3.h + libz3) not found. Install z3 (`brew install z3` or `apt install libz3-dev`).")
endif()
get_filename_component(_z3_lib_dir "${Z3_LIBRARY}" DIRECTORY)
list(APPEND CMAKE_BUILD_RPATH "${_z3_lib_dir}")
add_library(z3::c INTERFACE IMPORTED)
target_include_directories(z3::c SYSTEM INTERFACE "${Z3_INCLUDE_DIR}")
target_link_libraries(z3::c INTERFACE "${Z3_LIBRARY}")
target_link_options(z3::c INTERFACE "-Wl,-rpath,${_z3_lib_dir}")
message(STATUS "svcc/c++: Found Z3 C API at ${Z3_INCLUDE_DIR} (${Z3_LIBRARY})")

add_subdirectory(libs/svcc_sc)
add_subdirectory(libs/svcc_equiv)
add_subdirectory(apps/svcc_cpp)

if(SVCC_BUILD_TESTS)
  enable_testing()
  add_subdirectory(tests)
endif()
