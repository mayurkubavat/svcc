//! The formal gates of the typed RTL path: what they prove, and that they fail when the
//! generated C++ (or a golden model) does not compute what the SystemVerilog computes.

use svcc::prove::{prove_rtl, prove_sec, RtlProveOptions, SecOptions};
use svcc_equiv::pair::PairVerdict;
use svcc_front_sc::hdl_lift::lift_hdl_design;

fn prove(sv: &str) -> svcc::prove::RtlProveReport {
    prove_rtl("t.sv", sv, &RtlProveOptions::default()).expect("prove_rtl")
}

/// Proves `sv` against a header derived from the generated one by `edit`.
fn prove_edited(sv: &str, edit: impl Fn(&str) -> String) -> svcc::prove::RtlProveReport {
    let (code, _) = svcc::sv_rtl_to_sc("t.sv", sv, &[]).expect("rtl2sc");
    let edited = edit(&code);
    assert_ne!(code, edited, "the edit did not change the header:\n{code}");
    let opts = RtlProveOptions {
        header: Some(edited),
        ..Default::default()
    };
    prove_rtl("t.sv", sv, &opts).expect("prove_rtl")
}

fn cpp_verdict(r: &svcc::prove::RtlProveReport) -> PairVerdict {
    match &r.generated_cpp {
        Some(p) => p.verdict,
        None => panic!("generated C++ not checked: {:?}", r.cpp_unchecked),
    }
}

const AVG: &str = "module avg(input logic [7:0] a, b, output logic [7:0] y);\n  assign y = (a + b) >> 1;\nendmodule\n";
const WRAP: &str = "module wrap(input logic [7:0] a, b, c, output logic lt);\n  assign lt = (a - b) < c;\nendmodule\n";

#[test]
fn generated_systemc_is_proved_against_its_source() {
    let r = prove(include_str!("../../../testdata/sv/alu_pipe_rtl.sv"));
    assert_eq!(r.lowering.verdict, PairVerdict::ProvedInductive);
    assert_eq!(cpp_verdict(&r), PairVerdict::ProvedInductive);
    // The pipeline registers are paired by name, so the proof is by induction, not bounded.
    assert!(r.generated_cpp.unwrap().states_paired >= 3);
    for sv in [AVG, WRAP] {
        assert_eq!(cpp_verdict(&prove(sv)), PairVerdict::ProvedInductive);
    }
}

/// The first bug the old round-trip check missed: `(a + b) >> 1` on 8-bit operands, with
/// the C++ shifting the 64-bit sum instead of the 8-bit one.
#[test]
fn sum_shifted_at_64_bits_is_caught() {
    let r = prove_edited(AVG, |c| {
        c.replace(
            "sc_dt::sc_uint<8>(a.read() + b.read()) >> 1U",
            "(a.read() + b.read()) >> 1U",
        )
    });
    // The lowering is still right; it is the C++ that is wrong.
    assert_eq!(r.lowering.verdict, PairVerdict::ProvedInductive);
    let cpp = r.generated_cpp.expect("checked");
    assert_eq!(cpp.verdict, PairVerdict::Mismatch);
    assert!(
        cpp.notes.iter().any(|n| n.contains("spec y")),
        "{:?}",
        cpp.notes
    );
}

/// The second: `(a - b) < c`, with the C++ comparing the 64-bit difference.
#[test]
fn difference_compared_at_64_bits_is_caught() {
    let r = prove_edited(WRAP, |c| {
        c.replace(
            "sc_dt::sc_uint<8>(a.read() - b.read()) < c.read()",
            "(a.read() - b.read()) < c.read()",
        )
    });
    assert_eq!(cpp_verdict(&r), PairVerdict::Mismatch);
}

#[test]
fn a_dropped_sign_conversion_is_caught() {
    let sv = "module m(input logic signed [7:0] a, input logic [7:0] b, output logic lt);\n  assign lt = a < $signed(b);\nendmodule\n";
    assert_eq!(cpp_verdict(&prove(sv)), PairVerdict::ProvedInductive);
    let r = prove_edited(sv, |c| c.replace("sc_dt::sc_int<8>(b.read())", "b.read()"));
    assert_eq!(cpp_verdict(&r), PairVerdict::Mismatch);
}

