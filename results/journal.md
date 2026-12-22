# `uvir` Engineering & Paper Result Journal

Chronological log of verified compiler builds, Z3 equivalence proofs, and latency benchmarks.

## [2026-11-21T21:21:00+00:00] `M0-hub-and-spoke-baseline` — 8-crate multi-language UVIR workspace, TargetCapabilities legalizer, Z3 QF_BV equivalence, and APB4 round-trip
- **Commit**: `uncommitted` (`Darwin-arm64`, `rustc 1.99.1 (58cf8f9c3 2026-10-13) (Homebrew)`)
- **Command**: `./scripts/check.sh && cargo run --release -p uvir-cli -- bench testdata/sv/apb_timer_item.sv --iters 200`
- **Measured Metrics**:
  - `avg_sc2sv_us`: `228`
  - `avg_sv2sc_us`: `228`
  - `clippy_warnings`: `0`
  - `coverage_isomorphic`: `True`
  - `crates`: `8`
  - `crv_arena_nodes`: `34`
  - `pinned_svlang_rev`: `478a0d10a4e91ea8199d3179ee0a8fc111d1e692`
  - `smtlib2_bytes`: `1252`
  - `workspace_tests_passed`: `6`
  - `z3_check_us`: `8086`
  - `z3_verdict`: `EquivalentUnsat`
- **Notes**: Verified SV(1800-2023) <-> SC(1666-2023+CRAVE+FC4SC) round-trip including tolerance inside expansion, value-only CRAVE copy-ctor synthesis, UVM_NOCOMPARE preservation, RAL uvm_reg -> uvm_randomized_reg lowering, and off-by-one Z3 SAT bug detection. Isolated svlang worktree branch feature/uvir-hooks @ 9cf0d14 tested (76/76 passing).

## [2026-11-21T21:45:18+00:00] `M1-sv-cpp-full-dialect-parity` — Complete SV <-> C++17 parity (enum, dist, randc, fork/disable fork, clocking #1step, RAL block maps, SVA bitmask observer + Z3 BMC, clang++ -Werror)
- **Commit**: `71787ea` (`Darwin-arm64`, `rustc 1.99.1 (58cf8f9c3 2026-10-13) (Homebrew)`)
- **Command**: `./scripts/check.sh && ./target/release/uvir bench testdata/sv/{apb_timer_item,axi4_burst_env,uart_ral_sva}.sv --iters 200`
- **Measured Metrics**:
  - `apb4_sc2sv_us`: `301`
  - `apb4_sv2sc_us`: `214`
  - `axi4_sc2sv_us`: `376`
  - `axi4_sv2sc_us`: `339`
  - `clang_werror_verified_suites`: `3`
  - `predictions_logged`: `8`
  - `svlang_verified_suites`: `3`
  - `uart_ral_sva_sc2sv_us`: `235`
  - `uart_ral_sva_sv2sc_us`: `280`
  - `z3_crv_unsat_classes`: `7`
  - `z3_sva_bmc_unsat_properties`: `2`
- **Notes**: Scoped strictly to SV (1800-2023/1800.2-2020) <-> C++17 (SystemC 3.0.3/UVM-SystemC/CRAVE/FC4SC). Every emitted C++17 header passes Apple clang++ 21 -std=c++17 -Wall -Wextra -Werror -fsyntax-only; every emitted SV file passes svlang; all CRV/Enum/Dist and pipelined SVA ##[m:n] observers proven EquivalentUnsat in Z3.

## [2026-11-21T22:17:44+00:00] `M1.1-svcc-rename-and-sdk-packaging` — Renamed repo/CLI/SDK to svcc; verified crates.io, PyPI, and npm availability + maturin/PyO3 & umbrella SDK
- **Commit**: `59913d9` (`Darwin-arm64`, `rustc 1.99.1 (58cf8f9c3 2026-10-13) (Homebrew)`)
- **Command**: `./scripts/check.sh`
- **Measured Metrics**:
  - `clippy_warnings`: `0`
  - `crates_io_svcc_available`: `True`
  - `npm_svcc_available`: `True`
  - `pypi_svcc_available`: `True`
  - `workspace_tests_passed`: `7`
- **Notes**: Renamed GitHub repository to mayurkubavat/svcc (PRIVATE), moved workspace crates to svcc-*, exposed umbrella Rust SDK crate svcc (lib.rs + bin svcc), and added bindings/python/pyproject.toml + docs/PACKAGING.md.

