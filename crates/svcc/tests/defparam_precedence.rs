//! IEEE 1800-2023 §23.10.1–§23.10.4 (`SV-23.10-DEFPARAM-PRECEDENCE`):
//! Parameter elaboration order, `defparam` vs. `#(...)` override precedence,
//! multi-level hierarchy `defparam`, generate-scoped `defparam`, and
//! cross-hierarchy `localparam` evaluation in SV-to-SystemC lowering.

use svcc::prove::{prove_rtl, RtlProveOptions};
use svcc_equiv::pair::PairVerdict;
use svcc_front_sv::hdl_lower::{lower_hdl_design, lower_hdl_design_with_policy};
use svcc_svlang::edition::{EditionPolicy, LrmFeature};

fn prove_and_emit(filename: &str, sv: &str, top: &str) -> String {
    let (sc_code, design) = svcc::sv_rtl_to_sc(filename, sv, &[top.to_string()])
        .unwrap_or_else(|e| panic!("{filename}: sv_rtl_to_sc failed: {e}"));
    assert_eq!(design.tops, vec![top.to_string()]);
    let rep = prove_rtl(
        filename,
        sv,
        &RtlProveOptions {
            top: Some(top.to_string()),
            ..RtlProveOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("{filename}: prove_rtl failed: {e}"));
    assert_eq!(
        rep.lowering.verdict,
        PairVerdict::ProvedInductive,
        "{filename}: lowering equivalence failed: {rep:?}"
    );
    assert_eq!(
        rep.generated_cpp.as_ref().map(|r| r.verdict),
        Some(PairVerdict::ProvedInductive),
        "{filename}: generated C++ equivalence failed: {rep:?}"
    );
    sc_code
}

/// IEEE 1800-2023 §23.10.4: `defparam` overrides both named and positional
/// `#(...)` instantiation parameter overrides, preserves parameter elaboration
/// order for dependent parameters/`localparam`s, and lowers dependent port and
/// signal widths cleanly into SystemC.
#[test]
fn defparam_overrides_hash_param_and_dependent_localparam() {
    let sv = r#"
module leaf #(
    parameter int W = 4,
    parameter int BASE = 1,
    parameter int DERIVED = BASE * 3
) (
    input  logic [W-1:0] a,
    output logic [W-1:0] y
);
    localparam int EFF_BIAS = DERIVED + W;
    localparam int WIDE_W   = W + 2;
    logic [WIDE_W-1:0] ext_val;
    assign ext_val = {{2{1'b0}}, a} + WIDE_W'(EFF_BIAS);
    assign y = ext_val[W-1:0];
endmodule

module top_defparam_prec (
    input  logic [7:0] a8,
    input  logic [5:0] a6,
    output logic [7:0] y_named,
    output logic [5:0] y_pos
);
    // Named #(...) overridden by defparam (W=8, BASE=5 => DERIVED=15, EFF_BIAS=23, WIDE_W=10)
    leaf #(.W(4), .BASE(2)) u_named (.a(a8), .y(y_named));
    defparam u_named.W = 8;
    defparam u_named.BASE = 5;

    // Positional #(...) overridden by defparam (W=6 preserved, BASE=4 => DERIVED=12, EFF_BIAS=18, WIDE_W=8)
    leaf #(6, 2) u_pos (.a(a6), .y(y_pos));
    defparam u_pos.BASE = 4;
endmodule
"#;
    let sc = prove_and_emit("defparam_prec.sv", sv, "top_defparam_prec");
    assert!(
        sc.contains("sc_dt::sc_uint<10>"),
        "expected WIDE_W=10:\n{sc}"
    );
    assert!(sc.contains("23U"), "expected EFF_BIAS=23:\n{sc}");
    assert!(sc.contains("18U"), "expected EFF_BIAS=18:\n{sc}");

    // Disabling SV2005_DEFPARAM in EditionPolicy rejects defparam fail-closed.
    let no_dp = EditionPolicy::all().disable_feature(LrmFeature::SV2005_DEFPARAM);
    let err =
        lower_hdl_design_with_policy("defparam_prec.sv", sv, &["top_defparam_prec".into()], no_dp)
            .expect_err("SV2005_DEFPARAM disabled must reject defparam");
    assert!(err.message.contains("defparam"), "{err}");
}

/// Multi-level hierarchy `defparam`: two sibling instances of `mid` share the
/// exact same own `#(...)` parameters, while a hierarchical `defparam` targets
/// only `u_m1.u_leaf.BIAS`. Lowering must specialize `mid` separately so `u_m0`
/// and `u_m1` do not alias each other's child parameterization or child
/// `localparam` reads.
#[test]
fn multilevel_defparam_distinguishes_parent_specializations() {
    let sv = r#"
module leaf #(
    parameter int W = 8,
    parameter int BIAS = 1
) (
    input  logic [W-1:0] a,
    output logic [W-1:0] y
);
    localparam int EFF = (BIAS * 2) + 1;
    assign y = a + W'(EFF);
endmodule

module mid #(
    parameter int W = 8
) (
    input  logic [W-1:0] a,
    output logic [W-1:0] y,
    output logic [W-1:0] lp_obs
);
    leaf #(.W(W), .BIAS(2)) u_leaf (.a(a), .y(y));
    assign lp_obs = W'(u_leaf.EFF);
endmodule

module top_multilevel_defparam (
    input  logic [7:0] a,
    output logic [7:0] y0,
    output logic [7:0] y1,
    output logic [7:0] lp0,
    output logic [7:0] lp1
);
    mid #(.W(8)) u_m0 (.a(a), .y(y0), .lp_obs(lp0));
    mid #(.W(8)) u_m1 (.a(a), .y(y1), .lp_obs(lp1));
    defparam u_m1.u_leaf.BIAS = 10;
endmodule
"#;
    let sc = prove_and_emit("multilevel_defparam.sv", sv, "top_multilevel_defparam");
    // u_m0.u_leaf: BIAS=2 => EFF=5; u_m1.u_leaf: BIAS=10 => EFF=21.
    assert!(sc.contains("SC_MODULE(mid)"), "expected mid module:\n{sc}");
    assert!(
        sc.contains("SC_MODULE(mid_p1)"),
        "expected distinct specialization mid_p1 for u_m1:\n{sc}"
    );
    assert!(sc.contains("5U"), "expected u_m0 EFF=5:\n{sc}");
    assert!(sc.contains("21U"), "expected u_m1 EFF=21:\n{sc}");
}

/// Cross-hierarchy `localparam` evaluation (both downward `g_lane[i].u_lane.SCALE`
/// and upward `cluster.CLUSTER_LP` across distinct parent parameterizations) and
/// generate-scoped `defparam`.
#[test]
fn cross_hierarchy_localparam_and_generate_defparam() {
    let sv = r#"
module lane #(
    parameter int W = 8,
    parameter int BASE = 1
) (
    input  logic [W-1:0] din,
    output logic [W-1:0] dout
);
    localparam int SCALE = BASE * 3;
    assign dout = din + W'(SCALE);
endmodule

module leaf_up (
    input  logic [7:0] din,
    output logic [7:0] dout
);
    // Upward cross-hierarchy localparam reference into enclosing cluster.
    assign dout = din + 8'(cluster.CLUSTER_LP);
endmodule

module cluster #(
    parameter int SEED = 1
) (
    input  logic [7:0] din,
    output logic [7:0] dout
);
    localparam int CLUSTER_LP = SEED * 5;
    leaf_up u_up (.din(din), .dout(dout));
