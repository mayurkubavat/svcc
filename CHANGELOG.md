# Changelog

## 0.3.0 (2026-12-12)

- Upgraded pinned `svlang` / `svlang-model` / `svlang-lint` dependencies to `0.10.0`.
- Added table-driven IEEE 1364 / IEEE 1800-2005..2023 `EditionPolicy`, `LrmEdition`, `LrmFeature`, additive Cargo compile-time retirement features (`edition-1364`..`edition-2017`), `CompileOptions::edition_policy`, and the `sv_editions` conformance test suite.

## 0.2.0 (2026-12-11)

- Upgraded to `svlang`, `svlang-model`, and `svlang-lint` `0.9.0` from crates.io.
- **50/50 Formal RTL Equivalence (`scripts/rtl_prove.sh`):** All 50/50 corpus proof runs (0 not covered, 0 bounded only, 0 failed) now prove inductively via Z3, including `clock_gating.sv`, `edges_misc.sv`, `array_ports.sv`, `array_elems.sv`, and `clock_vector.sv`, plus dual-rail 4-state `sc_lv` Z3 equivalence (`svcc-equiv::four_state`) and `Ast::RepeatIife` wide-replication lifting.
- **Live Accellera SystemC 3.0 / UVM-SystemC / CRAVE / FC4SC / TLM-2.0 Runtime (`scripts/accellera_uvm_gate.sh`):** Fixed 18 real codegen, semantic, and runtime bugs across `svcc-emit-sc`, `svcc-front-sv`, `svcc-emit-sv`, `svcc-equiv`, and `svcc-front-sc` (live CRAVE constraints & `make_distribution`, `crave2uvm` `bind_field`, `uvm_sequence_item` copy/assignment metadata, factory type/instance overrides, `uvm_config_db`, TLM-2.0 LT `b_transport` / AT 4-phase / DMI invalidation under UPF power gating, UPF DPI/CRAVE/RAL bridges, and strict `DiagnosticStage::Semantic` propagation).
- **100% IEEE 1800-2023 Conformance Suite (`tests/sv_conformance.rs`):** Added 18 positive and negative conformance tests covering §5.9 triple quotes, §6.7.1 2-state nets, §6.21 persistent `static` locals (Z3 inductive + Verilator cosim) and implicit-static init rejection, §7.2.2 unpacked struct defaults, §7.8 dynamic/queue/associative arrays, §8.25 parameterized class mixins, §8.26 `interface class` / `implements`, §11.4.14 streaming pack/unpack, §12.7.3 multidimensional `foreach`, §14.12 duplicate `default clocking`, §34 `` `pragma protect ``, and §35 DPI-C import/export.

## 0.1.3 (2026-11-26)

- One SystemC process per target of a continuous-assignment list. `assign y = t, t = ~a;`
  became one method that ran the assignments in written order, so `y` took the old value
  of `t` (wrong SystemC), and rtl-prove passed it because it reads the RTL through the same
  lowering. Found by co-simulating svcc's output for ChiBench designs and their
  Manticore-vectorized versions against Verilator.
- A non-ANSI output port redeclared with an initializer (`output c; wire c = ~a;`, as
  Quartus megafunction wrappers write it) keeps its driver instead of being reported as
  never driven.
- svlang 0.6.2 (from 0.5.1): its netlist reads vectorized RTL that 0.5.1 refused as a
  combinational loop, and its Btor2 writer has a zero start state option.
- `rtl-prove` and `prove-sec` exit with code 2 when a check is only bounded (induction did not
  close and the bounded check from reset found no difference), and print `[BND ]` instead of
  `[PASS]`. Before, such a result exited 0. `--accept-bounded` restores the old exit code.
- `rtl-prove` takes a multi-file design with the arguments of `rtl2sc` (more source files,
  `-f`, `+incdir+`, `+define+`, `-G name=value`). The reference netlist is built from the same
  arguments by `svlang`, without svcc code.
- `scripts/rtl_prove.sh` counts a bounded-only design as a failure.

## 0.1.2 (2026-11-23)

Documentation and packaging only; conversion and checks behave as in 0.1.1.

- README rewritten for the RTL path: install, quick start, what each verdict means, known limits.
- `docs/formal_gates.md` and the crate and Python READMEs updated to the 0.1.1 results and the
  clock-gating conversion; `benchmarks/results/rtl_stress.md` marked as the first run.
- `svcc` help text: `rtl-prove` takes one source file and `--header`.
- Package descriptions on crates.io and PyPI describe the RTL path.
- Added `CITATION.cff`, this changelog and `paper/README.md`; the SoftwareX and preprint drafts
  are in `paper/`. The first technical report moved to `paper/early-draft/` and its build
  artifacts and arXiv tarball were removed (its RTL results came from a gate later found unsound).

## 0.1.1 (2026-11-23, GitHub release and Zenodo archive only)

- Clock-gating cells, clock buffers and inverters become clock enables on the root clock,
  including gated clocks kept as bits of a packed vector.
- `rtl-cosim` builds the Verilator reference from the same text and wraps a self-instantiating top.
- The crate version in `Cargo.toml` was not bumped for this release, so `svcc --version`
  printed 0.1.0.

## 0.1.0 (2026-11-22)

First release on crates.io and PyPI: typed RTL conversion (`rtl2sc`), the proof of the
generated C++ against the source (`rtl-prove`), C2RTL proofs (`prove-sec`) and co-simulation
against Verilator (`rtl-cosim`), on svlang 0.5.1.