## [2026-11-21T22:36:38+00:00] `M2-rtl-c2rtl-btor2-sec-and-pyo3` — Bidirectional RTL (module <-> SC_MODULE), Untimed C++17 SSA C2RTL, Btor2+Z3 Sequential Equivalence (latency=L), and PyO3 bindings
- **Commit**: `ba2f07e` (`Darwin-arm64`, `rustc 1.99.1 (58cf8f9c3 2026-10-13) (Homebrew)`)
- **Command**: `./scripts/check.sh && ./target/release/svcc bench testdata/sv/alu_pipe_rtl.sv --iters 200 && ./target/release/svcc prove-sec testdata/sc/alu_golden_c2rtl.hpp testdata/sv/alu_pipe_rtl.sv --latency 2`
- **Measured Metrics**:
  - `c2rtl_latency2_btor2_lines`: `80`
  - `c2rtl_latency2_smt_bytes`: `30235`
  - `c2rtl_latency2_z3_us`: `7188`
  - `c2rtl_verdict`: `EquivalentUnsat`
  - `clippy_warnings`: `0`
  - `pyo3_binding_compiled`: `True`
  - `rtl_sc2sv_us`: `179`
  - `rtl_sec_btor2_lines`: `89`
  - `rtl_sec_z3_us`: `6539`
  - `rtl_sv2sc_us`: `213`
  - `workspace_tests_passed`: `10`