endmodule

module top_cross_hier_lp (
    input  logic [7:0] din,
    output logic [7:0] lane0_y,
    output logic [7:0] lane1_y,
    output logic [7:0] cl0_y,
    output logic [7:0] cl1_y,
    output logic [7:0] sum_scale
);
    logic [7:0] lane_y [2];
    assign lane0_y = lane_y[0];
    assign lane1_y = lane_y[1];

    for (genvar i = 0; i < 2; i++) begin : g_lane
        lane #(.W(8), .BASE(i + 1)) u_lane (
            .din(din),
            .dout(lane_y[i])
        );
        // Generate-scoped defparam on sibling instance inside g_lane:
        // overrides BASE to 4 (i=0) and 7 (i=1) before outer defparam override.
        defparam u_lane.BASE = (i == 0) ? 4 : 7;
    end

    cluster #(.SEED(2)) u_c0 (.din(din), .dout(cl0_y));
    cluster #(.SEED(2)) u_c1 (.din(din), .dout(cl1_y));
    // defparam overrides SEED on u_c1 only (CLUSTER_LP: 10 vs 30), and leaf_up
    // reads cluster.CLUSTER_LP upward without any own parameters.
    defparam u_c1.SEED = 6;

    // Cross-hierarchy localparam reads after defparam elaboration:
    // g_lane[0].u_lane.SCALE = 4 * 3 = 12
    // g_lane[1].u_lane.SCALE = 7 * 3 = 21
    // u_c0.CLUSTER_LP = 10, u_c1.CLUSTER_LP = 30 => total = 73
    assign sum_scale = 8'(
        g_lane[0].u_lane.SCALE
      + g_lane[1].u_lane.SCALE
      + u_c0.CLUSTER_LP
      + u_c1.CLUSTER_LP
    );