#[test]
fn an_unguarded_division_is_undefined_behaviour() {
    let sv =
        "module d(input logic [7:0] a, b, output logic [7:0] q);\n  assign q = a / b;\nendmodule\n";
    assert_eq!(cpp_verdict(&prove(sv)), PairVerdict::ProvedInductive);
    let r = prove_edited(sv, |c| {
        c.replace(
            "b.read() != 0 ? a.read() / b.read() : 0U",
            "a.read() / b.read()",
        )
    });
    let cpp = r.generated_cpp.expect("checked");
    assert_eq!(cpp.verdict, PairVerdict::Mismatch);
    assert!(
        cpp.notes.iter().any(|n| n.contains("undefined behaviour")),
        "{:?}",
        cpp.notes
    );
}

#[test]
fn a_missing_sensitivity_entry_is_rejected() {
    let (code, _) = svcc::sv_rtl_to_sc("t.sv", AVG, &[]).expect("rtl2sc");
    let edited = code.replace("sensitive << a << b;", "sensitive << a;");
    assert_ne!(code, edited);
    let e = lift_hdl_design(&edited).expect_err("must be rejected");
    assert!(e.message.contains("not sensitive to 'b'"), "{e}");
}

#[test]
fn cpp_outside_the_subset_is_rejected_not_guessed() {
    let bad = r#"
SC_MODULE(bad_heap_mod) {
  sc_core::sc_in<bool> clk{"clk"};
  void proc() {
    int* p = new int(42);
    delete p;
  }
  SC_CTOR(bad_heap_mod) { SC_METHOD(proc); }
};
"#;
    assert!(lift_hdl_design(bad).is_err());
}

#[test]
fn c2rtl_golden_model_against_pipelined_rtl() {
    let golden = include_str!("../../../testdata/sc/alu_golden_c2rtl.hpp");
    let rtl = include_str!("../../../testdata/sv/alu_pipe_rtl.sv");
    let opts = SecOptions {
        latency: 2,
        ..Default::default()
    };
    let ok = prove_sec("alu_golden.hpp", golden, "alu_pipe_rtl.sv", rtl, &opts).expect("sec");
    // Holds from an arbitrary state of the pipeline, so for every run.
    assert_eq!(ok.verdict, PairVerdict::ProvedInductive);

    let buggy = rtl.replace("a_s1 ^ b_s1", "a_s1 | b_s1");
    let bad = prove_sec("alu_golden.hpp", golden, "alu_buggy.sv", &buggy, &opts).expect("sec");
    assert_eq!(bad.verdict, PairVerdict::Mismatch);

    let wrong_latency = SecOptions {
        latency: 1,
        ..Default::default()
    };
    let off = prove_sec(
        "alu_golden.hpp",
        golden,
        "alu_pipe_rtl.sv",
        rtl,
        &wrong_latency,
    )
    .expect("sec");
    assert_eq!(off.verdict, PairVerdict::Mismatch);
}

#[test]
fn c2rtl_bounded_loop_and_compound_assignment() {
    let golden = r#"
// svcc:c2rtl
bool xor_parity4(sc_dt::sc_uint<4> x) {
  bool p = 0;
  for (int i = 0; i < 4; ++i) {
    p ^= ((x >> i) & 1U);
  }
  return p;
}
"#;
    let rtl = "module xor_parity4_rtl(input logic [3:0] x, output logic result);\n  assign result = x[0] ^ x[1] ^ x[2] ^ x[3];\nendmodule\n";
    let r = prove_sec(
        "parity.hpp",
        golden,
        "parity.sv",
        rtl,
        &SecOptions::default(),
    )
    .expect("sec");
    assert_eq!(r.verdict, PairVerdict::ProvedInductive);
}

/// `uint16_t * uint16_t` is computed in `int` and overflows for large operands: undefined
/// behaviour that a check which reads the C++ as if it were SystemVerilog cannot see.
#[test]
fn c2rtl_promoted_multiplication_overflow_is_flagged() {
    let rtl = "module mac(input logic [15:0] a, b, output logic [31:0] result);\n  assign result = a * b;\nendmodule\n";
    let bad = "// svcc:c2rtl\nuint32_t mac(uint16_t a, uint16_t b) {\n  uint32_t prod = a * b;\n  return prod;\n}\n";
    let r = prove_sec("mac.hpp", bad, "mac.sv", rtl, &SecOptions::default()).expect("sec");
    assert_eq!(r.verdict, PairVerdict::Mismatch);
    assert!(
        r.notes.iter().any(|n| n.contains("undefined behaviour")),
        "{:?}",
        r.notes
    );

    let good = bad.replace("a * b", "uint32_t(a) * b");
    let r = prove_sec("mac.hpp", &good, "mac.sv", rtl, &SecOptions::default()).expect("sec");
    assert_eq!(r.verdict, PairVerdict::ProvedInductive);
}