- **Notes**: Implemented 7th dialect (rtl), synthesizable SV module <-> SystemC SC_MODULE with auto-inferred sensitive<< lists and IEEE 1666.1 fail-closed heap/container guards, untimed C++17 SSA + bounded-loop unroller (// svcc:c2rtl), svlang Netlist -> Btor2 -> Z3 QF_BV SEC prover, and PyO3 Python bindings.

## [2026-11-21T23:08:43+00:00] `M3-benchmarks-and-arxiv-manuscript` — Zero-svlang SDK decoupling, 20-design M3 benchmark + ablation suite, and 7-page IEEEtran arXiv/DAC manuscript
- **Commit**: `77974fa` (`Darwin-arm64`, `rustc 1.99.1 (58cf8f9c3 2026-10-13) (Homebrew)`)
- **Command**: `./scripts/check.sh && python3 benchmarks/run_benchmarks.py && make -C paper check arxiv-tar`
- **Measured Metrics**:
  - `bib_entries`: `27`
  - `c2rtl_sec_unsat`: `8/8`
  - `corpus_designs`: `20`
  - `corpus_roundtrip_unsat`: `20/20`
  - `equiv_rewrites_unsat`: `4/4`
  - `latex_warnings`: `0`
  - `median_c2rtl_z3_ms`: `5.9`
  - `median_sc2sv_us`: `210`
  - `median_sv2sc_us`: `200`
  - `median_z3_roundtrip_ms`: `6.82`
  - `overfull_hboxes`: `0`
  - `p1_k120_clang_o2_speedup_x`: `5.95`
  - `p6_hybrid_vs_strict`: `12/12 vs 0/12`
  - `paper_pages`: `7`
  - `rust_loc`: `10899`
  - `semantic_mutations_caught`: `20/20`
- **Notes**: Confirmed Predictions P1 (5.95x clang++ -O2 speedup at K=120 via --partition-clauses 8) and P6 (12/12 vs 0/12 standalone VIP recovery); compiled paper/main.pdf (7 pages, 27 cited references, 0 warnings, 0 overfull/badness-10000 boxes, 0 shared prose 7-grams).

## [2026-11-22T00:20:17+00:00] `M4-svlang-lint-live-crave-and-external-corpus` — 5-crate svlang+svlang-lint integration, P2/P3/P5 live CRAVE+Z3 passes, 12-file external audit, and camera-ready 8-page paper
- **Commit**: `ff0a4e2` (`Darwin-arm64`, `rustc 1.99.1 (58cf8f9c3 2026-10-13) (Homebrew)`)
- **Command**: `./scripts/check.sh && python3 benchmarks/run_m4_extended.py && make -C paper clean check arxiv-tar`
- **Measured Metrics**:
  - `arxiv_abstract_bytes`: `1898`
  - `live_uvm_fc4sc_cov_pct`: `100.0`
  - `p2_lcm_tvd`: `0.0043`
  - `p2_sliced_clamp_tvd`: `0.0978`
  - `p3_cover_z3_ms`: `32.0`
  - `p3_per_age_ns_per_cyc`: `3.88`
  - `p5_feistel_pure_ns`: `4.7`
  - `p5_w10_speedup_x`: `263.1`
  - `paper_pages`: `8`
  - `rq5_external_lowered`: `9/12`
  - `rq5_opentitan_clang_pass`: `2/2`
  - `workspace_rust_loc`: `12305`
- **Notes**: Verified against mayurkubavat development forks of SystemC 3.0.3, UVM-SystemC, CRAVE, and FC4SC; ORCID vector badge + realigned TikZ Fig. 1 + balanced two-column refs.

## [2026-11-22T00:55:19+00:00] `M4.1-svcc-ir-unification-and-sliced-dist-fix` — Unify UVIR -> svcc-ir/svcc_* across workspace and add hard-bound dist interval clipping + rational LCM scaling
- **Commit**: `cfc730d` (`Darwin-arm64`, `rustc 1.99.1 (58cf8f9c3 2026-10-13) (Homebrew)`)
- **Command**: `./scripts/check.sh && python3 benchmarks/run_benchmarks.py && python3 benchmarks/run_m4_extended.py && make -C paper clean check arxiv-tar`
- **Measured Metrics**:
  - `arxiv_abstract_bytes`: `1919`
  - `p1_k120_speedup_x`: `6.25`
  - `p2_sliced_tvd_after`: `0.0016`
  - `p2_sliced_tvd_before`: `0.0978`
  - `p2_sliced_tvd_reduction_x`: `60.8`
  - `p5_w10_speedup_x`: `341.3`
  - `p6_cst_recovery`: `12/12 vs 4/12`
  - `workspace_rust_loc`: `12600`
- **Notes**: Zero uvir identifiers remaining; all 5 evaluated predictions (P1, P2, P3, P5, P6) confirmed; citation 10 removed.

## [2026-11-22T19:01:10+00:00] `M5-scav-head-to-head` — SCAV vs svcc RTL head-to-head (Verilog -> SystemC, real SystemC 2.3.4 co-simulation)
- **Commit**: `c59da4a` (`Linux-x86_64`, `rustc 1.97.0 (2d8144b78 2026-07-07)`)
- **Command**: `cargo build --release -p svcc && python3 benchmarks/scav_compare/run_compare.py`
- **Measured Metrics**:
  - `corpus_rtl_scav_compiles`: `0/8`
  - `corpus_rtl_svcc_cosim_match`: `8/8`
  - `probes_scav_compiles`: `2/18`
  - `probes_scav_cosim_match`: `0/18`
  - `probes_scav_translator_crash`: `9/18`
  - `probes_svcc_cosim_match`: `3/18`
  - `probes_svcc_roundtrip_pass`: `5/18`
  - `probes_svcc_roundtrip_pass_but_cosim_mismatch`: `2`
  - `scav_commit`: `2ef2e6b`
  - `scav_own_examples_compile`: `3/9`
  - `scav_own_examples_cosim_match`: `2/9`
- **Notes**: Cloud Linux container, g++ + libsystemc-dev 2.3.4, Icarus Verilog. svcc roundtrip-check reports EquivalentUnsat on p16_width and p17_wrap while the emitted SystemC mismatches RTL in simulation (SV context-determined width not modelled in C++). svcc RTL output needed stand-in uvm/crave2/fc4sc headers to compile against stock SystemC.
## [2026-11-22T19:08:38+00:00] `M5-typed-rtl-hdl` — Typed, elaborated SV RTL -> SystemC path with Verilator differential simulation
- **Commit**: `8da6eaf` (`Linux-x86_64`, `rustc 1.99.1 (58cf8f9c3 2026-10-13)`)
- **Command**: `SYSTEMC_HOME=$HOME/.local/opt/accellera-svcc/systemc ./scripts/check.sh`
- **Measured Metrics**:
  - `baseline_legacy_corpus_compiles`: `3/16`
  - `benchmark_rtl_13_20_cosim_pass`: `8/8`
  - `corpus_cosim_pass`: `16/16`
  - `corpus_cosim_steps_each`: `20000`
  - `corpus_output_comparisons`: `3830212`
  - `host`: `Linux x86_64`
  - `scav_probes_cosim_pass`: `18/18`
  - `systemc`: `mayurkubavat/systemc development 9767bff (3.0.x, C++17)`
  - `verilator`: `5.052`
- **Notes**: New rtl2sc and rtl-cosim commands; sv2sc routes RTL modules through the typed path. Legacy text-based RTL path kept only for roundtrip-check and C2RTL SEC. Evidence is random-stimulus simulation, not proof. SCAV probes and benchmark designs were run once by hand and are not part of check.sh.

## [2026-11-22T19:21:21+00:00] `M5.1-typed-rtl-macos-dev-stack` — Typed RTL path re-checked on macOS arm64 against the SystemC development stack
- **Commit**: `96b5f30` (`Darwin-arm64`, `rustc 1.100.0 (0ef1bc386 2026-11-09) (Homebrew)`)
- **Command**: `SYSTEMC_HOME=$HOME/.local/opt/accellera-svcc/systemc ./scripts/check.sh`
- **Measured Metrics**:
  - `benchmark_rtl_13_20_cosim_pass`: `8/8`
  - `cargo_tests_failed`: `0`
  - `cargo_tests_passed`: `18`
  - `check_sh`: `ALL CHECKS PASSED (exit 0)`
  - `corpus_cosim_pass`: `16/16`
  - `corpus_cosim_steps_each`: `20000`
  - `corpus_output_comparisons`: `3893207`
  - `linux_per_design_counts_identical`: `True`
  - `scav_probes_cosim_pass`: `18/18`
  - `systemc`: `oss-workbench systemc development 9767bff (3.0.3, C++17), libsystemc.dylib`
  - `uvm_systemc`: `development 8faac2c (installed, not used by these checks)`
  - `verilator`: `5.052`
- **Notes**: rtl-cosim only looked for libsystemc.so/.a, so all 16 designs failed on macOS before any model was built; it now also accepts libsystemc.dylib. Per-design comparison counts match a Linux rerun exactly (sum 3893207); the 3830212 total in the M5-typed-rtl-hdl entry is stale. SCAV probes and designs 13..20 were run by hand with svcc rtl-cosim --steps 20000 against Verilator, not through run_compare.py (Icarus), and are not part of check.sh. Evidence is random-stimulus simulation, not proof.

## [2026-11-22T20:19:29+00:00] `M6-typed-formal-gates` — Formal gates moved to the typed RTL path; text-based RTL path removed
- **Commit**: `3c486e4` (`Darwin-arm64`, `rustc 1.100.0 (0ef1bc386 2026-11-09) (Homebrew)`)
- **Command**: `SYSTEMC_HOME=$HOME/.local/opt/accellera-svcc/systemc ./scripts/check.sh; scripts/rtl_prove.sh; python3 benchmarks/formal_gate/mutate.py --per-design 5 --steps 5000 --ops unwrap <42 designs>; python3 benchmarks/formal_gate/mutate.py --per-design 6 --steps 5000 --ops widen,resign,uncast <42 designs>; svcc rtl-cosim --steps 20000 on 18 probes and designs 13..20`
- **Measured Metrics**:
  - `c2rtl_prove_sec`: `8/8 ProvedInductive (from an arbitrary state, resets held inactive)`
  - `cargo_tests_failed`: `0`
  - `cargo_tests_passed`: `26`
  - `check_sh`: `ALL CHECKS PASSED (exit 0), 8 steps`
  - `cosim_corpus`: `16/16`
  - `cosim_probes_and_13_20`: `26/26 at 20000 steps`
  - `golden_model_defect_found`: `14_mac16_pipe2_golden: uint16_t*uint16_t overflows int (undefined behaviour); fixed to uint32_t(a)*b`
  - `historical_width_bugs_caught`: `2/2 with counterexample (p16: a=b=0xff SV 0x7f C++ 0xff)`
  - `host`: `macOS arm64`
  - `lowering_stage`: `42/42 by induction`
  - `mutants_compiled`: `281`
  - `mutants_differ_and_proof_accepts`: `0`
  - `mutants_differ_and_proof_finds_difference`: `14`
  - `mutants_differ_and_reader_rejects`: `3`
  - `mutants_differ_in_cosim`: `17`
  - `mutants_not_compiling_dropped`: `70`
  - `mutants_same_in_cosim_proof_accepts`: `255`
  - `mutants_same_in_cosim_reader_rejects`: `9`
  - `negative_tests`: `6 defects must fail the gate, all fail`
  - `rtl_prove_designs`: `42/42 (16 corpus, 18 probes, 8 designs 13..20)`
  - `rtl_prove_method`: `42 by induction over paired state, 0 bounded only`
  - `systemc`: `development 9767bff (3.0.3) in ~/.local/opt/accellera-svcc`
  - `verilator`: `5.052`
- **Notes**: What a pass means and what it assumes is in docs/formal_gates.md: two-state reference (X reads 0, division by zero yields 0), svlang netlist as the meaning of SV on both sides, one clock with a synchronous view of asynchronous reset, svcc's own model of C++ and SystemC integer semantics (checked against SystemC 3.0.3 with a probe and by the mutation check, not a compiler front end). Only 17 of 281 mutants change behaviour, so the mutation check is a small sample. The UVM-side gates were not re-examined. Paper text and benchmarks/results/m3_benchmark_summary.json still describe the removed gate and were not regenerated. The earlier roundtrip-check verdicts for RTL in this log (EquivalentUnsat from the textual miter) did not examine the generated C++ and should not be cited as proofs of it.
## [2026-11-22T21:25:32+00:00] `M5.1-typed-rtl-real-designs` — Typed RTL path stressed on 15 open-source designs (2,184 modules) against Verilator
- **Commit**: `7c85167` (`Linux-x86_64`, `unknown`)
- **Command**: `SYSTEMC_HOME=$HOME/.local/opt/accellera-svcc/systemc ./scripts/check.sh && python3 benchmarks/rtl_stress/run_stress.py --census-tool <svlang>/tools/quality --corpus <rtl-census> --stage cosim --steps 3000`
- **Measured Metrics**:
  - `converted`: `1191`
  - `cosim_match`: `1170`
  - `cosim_mismatch`: `14`
  - `cosim_mismatch_unexplained`: `4`
  - `cosim_not_built`: `7`
  - `cpp_compiles`: `1191`
  - `memout_or_timeout`: `13`
  - `modules`: `2184`
  - `repo_corpus_cosim`: `20/20`
  - `svcc_rejects`: `763`
  - `svcc_silent_bugs_fixed`: `3`
  - `svlang`: `478a0d1`
  - `svlang_defects_found`: `3`
  - `svlang_rejects`: `217`
  - `systemc`: `development 9767bff`
  - `verilator`: `5.052`
- **Notes**: See benchmarks/results/rtl_stress.md. Caliptra was re-run after the last fix and merged into the result. Remaining mismatches: 3 svlang parameter fill literal, 4 derived or generated clocks, 2 reference-side, 1 out-of-range under placeholder parameters, 4 unexplained (cvfpu).

## [2026-11-22T21:31:41+00:00] `M6-typed-formal-gates` — Stress-run forms under the formal gate (branch rtl/stress-prove, not on main)
- **Commit**: `b697994` (`Darwin-arm64`, `rustc 1.100.0 (0ef1bc386 2026-11-09) (Homebrew)`)
- **Command**: `SYSTEMC_HOME=$HOME/.local/opt/accellera-svcc/systemc ./scripts/check.sh`
- **Measured Metrics**:
  - `cargo_tests_failed`: `0`
  - `cargo_tests_passed`: `33`
  - `check_sh`: `ALL CHECKS PASSED (exit 0)`
  - `cosim_testdata_rtl`: `20/20`
  - `forms_not_covered`: `lambda for replication of more than 16 copies into vectors over 64 bits, multi-dimensional array ports, multi-clock designs`
  - `forms_proved`: `1-D array ports, posedge_event edges (gated clock), per-bit dynamic range writes, shift-based out-of-range reads, underscore-suffixed module names`
  - `host`: `macOS arm64`
  - `rtl_prove_failed`: `0`
  - `rtl_prove_not_covered`: `3/46: array_elems and edges_misc (more than one clock), array_ports (multi-dimensional array port)`
  - `rtl_prove_proved`: `43/46, all by induction`
- **Notes**: The stress corpus (outside the repository, multi-file) was not put to the proof; its evidence is the simulation in benchmarks/results/rtl_stress.md. Rebase conflicts: cosim.rs, lib.rs, main.rs, docs/rtl_subset.md (kept both sides), result logs (both entries kept).

## [2026-11-22T23:26:12+00:00] `R0.1-release` — svcc 0.1.0 release candidate on svlang 0.5.1 with derived-clock fail-closed check
- **Commit**: `9cce2b3` (`Darwin-arm64`, `rustc 1.100.0 (0ef1bc386 2026-11-09) (Homebrew)`)
- **Command**: `SYSTEMC_HOME=~/.local/opt/accellera-svcc/systemc ./scripts/check.sh; run_stress.py --stage cosim --steps 3000 (linux, 16 designs)`
- **Measured Metrics**:
  - `check_sh`: `pass`
  - `lfsr_with_svlang_0_5_1`: `3/3 match`
  - `repo_cosim`: `20/20`
  - `rtl_prove_not_covered`: `3`
  - `rtl_prove_proved`: `43`
  - `stress_match`: `1128`
  - `stress_mismatch_svlang_0_4`: `10`
  - `stress_modules`: `2184`
  - `stress_rejected_by_clock_check`: `68`
- **Notes**: Clock check rejects gated/derived/blocking-assigned/expression clocks. Remaining mismatches with svlang 0.5.1: popcount, prim_pad_attr (reference), stream_mux (placeholder parameter), fpnew_cast_multi and fpnew_opgroup_block x2 (unexplained).

## [2026-11-23T02:34:36+00:00] `M5.2-clock-gating` — Clock-gating cells, clock buffers and inverters, and register-derived clocks in the typed RTL path
- **Commit**: `16a53ca` (`Linux-x86_64`, `unknown`)
- **Command**: `SYSTEMC_HOME=$HOME/.local/opt/accellera-svcc/systemc ./scripts/check.sh && python3 benchmarks/rtl_stress/run_stress.py --census-tool <svlang>/tools/quality --corpus <rtl-census> --stage cosim --steps 3000`
- **Measured Metrics**:
  - `clock_check_rejections_after`: `13`
  - `clock_check_rejections_before`: `65`
  - `cosim_match_after`: `1185`
  - `cosim_match_before`: `1127`
  - `newly_matching`: `caliptra-rtl 32, cv32e40p 11, serv 5, opentitan 5, common_cells 2, cv32e40x 2, cvfpu 1, ibex 1`
  - `regressions`: `0`
  - `repo_corpus_cosim`: `23/23`
  - `rtl_prove`: `45 proved, 4 not covered`
  - `stress_modules`: `2184`
  - `svlang`: `0.5.1 (crates.io)`
  - `verilator`: `5.052`
- **Notes**: Remaining clock-check rejections are clock muxes, dividers whose output depends on an input clock, clocks from inputs through logic, VeeR BHT bank clocks (bits of a packed vector), and a testbench. Remaining mismatches: stream_mux (Verilator wraps out-of-range writes), fpnew_cast_multi x2 (fixed by unreleased svlang af574c9), fpnew_fma_multi x2 (differs in the special-result path even with af574c9; not root-caused).

## [2026-11-23T05:16:59+00:00] `M6.1-rtl-prove-main` — rtl-prove over the repository designs at main
- **Commit**: `00c80f0` (`Linux-x86_64`, `rustc 1.97.0 (2d8144b78 2026-07-07)`)
- **Command**: `cargo build --release -p svcc && ./scripts/rtl_prove.sh (release binary, z3 from pip)`
- **Measured Metrics**:
  - `bounded_only`: `0`
  - `designs`: `50`
  - `failed`: `0`
  - `not_covered`: `5`
  - `not_covered_designs`: `array_elems array_ports clock_gating clock_vector edges_misc`
  - `proved_inductive`: `45`
- **Notes**: Run in a Linux x86_64 cloud container for the paper drafts (paper/rtl-tv, paper/softwarex). No SystemC or Verilator there, so no co-simulation in this run.

## [2026-11-23T06:22:45+00:00] `R0.1.2-release-check` — 0.1.2 release prep: check.sh steps 1-7 pass; co-simulation step not run (no Verilator in this environment)
- **Commit**: `df7df2d` (`Linux-x86_64`, `rustc 1.97.0 (2d8144b78 2026-07-07)`)
- **Command**: `./scripts/check.sh`
- **Measured Metrics**:
  - `cosim`: `not run`
  - `host`: `Linux x86_64 cloud container`
  - `rtl_prove_bounded_only`: `0`
  - `rtl_prove_failed`: `0`
  - `rtl_prove_not_covered`: `5`
  - `rtl_prove_proved`: `45`
  - `steps_passed`: `1-7 of 8`
  - `z3`: `5.4.1`
- **Notes**: Changes since v0.1.1 are documentation, package metadata, version 0.1.2 and the rtl-prove help text. Step 8 (rtl-cosim against Verilator) stopped with 'verilator not on PATH'; re-run it on the linux device before publishing.

## [2026-11-23T07:14:46+00:00] `M6.2-bounded-exit-multifile-prove` — rtl-prove: bounded-only results exit 2; multi-file designs
- **Commit**: `61da7d7` (`Linux-x86_64`, `rustc 1.97.0 (2d8144b78 2026-07-07)`)
- **Command**: `SVCC_SKIP_COSIM=1 ./scripts/check.sh; svcc rtl-prove testdata/rtl_multi/top.sv testdata/rtl_multi/acc.sv --top top -G W=12`
- **Measured Metrics**:
  - `bounded_exit_code`: `2`
  - `bounded_test`: `counter header wrapping at 200: BoundedNoDifference, exit 2; --accept-bounded exit 0`
  - `cargo_tests_passed`: `38`
  - `cosim_step`: `skipped (no Verilator in the cloud container)`
  - `host`: `Linux-x86_64 cloud container`
  - `multi_file_test`: `two files with -G W=12: lowering and generated C++ proved by induction, 2 paired states`
  - `rtl_prove`: `45 proved for all runs, 0 bounded only, 5 not covered, 0 failed`
  - `z3`: `5.4.1`
- **Notes**: Co-simulation step 8 of check.sh was skipped here and must be run on the linux device before merging to main. Next: run rtl-prove on the 1,185 stress-corpus modules that match Verilator.


## [2026-11-23T08:45:00+00:00] `note-history-rewrite` — commit hashes in earlier entries after the author rewrite
- **Notes**: The author rewrite of 2026-11-22 changed every commit hash. Entries above keep the hash that was HEAD when they were logged. `3c486e4` (M6-typed-formal-gates, mutation run) is the code committed as `5dd247d`, which holds `benchmarks/formal_gate/mutate.py` and its result files. `16a53ca` (M5.2-clock-gating, stress run) is `c8e16fb`. SystemC 3.0.3 in these runs is the author's fork of the Accellera repository at `9767bff`, built C++17.

## [2026-11-23T08:24:49+00:00] `M6.3-prove-corpus` — rtl-prove on the stress-corpus modules that match Verilator
- **Commit**: `c77d547` (`Linux-x86_64`, `unknown`)
- **Command**: `DVQ_CPU=800% DVQ_MEM=12G dvq run formal -- python3 benchmarks/rtl_stress/run_stress.py --census-tool <svlang>/tools/quality --corpus <rtl-census> --prove-from benchmarks/results/rtl_stress_m52_cosim.jsonl --svcc target/release/svcc --jobs 8 --mem 1.5 --out benchmarks/results/rtl_prove_corpus.jsonl && python3 benchmarks/rtl_stress/run_stress.py --report benchmarks/results/rtl_prove_corpus.jsonl --md benchmarks/results/rtl_prove_corpus.md`
- **Measured Metrics**:
  - `bounded`: `129`
  - `cosim_input`: `rtl_stress_m52_cosim.jsonl (M5.2 full run merged with its two re-runs; 1,187 pass records, 1,186 distinct modules)`
  - `distinct_modules`: `1186`
  - `duplicate_records`: `['serv/servant_ram (two source files)', 'opentitan/tlul_adapter_vh (two source files)']`
  - `error`: `0`
  - `fail`: `45`
  - `fail_causes`: `{'module has no outputs to compare': 6, 'solver gave no answer (Z3 time limit)': 27, 'start values of paired states differ (no solver run)': 3, 'construct not supported on the proof path': 9}`
  - `functional_differences`: `0`
  - `jobs`: `8`
  - `notcovered`: `414`
  - `per_design`: `{'axi': {'notcovered': 4, 'fail': 1, 'proved': 2}, 'basejump_stl': {'proved': 19, 'fail': 4, 'notcovered': 1, 'bounded': 1}, 'biriscv': {'proved': 28, 'bounded': 3, 'fail': 5}, 'caliptra-rtl': {'notcovered': 72, 'proved': 146, 'fail': 8, 'bounded': 34}, 'common_cells': {'notcovered': 38, 'proved': 93, 'bounded': 42, 'fail': 2}, 'cv32e40p': {'proved': 49, 'notcovered': 34, 'fail': 6, 'bounded': 5}, 'cv32e40x': {'proved': 15, 'notcovered': 14, 'fail': 1}, 'cva6': {'notcovered': 4, 'proved': 3}, 'cvfpu': {'proved': 3, 'notcovered': 2, 'fail': 2}, 'ibex': {'proved': 6, 'notcovered': 11, 'bounded': 3}, 'opentitan': {'notcovered': 200, 'bounded': 31, 'proved': 182, 'fail': 4}, 'picorv32': {'proved': 6, 'notcovered': 2}, 'scr1': {'fail': 4, 'proved': 16, 'notcovered': 7, 'bounded': 2}, 'serv': {'proved': 13, 'notcovered': 6, 'fail': 4, 'bounded': 2}, 'tech_cells_generic': {'proved': 7, 'fail': 1, 'notcovered': 2}, 'verilog-axi': {'notcovered': 17, 'proved': 12, 'fail': 3, 'bounded': 6}}`
  - `prove_timeout_s`: `600`
  - `proved`: `600`
  - `records`: `1188`
  - `timeout`: `0`
  - `z3`: `4.15.5`
- **Notes**: check.sh 8/8 passed first (rtl-prove 45 proved, 5 not covered; rtl-cosim 24/24). No proof found a functional difference. The 3 DIFFERENCE FOUND results (verilog-axi axi_interconnect, axil_interconnect, axil_crossbar_addr) stop before the solver: start values differ for svlang_latch_0/1, the loop variables integer i, j that svlang models as latches; they never reach an output (precision gap in svcc-equiv pair.rs). 27 fails are Z3 giving no answer within its per-query limit, 9 are clock-gating latches with nonblocking assignments rejected on the proof path (svcc-emit-sv/hdl; cosim supports them since c8e16fb), plus one local declared with different types in nested blocks (mbox_csr), 6 are modules without outputs. Top not-covered reasons: more than one clock in btor2 (58+), svlang netlist lowering of immediate assertions / $isunknown in opentitan prim cells, and hdl-lift local-copy patterns. The 5 remaining cosim mismatches were adjudicated with Icarus (directly or on a yosys-slang netlist) and IEEE 1800: see benchmarks/results/cosim_adjudication.md. run_stress.py report now splits fails by cause and keeps the indented rtl-prove notes in prove_messages.

## [2026-11-23T08:24:59+00:00] `M6.4-cosim-adjudication` — Third-simulator and IEEE 1800 adjudication of the svcc vs Verilator mismatches
- **Commit**: `c77d547` (`Linux-x86_64`, `unknown`)
- **Command**: `python3 benchmarks/rtl_stress/adjudicate.py --tools ~/Tools/oss-cad-suite/bin --census-tool <svlang>/tools/quality --corpus <rtl-census> --design <d> --module <m> --work <failing rtl-cosim work dir> --out <dir> --define VERILATOR [--via-yosys]; run_stress.py --stage cosim --module fpnew_fma_multi fpnew_cast_multi stream_mux with svcc built on svlang af574c9`
- **Measured Metrics**:
  - `modules_differing`: `5`
  - `svcc_svlang_defect`: `fpnew_cast_multi x2, fpnew_fma_multi x2 first difference (2**N in a sized localparam evaluated at 32 bits; fixed by svlang af574c9)`
  - `third_simulator`: `Icarus Verilog 14 devel; yosys 0.70 + slang plugin for fpnew`
  - `unspecified_by_ieee`: `fpnew_fma_multi after af574c9 (src_fmt_i 5 or 7 outside fp_format_e: out-of-bounds read is x), stream_mux reads`
  - `verilator_deviation`: `stream_mux out-of-range bit-select write not ignored (IEEE 1800 11.5.1)`
  - `with_af574c9`: `fpnew_cast_multi 2/2 match; fpnew_fma_multi still differs only on x-valued outputs`
- **Notes**: Root-causes the open fpnew_fma_multi item of M5.2. Harness follow-up: drive enum-typed ports with enumerated values only, or count a difference on an output Icarus reports as x as unspecified, not a mismatch. Exact IEEE wording for the out-of-range bit-select write should be checked against the published 1800-2023 text; Icarus ignores the write.
## [2026-11-25T07:19:47+00:00] `M7-upf-formal-lowering` — IEEE 1801 UPF sidecar lowering (svcc --upf), 2-copy Z3 isolation miter, symbolic retention round-trip & InFormal SVA verification
- **Commit**: `56a0547` (`Darwin-arm64`, `rustc 1.100.0 (0ef1bc386 2026-11-09) (Homebrew)`)
- **Command**: `./scripts/check.sh && cargo run --quiet -p svcc -- prove-upf testdata/upf/apb_pmu_timer_subsys.h --upf testdata/upf/apb_subsys.upf`
- **Measured Metrics**:
  - `cpp_ub_6step_z3_us`: `63149`
  - `informal_fw_assume_newly_proven`: `4`
  - `informal_upf_covers_hit`: `5`
  - `informal_upf_sva_proven`: `6`
  - `iso_2copy_outputs_checked`: `4`
  - `iso_2copy_z3_us`: `13427`
  - `ret_cfg_q_z3_us`: `9951`
  - `ret_load_q_z3_us`: `10588`
  - `rtl_cosim_passed`: `24`
  - `rtl_prove_inductive`: `45`
  - `upf_formal_tests_failed`: `0`
  - `upf_formal_tests_passed`: `5`
- **Notes**: Zero-svlang IEEE 1801 UPF parser/IR in svcc-ir::upf, Strict Flow A SC_MODULE extensions in svcc-front-sc, structural UPF lowering in svcc-passes::upf_lower, Btor2 2-copy non-interference & universal retention miters in svcc-equiv::upf_miter, and InFormal load_upf/check_lp/prove/proposal_validate sign-off.

## [2026-12-05T22:03:46+00:00] `W1W2-sim-prefalsify-vbridge` — Concrete Btor2 sim pre-falsifier, incremental BMC, pure JSON, and Verilator --sc bridge
- **Commit**: `1587bc1` (`Darwin-arm64`, `rustc 1.100.0 (0ef1bc386 2026-11-09) (Homebrew)`)
- **Command**: `./scripts/check.sh && target/release/svcc rtl-prove --steps 6 --timeout 10 --json <sram_ctrl_d07>`
- **Measured Metrics**:
  - `check_sh_stages_passed`: `8`
  - `rtl_cosim_passed`: `24`
  - `rtl_prove_failed`: `0`
  - `rtl_prove_proved`: `45`
  - `speedup_x`: `659.2`
  - `sram_ctrl_d07_after_ms`: `170.2`
  - `sram_ctrl_d07_before_ms`: `112200`
- **Notes**: Concrete Btor2 pre-falsifier caught sram_ctrl D07 parity drift on trace 4 at step 5 in 170.2 ms (vs 112.2 s monolithic Z3); rtl-prove --json emits pure stdout JSON; rtl2sc --verilator-bridge emits companion <top>_vbridge SC_MODULE.

## [2026-12-17T17:35:03+00:00] `M7.1-v0.3.2-corpus-and-yosys-oracle` — svcc v0.3.2 16-repo stratified rtl-prove rerun & external Yosys 0.71+ independent oracle
- **Commit**: `9994553` (`Darwin-arm64`, `rustc 1.100.0 (0ef1bc386 2026-11-09) (Homebrew)`)
- **Command**: `python3 benchmarks/rtl_stress/run_stress.py --census-tool ../svlang/tools/quality --corpus tmp/rtl-census --stage compile-prove --jobs 14 --timeout 60 --prove-timeout 30 --out benchmarks/results/rtl_prove_corpus_v032.jsonl && python3 benchmarks/formal_gate/yosys_oracle.py --census-tool ../svlang/tools/quality --corpus tmp/rtl-census --prove-jsonl benchmarks/results/rtl_prove_corpus_v032.jsonl --jobs 14 --timeout 15 --out benchmarks/results/yosys_independent_oracle.json`
- **Measured Metrics**:
  - `bounded_only`: `93`
  - `compile_errors`: `0`
  - `converted_and_compiled`: `1197`
  - `corpus_modules`: `2184`
  - `crashes`: `0`
  - `fail_or_timeout`: `67`
  - `not_covered`: `345`
  - `proved_inductive`: `692`
  - `repo_suite_proved`: `50/50`
  - `valid_standalone_tops`: `1573`
  - `yosys_corpus_proved`: `205`
  - `yosys_suite_proved`: `37`
  - `yosys_unsound_counterexamples`: `0`
- **Notes**: Live-in combinational self-read and sensitivity enforcement active; 0 crashes, 0 C++ compile errors, 0 unsoundness discrepancies against external Yosys 0.71+.

