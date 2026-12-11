#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SVCC_ROOT="$(cd "${ROOT}/.." && pwd)"
SVLANG_SDK="${SVLANG_SDK_DIR:-${SVLANG_CPP_DIR:-$(cd "${SVCC_ROOT}/../svlang/sdk" && pwd)}}"

echo "==> [1/4] Installing svlang/sdk to staging prefix for strict find_package(svlang 0.6 CONFIG)"
PREFIX="${ROOT}/build/_svlang_prefix"
rm -rf "${PREFIX}"
cmake --preset release -S "${SVLANG_SDK}" -B "${SVLANG_SDK}/build/release" >/dev/null
cmake --build "${SVLANG_SDK}/build/release" -j "${CMAKE_BUILD_PARALLEL_LEVEL:-4}" >/dev/null
cmake --install "${SVLANG_SDK}/build/release" --prefix "${PREFIX}" >/dev/null

echo "==> [2/4] Building & testing svcc/c++ in strict installed-svlang Release mode"
cmake -G Ninja -S "${ROOT}" -B "${ROOT}/build/installed-release" \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_PREFIX_PATH="${PREFIX}" \
  -DSVCC_REQUIRE_INSTALLED_SVLANG=ON \
  -DSVCC_ENABLE_WARNINGS_AS_ERRORS=ON
cmake --build "${ROOT}/build/installed-release" -j "${CMAKE_BUILD_PARALLEL_LEVEL:-4}"
ctest --test-dir "${ROOT}/build/installed-release" --output-on-failure

echo "==> [3/4] Building & testing svcc/c++ ASan + UBSan preset"
(cd "${ROOT}" && cmake --preset asan-ubsan && cmake --build --preset asan-ubsan -j "${CMAKE_BUILD_PARALLEL_LEVEL:-4}" && ctest --preset asan-ubsan --output-on-failure)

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

echo "==> [4b] CLI smoke: svcc-cpp filelist (-f/-C/+incdir+/+define+/-I/-D/-top/-timescale/-G/\$VAR/-vcs-compat)"
SMOKE_DIR="$(mktemp -d)"
trap 'rm -rf "${SMOKE_DIR}"' EXIT
mkdir -p "${SMOKE_DIR}/sub/rtl" "${SMOKE_DIR}/sub/inc" "${SMOKE_DIR}/extra_inc"
printf '`define ADD_VAL 8\x27d2\n' > "${SMOKE_DIR}/sub/inc/defs.svh"
printf '`define UVM_TAG 1\n' > "${SMOKE_DIR}/extra_inc/uvm_defs.svh"
cat > "${SMOKE_DIR}/sub/rtl/leaf.sv" <<'EOF'
`include "defs.svh"
module leaf #(parameter int K = 1) (input logic [7:0] a, output logic [7:0] y);
  assign y = a + `ADD_VAL + K[7:0];
endmodule
EOF
cat > "${SMOKE_DIR}/sub/rtl/top.sv" <<'EOF'
module top #(parameter int P = 1) (input logic [7:0] a, output logic [7:0] y, output logic eq_w);
  leaf #(.K(P)) u_leaf (.a(a), .y(y));
  assign eq_w = (a =?= 8'd0);
endmodule
EOF
cat > "${SMOKE_DIR}/sub/top.f" <<'EOF'
-timescale 1ns/1ps
+incdir+inc
+define+FROM_FL=1
-C rtl
leaf.sv
top.sv
EOF
cat > "${SMOKE_DIR}/uvm_smoke.sv" <<'EOF'
`include "uvm_defs.svh"
class smoke_item extends uvm_sequence_item;
  rand bit [7:0] addr;
  constraint c_a { addr != 8'h0; }
endclass
EOF
export SVCC_SMOKE_INC="${SMOKE_DIR}/extra_inc"
"${SVCC_BIN}" sv2sc -F "${SMOKE_DIR}/sub/top.f" -G P=3 -top top -vcs-compat -o "${SMOKE_DIR}/out.hpp"
grep -q "SC_MODULE(top)" "${SMOKE_DIR}/out.hpp"
grep -q "svcc:src" "${SMOKE_DIR}/out.hpp"
"${SVCC_BIN}" rtl-prove -F "${SMOKE_DIR}/sub/top.f" -G P=3 -top top -vcs-compat
"${SVCC_BIN}" sv2uvm -I '$SVCC_SMOKE_INC' -D EXTRA_DEF=1 "${SMOKE_DIR}/uvm_smoke.sv" >/dev/null
echo "  CLI filelist + -vcs-compat smoke: OK"

echo "svcc/c++ gate: ALL 4 CHECKS PASSED (${PROVED}/${TOTAL} corpus designs formally proved by Z3 + 3/3 UVM/CRAVE/FC4SC)"