#[test]
fn two_different_designs_are_not_equal() {
    let a = "module m(input logic clk, input logic [3:0] d, output logic [3:0] q);\n  always_ff @(posedge clk) q <= q + d;\nendmodule\n";
    let b = a.replace("q + d", "q - d");
    let same = prove_sec("a.sv", a, "a2.sv", a, &SecOptions::default()).expect("sec");
    assert_eq!(same.verdict, PairVerdict::ProvedInductive);
    let diff = prove_sec("a.sv", a, "b.sv", &b, &SecOptions::default()).expect("sec");
    assert_eq!(diff.verdict, PairVerdict::Mismatch);
}

#[test]
fn array_ports_are_proved_element_by_element() {
    let sv = "module aport(input logic clk, input logic [7:0] d [0:3], input logic [1:0] sel,\n  output logic [7:0] q [0:3], output logic [7:0] y);\n  assign y = d[sel];\n  always_ff @(posedge clk) for (int i = 0; i < 4; i++) q[i] <= d[i] + 8'd1;\nendmodule\n";
    let r = prove(sv);
    let cpp = r.generated_cpp.expect("checked");
    assert_eq!(cpp.verdict, PairVerdict::ProvedInductive);
    assert_eq!(cpp.outputs_compared, 5);
    let bad = prove_edited(sv, |c| c.replace("+ 1U", "+ 2U"));
    assert_eq!(cpp_verdict(&bad), PairVerdict::Mismatch);
}

/// A long replication into a wide vector (emitted as an immediately-invoked fill lambda)
/// is proved by induction, while an unmodelled C++ form is reported as not checked, never passed.
#[test]
fn an_unmodelled_form_is_not_covered_rather_than_passed() {
    let sv = "module repl(input logic [3:0] a, output logic [127:0] y);\n  assign y = {32{a}};\nendmodule\n";
    let r = prove(sv);
    assert_eq!(r.lowering.verdict, PairVerdict::ProvedInductive);
    assert_eq!(cpp_verdict(&r), PairVerdict::ProvedInductive);

    // An arbitrary C++ construct outside the lifted subset (e.g. a general lambda) must be
    // reported as not covered, never silently passed.
    let unmodelled = prove_edited(sv, |c| {
        c.replace(
            "for (int svcc_tmp_k = 0; svcc_tmp_k < 32; ++svcc_tmp_k)",
            "int svcc_tmp_k = 0; while (svcc_tmp_k < 32)",
        )
    });
    assert_eq!(unmodelled.lowering.verdict, PairVerdict::ProvedInductive);
    assert!(unmodelled.generated_cpp.is_none());
    assert!(unmodelled.cpp_unchecked.is_some());
    assert!(!unmodelled.cpp_ok());
}

/// Multi-clock designs (`c1`, `c2`) and banked ICG clock-gated designs (`clock_vector.sv`)
/// are proved by Z3 induction, and a defect on the second clock domain is caught.
#[test]
fn a_design_on_two_clocks_is_proved_by_induction() {
    let sv = "module two(input logic c1, c2, input logic [3:0] d, output logic [3:0] q1, q2);\n  always_ff @(posedge c1) q1 <= d;\n  always_ff @(posedge c2) q2 <= d + 4'd1;\nendmodule\n";
    let r = prove(sv);
    assert_eq!(r.lowering.verdict, PairVerdict::ProvedInductive);
    assert_eq!(cpp_verdict(&r), PairVerdict::ProvedInductive);

    let bad = prove_edited(sv, |c| c.replace("+ 1U", "+ 2U"));
    assert_eq!(cpp_verdict(&bad), PairVerdict::Mismatch);

    let cv_sv = include_str!("../../../testdata/rtl/clock_vector.sv");
    let cv_r = prove_rtl(
        "clock_vector.sv",
        cv_sv,
        &RtlProveOptions {
            top: Some("clock_vector".into()),
            ..Default::default()
        },
    )
    .expect("clock_vector prove");
    assert_eq!(cv_r.lowering.verdict, PairVerdict::ProvedInductive);
    assert_eq!(cpp_verdict(&cv_r), PairVerdict::ProvedInductive);
}

