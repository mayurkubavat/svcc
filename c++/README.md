# `svcc/c++` — Pure-C++23 Side-by-Side Consumer of `svlang/c++`

`svcc/c++` is the C++23 (`-std=c++23 -fno-exceptions -fno-rtti`) side-by-side implementation of `svcc` built directly over **`find_package(svlang 0.6 CONFIG REQUIRED)`** (`sv::base`, `sv::syntax`, `sv::sema`, `sv::ir_rtl`) and the pure-C Z3 API (`z3.h`).

## Libraries & CLI
- `svcc::sc` (`libs/svcc_sc/`): `EmitSystemC` (`sv::ir_rtl::Netlist` -> IEEE 1666-2023 `SC_MODULE`), `ParseSystemCModule` (SystemC `SC_MODULE` -> `sv::ir_rtl::Netlist`), and `EmitSystemVerilog` (reverse SV emission).
- `svcc::equiv` (`libs/svcc_equiv/`): Zero-exception pure-C `z3.h` RAII bit-vector equivalence prover (`ProveNetlistEquiv`: `QF_ABV` BMC + 1-step induction + concrete counterexample extraction).
- `svcc-cpp` (`apps/svcc_cpp/`): `sv2sc`, `sc2sv`, `rtl-prove`, and `equiv` CLI.

## Build & Verify
```bash
./c++/scripts/gate.sh
```
