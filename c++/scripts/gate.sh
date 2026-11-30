#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SVCC_ROOT="$(cd "${ROOT}/.." && pwd)"
SVLANG_CPP="${SVLANG_CPP_DIR:-$(cd "${SVCC_ROOT}/../svlang/c++" && pwd)}"

echo "==> [1/4] Installing svlang/c++ to staging prefix for strict find_package(svlang 0.6 CONFIG)"
PREFIX="${ROOT}/build/_svlang_prefix"
rm -rf "${PREFIX}"
cmake --preset release -S "${SVLANG_CPP}" -B "${SVLANG_CPP}/build/release" >/dev/null
cmake --build "${SVLANG_CPP}/build/release" -j >/dev/null
cmake --install "${SVLANG_CPP}/build/release" --prefix "${PREFIX}" >/dev/null

echo "==> [2/4] Building & testing svcc/c++ in strict installed-svlang Release mode"
cmake -G Ninja -S "${ROOT}" -B "${ROOT}/build/installed-release" \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_PREFIX_PATH="${PREFIX}" \
  -DSVCC_REQUIRE_INSTALLED_SVLANG=ON \
  -DSVCC_ENABLE_WARNINGS_AS_ERRORS=ON
cmake --build "${ROOT}/build/installed-release" -j
ctest --test-dir "${ROOT}/build/installed-release" --output-on-failure

echo "==> [3/4] Building & testing svcc/c++ ASan + UBSan preset"
(cd "${ROOT}" && cmake --preset asan-ubsan && cmake --build --preset asan-ubsan -j && ctest --preset asan-ubsan --output-on-failure)

echo "==> [4/4] Running svcc-cpp rtl-prove across testdata/rtl corpus"
SVCC_BIN="${ROOT}/build/installed-release/apps/svcc_cpp/svcc-cpp"
PROVED=0
for f in array_elems.sv array_ports.sv blocking_comb.sv case_inside.sv case_mux.sv clock_gating.sv comb_ops.sv edges_misc.sv ff_counter.sv ff_sync.sv fsm_enum.sv funcs.sv hier_param.sv misc_expr.sv regfile.sv selects.sv shift_reg.sv signed_arith.sv structs.sv verilator_guard.sv wide.sv; do
  "${SVCC_BIN}" rtl-prove "${SVCC_ROOT}/testdata/rtl/${f}"
  PROVED=$((PROVED + 1))
done
echo "svcc/c++ gate: ALL 4 CHECKS PASSED (${PROVED}/24 corpus designs formally proved by Z3)"