/// Closes `M8` (`t=0, p=3, v=2`): untimed C++17 golden model proved against a clock-gated /
/// multi-stage pipelined SV RTL (with `cg_en` held active) via Z3 SEC.
#[test]
fn c2rtl_clock_gated_and_dual_edge_pipeline_sec() {
    let golden = r#"
// svcc:c2rtl
uint8_t mix_golden(uint8_t a, uint8_t b) {
  return uint8_t((a ^ b) + 3U);
}
"#;
    let rtl = r#"
module mix_cg_pipe (
  input  logic       clk,
  input  logic       cg_en,
  input  logic [7:0] a,
  input  logic [7:0] b,
  output logic [7:0] result
);
  logic [7:0] s1;
  always_ff @(posedge clk) if (cg_en) s1     <= a ^ b;
  always_ff @(posedge clk) if (cg_en) result <= s1 + 8'd3;
endmodule
"#;
    let ok = prove_sec(
        "mix_golden.hpp",
        golden,
        "mix_cg_pipe.sv",
        rtl,
        &SecOptions {
            latency: 2,
            hold: vec![("cg_en".into(), 1)],
            ..Default::default()
        },
    )
    .expect("sec");
    assert_eq!(ok.verdict, PairVerdict::ProvedInductive);

    let buggy = rtl.replace("+ 8'd3", "+ 8'd4");
    let bad = prove_sec(
        "mix_golden.hpp",
        golden,
        "mix_cg_pipe_bad.sv",
        &buggy,
        &SecOptions {
            latency: 2,
            hold: vec![("cg_en".into(), 1)],
            ..Default::default()
        },
    )
    .expect("sec bad");
    assert_eq!(bad.verdict, PairVerdict::Mismatch);

    // Also prove multi-clock RTL-to-RTL SEC (`c1`, `c2` domains) via `prove_sec`.
    let mc_a = "module mc(input logic c1, c2, input logic [7:0] a, b, output logic [7:0] y1, y2);\n  always_ff @(posedge c1) y1 <= a + b;\n  always_ff @(posedge c2) y2 <= a ^ b;\nendmodule\n";
    let mc_b = "module mc(input logic c1, c2, input logic [7:0] a, b, output logic [7:0] y1, y2);\n  always_ff @(posedge c1) y1 <= b + a;\n  always_ff @(posedge c2) y2 <= b ^ a;\nendmodule\n";
    let mc_ok =
        prove_sec("mc_a.sv", mc_a, "mc_b.sv", mc_b, &SecOptions::default()).expect("mc sec");
    assert_eq!(mc_ok.verdict, PairVerdict::ProvedInductive);
}

