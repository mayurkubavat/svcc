#!/usr/bin/env bash
# Live Accellera SystemC 3.0.3 + UVM-SystemC 1.0 + CRAVE + FC4SC (+ Verilator) gate.
# Compiles and executes svcc-emitted SystemC/UVM/CRAVE/FC4SC C++ directly against live
# Accellera headers and libraries (not stub shims).
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

ACCELLERA_ROOT="${ACCELLERA_ROOT:-$HOME/.local/opt/accellera}"
export ACCELLERA_ROOT

for sub in systemc uvm-systemc crave fc4sc; do
  if [[ ! -d "$ACCELLERA_ROOT/$sub/include" ]]; then
    echo "FATAL: live Accellera install missing: $ACCELLERA_ROOT/$sub/include" >&2
    exit 1
  fi
done

echo "==> Live Accellera UVM-SystemC / CRAVE / FC4SC / TLM-2.0 / UPF runtime execution gate"
cargo test -j 4 -p svcc --test accellera_live
echo "accellera_uvm_gate: ALL LIVE ACCELLERA TESTS PASSED."