endmodule
"#;
    let design = lower_hdl_design("cross_hier_lp.sv", sv, &["top_cross_hier_lp".into()])
        .expect("lower cross-hierarchy localparam design");
    assert_eq!(design.tops, vec!["top_cross_hier_lp".to_string()]);
    let sc = prove_and_emit("cross_hier_lp.sv", sv, "top_cross_hier_lp");
    assert!(sc.contains("12U"), "expected lane0 SCALE=12:\n{sc}");
    assert!(sc.contains("21U"), "expected lane1 SCALE=21:\n{sc}");
    assert!(sc.contains("10U"), "expected u_c0 CLUSTER_LP=10:\n{sc}");
    assert!(sc.contains("30U"), "expected u_c1 CLUSTER_LP=30:\n{sc}");
    assert!(sc.contains("73U"), "expected sum_scale=73:\n{sc}");
    assert!(
        sc.contains("SC_MODULE(leaf_up)") && sc.contains("SC_MODULE(leaf_up_p1)"),
        "expected distinct leaf_up specializations for differing upward cluster.CLUSTER_LP:\n{sc}"
    );
}

/// Body-declared `parameter` overridden by `defparam`, outer `defparam`
/// targeting an instance inside a `for` generate block, and `-G` CLI top-level
/// parameter feeding a hierarchical `defparam` expression.
#[test]
fn body_param_outer_generate_defparam_and_cli_param() {
    let sv = r#"
module body_leaf (
    input  logic [7:0] a,
    output logic [7:0] y
);
    parameter int OFF = 1;
    localparam int EFF_OFF = OFF + 2;
    assign y = a + 8'(EFF_OFF);
endmodule

module top_body_gen_dp #(
    parameter int TOP_K = 3
) (
    input  logic [7:0] a,
    output logic [7:0] y0,
    output logic [7:0] y1
);
    logic [7:0] lane_y [2];
    assign y0 = lane_y[0];
    assign y1 = lane_y[1];

    for (genvar i = 0; i < 2; i++) begin : g_row
        body_leaf u_leaf (.a(a), .y(lane_y[i]));
    end

    defparam g_row[0].u_leaf.OFF = TOP_K + 4;
    defparam g_row[1].u_leaf.OFF = TOP_K * 3;
endmodule
"#;
    // Default TOP_K=3 => g_row[0]: OFF=7, EFF_OFF=9; g_row[1]: OFF=9, EFF_OFF=11.
    let sc_def = prove_and_emit("body_gen_dp.sv", sv, "top_body_gen_dp");
    assert!(sc_def.contains("9U"), "expected EFF_OFF=9:\n{sc_def}");
    assert!(sc_def.contains("11U"), "expected EFF_OFF=11:\n{sc_def}");

    // With -G TOP_K=5 => g_row[0]: OFF=9, EFF_OFF=11; g_row[1]: OFF=15, EFF_OFF=17.
    let dir = std::env::temp_dir().join(format!("svcc-defparam-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    let sv_path = dir.join("body_gen_dp.sv");
    std::fs::write(&sv_path, sv).expect("write");
    let args = vec![
        sv_path.display().to_string(),
        "-G".into(),
        "TOP_K=5".into(),
        "-top".into(),
        "top_body_gen_dp".into(),
    ];
    let (sc_cli, design) = svcc::sv_rtl_args_to_sc(&args).expect("sv_rtl_args_to_sc");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(design.tops, vec!["top_body_gen_dp".to_string()]);
    assert!(
        sc_cli.contains("11U") && sc_cli.contains("17U"),
        "expected EFF_OFF=11 and 17 with -G TOP_K=5:\n{sc_cli}"
    );
}