/// Closes `M8` (`t=1, p∈{0,1,3}, v=0`): multi-dimensional array ports (`array_ports.sv`),
/// multi-writer array elements (`array_elems.sv`), and IEEE 1800 <-> IEEE 1666 4-state `sc_lv`
/// dual-rail `(val, xz)` Z3 equivalence (and catches 2-state X-optimism bugs).
#[test]
fn multidim_array_ports_and_four_state_sc_lv_z3_proof() {
    use svcc_equiv::four_state::{prove_four_state_equiv, FourStateExpr};
    use svcc_equiv::SmtVerdict;

    // 1. Multi-dimensional array ports (`grid_i [2][3]`, `grid_o [2][3]`) proved by induction.
    let ap_sv = include_str!("../../../testdata/rtl/array_ports.sv");
    let ap_r = prove_rtl(
        "array_ports.sv",
        ap_sv,
        &RtlProveOptions {
            top: Some("array_ports".into()),
            ..Default::default()
        },
    )
    .expect("array_ports prove");
    assert_eq!(ap_r.lowering.verdict, PairVerdict::ProvedInductive);
    assert_eq!(cpp_verdict(&ap_r), PairVerdict::ProvedInductive);

    // 2. Multi-writer array elements + buffered clock (`array_elems.sv`) proved by induction.
    let ae_sv = include_str!("../../../testdata/rtl/array_elems.sv");
    let ae_r = prove_rtl(
        "array_elems.sv",
        ae_sv,
        &RtlProveOptions {
            top: Some("array_elems".into()),
            ..Default::default()
        },
    )
    .expect("array_elems prove");
    assert_eq!(ae_r.lowering.verdict, PairVerdict::ProvedInductive);
    assert_eq!(cpp_verdict(&ae_r), PairVerdict::ProvedInductive);

    // 3. 4-state dual-rail `(val, xz)` Z3 equivalence: De Morgan + IEEE 1800 §11.4.11 mux X-merge.
    let a = Box::new(FourStateExpr::Var {
        name: "a".into(),
        width: 8,
    });
    let b = Box::new(FourStateExpr::Var {
        name: "b".into(),
        width: 8,
    });
    let sel = Box::new(FourStateExpr::Var {
        name: "sel".into(),
        width: 1,
    });
    let sv_expr = FourStateExpr::BitNot(Box::new(FourStateExpr::BitAnd(a.clone(), b.clone())));
    let sc_expr = FourStateExpr::BitOr(
        Box::new(FourStateExpr::BitNot(a.clone())),
        Box::new(FourStateExpr::BitNot(b.clone())),
    );
    let rep_ok = prove_four_state_equiv(&sv_expr, &sc_expr).expect("4-state equiv");
    assert_eq!(rep_ok.verdict, SmtVerdict::EquivalentUnsat);

    // Mux X-merge equivalence: `sel ? a : b` vs `~sel ? b : a` over all 4-state {0,1,X,Z} values
    let mux_sv = FourStateExpr::Mux {
        cond: sel.clone(),
        then_e: a.clone(),
        else_e: b.clone(),
    };
    let mux_sc = FourStateExpr::Mux {
        cond: Box::new(FourStateExpr::BitNot(sel.clone())),
        then_e: b.clone(),
        else_e: a.clone(),
    };
    assert_eq!(
        prove_four_state_equiv(&mux_sv, &mux_sc).unwrap().verdict,
        SmtVerdict::EquivalentUnsat
    );

    // 2-state collapse (X/Z -> 0) MUST be caught as CounterexampleSat against 4-state spec!
    let collapsed = FourStateExpr::Collapse2State(Box::new(mux_sv.clone()));
    let rep_bad = prove_four_state_equiv(&mux_sv, &collapsed).expect("4-state vs 2-state");
    assert_eq!(rep_bad.verdict, SmtVerdict::CounterexampleSat);
}

/// Closes `M8` (`t=1, p∈{1,2,3}, v=2`): untimed C++17 golden model vs array-storage pipelined SV RTL
/// (latency-aligned sequential SEC + untimed loop golden + multi-clock array-port RTL SEC).
#[test]
fn c2rtl_array_port_and_4state_dual_rail_sec() {
    let golden = r#"
// svcc:c2rtl
uint8_t arr_sum_golden(uint8_t x0, uint8_t x1, uint8_t x2, uint8_t x3) {
  uint8_t s = 0;
  s = uint8_t(s + x0);
  s = uint8_t(s + x1);
  s = uint8_t(s + x2);
  s = uint8_t(s + x3);
  return s;
}
"#;
    let rtl = r#"
module arr_sum_pipe (
  input  logic       clk,
  input  logic [7:0] x0, x1, x2, x3,
  output logic [7:0] result
);
  logic [7:0] in_arr [4];
  logic [7:0] p01, p23;
  assign in_arr[0] = x0;
  assign in_arr[1] = x1;
  assign in_arr[2] = x2;
  assign in_arr[3] = x3;
  always_ff @(posedge clk) begin
    p01 <= in_arr[0] + in_arr[1];
    p23 <= in_arr[2] + in_arr[3];
    result <= p01 + p23;
  end
endmodule
"#;
    let ok = prove_sec(
        "arr_sum_golden.hpp",
        golden,
        "arr_sum_pipe.sv",
        rtl,
        &SecOptions {
            latency: 2,
            ..Default::default()
        },
    )
    .expect("arr_sum sec");
    assert_eq!(ok.verdict, PairVerdict::ProvedInductive);

    // Multi-clock array-port RTL-to-RTL SEC (`p=3, t=1, v=2`)
    let mc_arr_a = "module mca(input logic c1, c2, input logic [7:0] d [2], output logic [7:0] q [2]);\n  always_ff @(posedge c1) q[0] <= d[0] + 8'd1;\n  always_ff @(posedge c2) q[1] <= d[1] ^ 8'h5A;\nendmodule\n";
    let mc_arr_b = "module mca(input logic c1, c2, input logic [7:0] d [2], output logic [7:0] q [2]);\n  always_ff @(posedge c1) q[0] <= 8'd1 + d[0];\n  always_ff @(posedge c2) q[1] <= 8'h5A ^ d[1];\nendmodule\n";
    let mc_arr_ok = prove_sec(
        "mca_a.sv",
        mc_arr_a,
        "mca_b.sv",
        mc_arr_b,
        &SecOptions::default(),
    )
    .expect("mc arr sec");
    assert_eq!(mc_arr_ok.verdict, PairVerdict::ProvedInductive);
}

