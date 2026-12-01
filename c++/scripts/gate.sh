#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SVCC_ROOT="$(cd "${ROOT}/.." && pwd)"
SVLANG_SDK="${SVLANG_SDK_DIR:-${SVLANG_CPP_DIR:-$(cd "${SVCC_ROOT}/../svlang/sdk" && pwd)}}"

echo "==> [1/4] Installing svlang/sdk to staging prefix for strict find_package(svlang 0.6 CONFIG)"
PREFIX="${ROOT}/build/_svlang_prefix"
rm -rf "${PREFIX}"
cmake --preset release -S "${SVLANG_SDK}" -B "${SVLANG_SDK}/build/release" >/dev/null
cmake --build "${SVLANG_SDK}/build/release" -j >/dev/null
cmake --install "${SVLANG_SDK}/build/release" --prefix "${PREFIX}" >/dev/null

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

echo "==> [4/4] Running svcc-cpp rtl-prove across ALL 24 testdata/rtl corpus designs + sv2uvm checks"
SVCC_BIN="${ROOT}/build/installed-release/apps/svcc_cpp/svcc-cpp"
PROVED=0
TOTAL=0
for f in "${SVCC_ROOT}"/testdata/rtl/*.sv; do
  TOTAL=$((TOTAL + 1))
  "${SVCC_BIN}" rtl-prove "${f}"
  PROVED=$((PROVED + 1))
done
for u in apb_timer_item.sv axi4_burst_env.sv uart_ral_sva.sv; do
  "${SVCC_BIN}" sv2uvm "${SVCC_ROOT}/testdata/sv/${u}" >/dev/null
  echo "  sv2uvm ${u}: OK"
done
echo "svcc/c++ gate: ALL 4 CHECKS PASSED (${PROVED}/${TOTAL} corpus designs formally proved by Z3 + 3/3 UVM/CRAVE/FC4SC)"