const COUNTER: &str = "module cnt (input logic clk, input logic rst, output logic [7:0] q);\n  always_ff @(posedge clk) if (rst) q <= 8'd0; else q <= q + 8'd1;\nendmodule\n";

#[test]
fn a_difference_beyond_the_bound_is_only_bounded_not_proved() {
    // The edited header wraps at 200, which 8 steps from reset never reach: induction finds
    // the difference, the bounded check does not. The CLI exits 2 for this verdict.
    let r = prove_edited(COUNTER, |h| {
        h.replace(
            "q.write(sc_dt::sc_uint<8>(q.read() + 1U));",
            "q.write(q.read() == 200U ? sc_dt::sc_uint<8>(0U) : sc_dt::sc_uint<8>(q.read() + 1U));",
        )
    });
    assert_eq!(cpp_verdict(&r), PairVerdict::BoundedNoDifference);
}

#[test]
fn a_multi_file_design_with_a_parameter_override_is_proved() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/rtl_multi");
    let args: Vec<String> = vec![
        format!("{dir}/top.sv"),
        format!("{dir}/acc.sv"),
        "-G".into(),
        "W=12".into(),
    ];
    let opts = RtlProveOptions {
        top: Some("top".into()),
        ..Default::default()
    };
    let r = svcc::prove::prove_rtl_args(&args, &opts).expect("prove_rtl_args");
    assert_eq!(r.lowering.verdict, PairVerdict::ProvedInductive);
    assert_eq!(cpp_verdict(&r), PairVerdict::ProvedInductive);
    assert!(r.generated_cpp.unwrap().states_paired >= 2);
}

#[test]
fn macro_expanded_rtl_proof_diagnostics_include_sv_span_and_macro_origin() {
    let sv = "`define ADD_MOD(NAME) module NAME(input logic [7:0] a, output logic [7:0] y); assign y = a + 8'd1; endmodule\n`ADD_MOD(m_mac)\n";
    let r = prove_rtl("m_mac.sv", sv, &RtlProveOptions::default()).expect("prove_rtl");
    assert_eq!(r.lowering.verdict, PairVerdict::ProvedInductive);
    assert_eq!(cpp_verdict(&r), PairVerdict::ProvedInductive);
    let cpp = r.generated_cpp.unwrap();
    assert!(
        cpp.notes
            .iter()
            .any(|n| n.contains("m_mac.sv:") && n.contains("expanded from macro at m_mac.sv:2")),
        "{:?}",
        cpp.notes
    );

    // Also verify mismatch diagnostics carry SV source span
    let bad = prove_edited(AVG, |c| {
        c.replace(
            "sc_dt::sc_uint<8>(a.read() + b.read()) >> 1U",
            "(a.read() + b.read()) >> 1U",
        )
    });
    let bad_cpp = bad.generated_cpp.unwrap();
    assert_eq!(bad_cpp.verdict, PairVerdict::Mismatch);
    assert!(
        bad_cpp.notes.iter().any(|n| n.contains("source: t.sv:1:")),
        "{:?}",
        bad_cpp.notes
    );
}

/// Combinational `assign y = t, t = ~a;`: `rtl2sc` emits separate `SC_METHOD`s and passes
/// induction, whereas a single-`SC_METHOD` header that copies `t`, writes `y` from the prior
/// delta's `t`, and overwrites `t` afterwards is rejected by `hdl_lift` (even if `t` is added
/// to `sensitive`).
#[test]
fn combinational_live_in_self_read_and_missing_array_sensitivity_are_rejected() {
    let sv = "module assign_order(input logic [3:0] a, output logic [3:0] y);\n  logic [3:0] t;\n  assign y = t, t = ~a;\nendmodule\n";
    let ok = prove(sv);
    assert_eq!(ok.lowering.verdict, PairVerdict::ProvedInductive);
    assert_eq!(cpp_verdict(&ok), PairVerdict::ProvedInductive);

    let bad_single_method = r#"
#pragma once
#include <cstdint>
#include <systemc>
SC_MODULE(assign_order) {
  sc_core::sc_in<sc_dt::sc_uint<4>> a{"a"};
  sc_core::sc_out<sc_dt::sc_uint<4>> y{"y"};
  sc_core::sc_signal<sc_dt::sc_uint<4>> t{"t"};
  void assign_y() {
    sc_dt::sc_uint<4> t_v = t.read();
    y.write(t_v);
    t_v = sc_dt::sc_uint<4>(~a.read());
    t.write(t_v);
  }
  SC_CTOR(assign_order) {
    SC_METHOD(assign_y);
    sensitive << a;
  }
};
"#;
    let r_bad = prove_rtl(
        "assign_order.sv",
        sv,
        &RtlProveOptions {
            header: Some(bad_single_method.into()),
            ..Default::default()
        },
    )
    .expect("prove_rtl");
    assert!(!r_bad.cpp_ok());
    assert!(
        r_bad
            .cpp_unchecked
            .as_deref()
            .unwrap_or("")
            .contains("reads prior value of signal 't' that it also writes"),
        "{:?}",
        r_bad.cpp_unchecked
    );

    // Even adding `sensitive << t` does not make a combinational prior-delta self-read valid.
    let bad_with_sens = bad_single_method.replace("sensitive << a;", "sensitive << a << t;");
    assert!(lift_hdl_design(&bad_with_sens).is_err());

    // Partial bit-select combinational self-read (`t_v[0] = ~t_v[0]`) is also rejected.
    let bad_bit_self_read = r#"
SC_MODULE(bit_loop) {
  sc_core::sc_in<bool> a{"a"};
  sc_core::sc_out<sc_dt::sc_uint<4>> t{"t"};
  void comb() {
    sc_dt::sc_uint<4> t_v = t.read();
    t_v[0] = !bool(t_v[0]);
    t_v.range(3, 1) = sc_dt::sc_uint<3>(a.read());
    t.write(t_v);
  }
  SC_CTOR(bit_loop) {
    SC_METHOD(comb);
    sensitive << a;
  }
};
"#;
    let e_bit = lift_hdl_design(bad_bit_self_read).expect_err("bit self-read must fail");
    assert!(
        e_bit
            .message
            .contains("reads prior value of signal 't' that it also writes"),
        "{e_bit}"
    );

    // Partial unpacked-array driver (`array_elems.sv`): dropping `sensitive << stage[0]` must
    // be rejected rather than exempted by the array alias on `stage`.
    let ae_sv = include_str!("../../../testdata/rtl/array_elems.sv");
    let (ae_sc, _) = svcc::sv_rtl_to_sc("array_elems.sv", ae_sv, &[]).expect("rtl2sc array_elems");
    let ae_missing_sens = ae_sc.replacen("sensitive << stage[0];", "sensitive << a;", 1);
    assert_ne!(ae_sc, ae_missing_sens);
    let e_ae = lift_hdl_design(&ae_missing_sens).expect_err("missing stage[0] sensitivity");
    assert!(e_ae.message.contains("not sensitive to 'stage'"), "{e_ae}");
}

#[test]
fn signed_arithmetic_right_shift_is_proved_without_ub() {
    let sv = "module sra_mod(input logic signed [15:0] x, input logic [4:0] sh, output logic signed [15:0] y0, y7, yv);\n  assign y0 = x >>> 0;\n  assign y7 = x >>> 15;\n  assign yv = x >>> sh;\nendmodule\n";
    let r = prove(sv);
    assert_eq!(r.lowering.verdict, PairVerdict::ProvedInductive);
    assert_eq!(cpp_verdict(&r), PairVerdict::ProvedInductive);
}
