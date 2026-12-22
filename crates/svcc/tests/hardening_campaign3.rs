//! Campaign 3 adversarial regression suite covering all 10 findings + 3 bonus findings
//! from the `svcc` red-team hardening audit. Every test is designed to fail before its
//! corresponding fix and pass after.

use svcc::cosim::{harness_source, CosimOptions};
use svcc::prove::{prove_rtl, prove_sec, RtlProveOptions, SecOptions};
use svcc::upf::{prove_upf_str, UpfProveOptions};
use svcc_emit_sc::hdl_emit::{emit_hdl_design, emit_verilator_bridge};
use svcc_emit_sc::ScEmitter;
use svcc_emit_sv::hdl_emit::emit_hdl_design_sv;
use svcc_equiv::pair::{prove_btor2_pair, PairOptions, PairSide, PairVerdict};
use svcc_equiv::sec::sv_to_btor2;
use svcc_equiv::upf_miter::{prove_isolation_non_interference, UpfCheckVerdict};
use svcc_equiv::{
    build_smtlib2_crv_miter, prove_class_equivalence, prove_sva_pair_equivalence, SmtVerdict,
};
use svcc_front_sv::hdl_lower::lower_hdl_design;
use svcc_ir::hdl::{
    BinOp, Design, Dir, Expr, LvBase, Lval, Module, Port, ProcKind, Process, Signal, Stmt, Ty,
};
use svcc_ir::{
    BackendEmitter, ClassDecl, ConstraintBlock, ConstraintClause, CrvArena, CrvBinaryOp, CrvExpr,
    FieldDecl, FieldOps, IrModule, IrType, OwnershipMode, SvaPropertyDecl, UvmRole,
};

fn cpp_verdict(r: &svcc::prove::RtlProveReport) -> PairVerdict {
    match &r.generated_cpp {
        Some(p) => p.verdict,
        None => panic!("generated C++ not checked: {:?}", r.cpp_unchecked),
    }
}

// ---------------------------------------------------------------------------
// Finding 1 [CRITICAL]: `rtl-prove` vacuous false PASS via unchecked spec constraints
// ---------------------------------------------------------------------------

#[test]
fn f01_rtl_prove_rejects_vacuous_spec_assume_and_unsat_btor2_constraints() {
    // Part A: SV module with an unsatisfiable `assume (...)` must NOT compile that assumption
    // into a Btor2 `constraint` on `spec`, so a broken SystemC implementation is caught.
    let sv = r#"
module vacuous_pass(
    input  logic       clk,
    input  logic [7:0] a,
    output logic [7:0] y
);
    always_ff @(posedge clk) begin
        assume (a == 8'h00 && a == 8'hFF);
        y <= a + 8'd1;
    end
endmodule
"#;
    let btor = sv_to_btor2(sv, "vacuous_pass.sv", "vacuous_pass").expect("sv_to_btor2");
    assert!(
        !btor.btor2.lines().any(|l| l.contains(" constraint ")),
        "user SV `assume` must not emit Btor2 `constraint` lines in SEC spec:\n{}",
        btor.btor2
    );

    let ok = prove_rtl("vacuous_pass.sv", sv, &RtlProveOptions::default()).expect("prove_rtl ok");
    assert_eq!(ok.lowering.verdict, PairVerdict::ProvedInductive);
    assert_eq!(cpp_verdict(&ok), PairVerdict::ProvedInductive);

    let (code, _) = svcc::sv_rtl_to_sc("vacuous_pass.sv", sv, &[]).expect("rtl2sc");
    let broken = code.replace("+ 1U", "+ 2U");
    assert_ne!(
        code, broken,
        "mutation must modify generated header:\n{code}"
    );
    let bad = prove_rtl(
        "vacuous_pass.sv",
        sv,
        &RtlProveOptions {
            header: Some(broken),
            ..Default::default()
        },
    )
    .expect("prove_rtl broken");
    assert_eq!(
        cpp_verdict(&bad),
        PairVerdict::Mismatch,
        "unsatisfiable SV `assume` must never mask a broken C++ implementation"
    );

    // Part B: Direct Btor2 equivalence check with an unsatisfiable `constraint 0` on `spec`
    // must fail closed (`Inconclusive` with vacuity note), never `ProvedInductive`.
    let spec_btor = "\
1 sort bitvec 1
2 sort bitvec 8
3 input 2 top.a
4 constd 2 1
5 add 2 3 4
6 output 5 top.y
7 zero 1
8 constraint 7
";
    let imp_btor = "\
1 sort bitvec 1
2 sort bitvec 8
3 input 2 top.a
4 constd 2 2
5 add 2 3 4
6 output 5 top.y
";
    let outs = vec![("y".to_string(), "top.y".to_string())];
    let rep = prove_btor2_pair(
        &PairSide {
            btor2: spec_btor,
            top: "top",
            outputs: &outs,
        },
        &PairSide {
            btor2: imp_btor,
            top: "top",
            outputs: &outs,
        },
        &["y".to_string()],
        &PairOptions::default(),
    )
    .expect("prove_btor2_pair");
    assert_eq!(
        rep.verdict,
        PairVerdict::Inconclusive,
        "unsatisfiable Btor2 constraints must be rejected as vacuous, got {:?} ({:?})",
        rep.verdict,
        rep.notes
    );
    assert!(
        rep.notes.iter().any(|n| n.contains("vacuous")),
        "expected vacuity note, got {:?}",
        rep.notes
    );
}

// ---------------------------------------------------------------------------
// Finding 2 [CRITICAL]: UPF isolation single-step blind spot, array outputs,
// empty diffs, and vacuous isolation condition
// ---------------------------------------------------------------------------

#[test]
fn f02_upf_isolation_catches_seq_leak_array_output_empty_diffs_and_vacuous_cond() {
    // Part A: Sequential leakage into an always-on FF (unobservable on cycle 0, visible on cycle 1).
    let sv_seq = r#"
module pd_child(input logic a, output logic leak);
    assign leak = a;
endmodule

module top_seq_leak(
    input  logic clk,
    input  logic iso_en,
    input  logic pwr_en,
    input  logic a,
    output logic q
);
    logic unisolated_net;
    pd_child u_pd(.a(a), .leak(unisolated_net));
    always_ff @(posedge clk) q <= unisolated_net;
endmodule
"#;
    let upf_uniso = r#"
upf_version 3.1
set_design_top top_seq_leak
create_supply_port VDD_AON -direction in
create_supply_port VSS -direction in
add_port_state VDD_AON -state {ON 0.90}
add_port_state VSS -state {GND 0.0}
create_supply_set SS_AON -function {power VDD_AON} -function {ground VSS}
create_supply_set SS_PD  -function {power VDD_PD}  -function {ground VSS}
create_power_domain PD_AON -include_scope -supply {primary SS_AON}
create_power_domain PD_SUB -elements {u_pd} -supply {primary SS_PD}
create_power_switch SW_PD -domain PD_SUB \
    -input_supply_port {vin VDD_AON} \
    -output_supply_port {vout VDD_PD} \
    -control_port {en pwr_en} \
    -on_state {ON vin {en}}
"#;
    let leak_rep = prove_upf_str(
        "top_seq_leak.sv",
        sv_seq,
        upf_uniso,
        None,
        &UpfProveOptions::default(),
    )
    .expect("upf seq leak");
    assert_eq!(
        leak_rep.isolation_non_interference[0].verdict,
        UpfCheckVerdict::CounterexampleSat,
        "unisolated leakage into an always-on FF must be caught"
    );

    let upf_iso = format!(
        "{upf_uniso}\nset_isolation ISO_PD -domain PD_SUB -isolation_supply_set SS_AON -clamp_value 0 -elements {{unisolated_net}} -isolation_signal iso_en -isolation_sense high\n"
    );
    let safe_rep = prove_upf_str(
        "top_seq_leak.sv",
        sv_seq,
        &upf_iso,
        None,
        &UpfProveOptions::default(),
    )
    .expect("upf seq isolated");
    assert_eq!(
        safe_rep.isolation_non_interference[0].verdict,
        UpfCheckVerdict::ProvedUnsat,
        "properly isolated signal feeding always-on FF must prove non-interference"
    );

    // Part B: Unpacked array functional output must not be dropped by `p.dims.is_empty()`.
    let sv_arr = r#"
module pd_arr_child(input logic [7:0] d, output logic [7:0] y);
    assign y = d;
endmodule

module top_arr_leak(
    input  logic       iso_en,
    input  logic       pwr_en,
    input  logic [7:0] d,
    output logic [7:0] out_arr [0:1]
);
    logic [7:0] w;
    pd_arr_child u_pd(.d(d), .y(w));
    always_comb begin
        out_arr[0] = w;
        out_arr[1] = 8'h55;
    end
endmodule
"#;
    let upf_arr_uniso = upf_uniso.replace("top_seq_leak", "top_arr_leak");
    let arr_leak = prove_upf_str(
        "top_arr_leak.sv",
        sv_arr,
        &upf_arr_uniso,
        None,
        &UpfProveOptions::default(),
    )
    .expect("upf arr leak");
    assert_eq!(
        arr_leak.isolation_non_interference[0].verdict,
        UpfCheckVerdict::CounterexampleSat,
        "unisolated leakage through an unpacked-array output must be caught"
    );

    let upf_arr_iso = format!(
        "{upf_arr_uniso}\nset_isolation ISO_ARR -domain PD_SUB -isolation_supply_set SS_AON -clamp_value 0 -elements {{w}} -isolation_signal iso_en -isolation_sense high\n"
    );
    let arr_safe = prove_upf_str(
        "top_arr_leak.sv",
        sv_arr,
        &upf_arr_iso,
        None,
        &UpfProveOptions::default(),
    )
    .expect("upf arr safe");
    assert_eq!(
        arr_safe.isolation_non_interference[0].verdict,
        UpfCheckVerdict::ProvedUnsat,
        "isolated unpacked-array output must prove non-interference"
    );

    // Part C & D: Direct `prove_isolation_non_interference` with empty `checked_outputs` or
    // unsatisfiable `upf__off_isolated` condition must return `Inconclusive`, NEVER `ProvedUnsat`.
    let btor_empty = "\
1 sort bitvec 1
2 input 1 top.a
3 one 1
4 output 2 top.y
5 output 3 top.upf__off_isolated_PD
";
    let outs_empty = vec![
        ("y".to_string(), "top.y".to_string()),
        (
            "upf__off_isolated_PD".to_string(),
            "top.upf__off_isolated_PD".to_string(),
        ),
    ];
    let rep_empty = prove_isolation_non_interference(
        &PairSide {
            btor2: btor_empty,
            top: "top",
            outputs: &outs_empty,
        },
        "PD",
        &[],
        &[],
        "upf__off_isolated_PD",
        &[],
        5_000,
    )
    .expect("empty diffs");
    assert_eq!(
        rep_empty.verdict,
        UpfCheckVerdict::Inconclusive,
        "empty checked_outputs must fail closed as Inconclusive, never ProvedUnsat"
    );

    let btor_vac = "\
1 sort bitvec 1
2 input 1 top.a
3 zero 1
4 output 2 top.y
5 output 3 top.upf__off_isolated_PD
";
    let rep_vac = prove_isolation_non_interference(
        &PairSide {
            btor2: btor_vac,
            top: "top",
            outputs: &outs_empty,
        },
        "PD",
        &[],
        &["a".to_string()],
        "upf__off_isolated_PD",
        &["y".to_string()],
        5_000,
    )
    .expect("vacuous cond");
    assert_eq!(
        rep_vac.verdict,
        UpfCheckVerdict::Inconclusive,
        "unsatisfiable off-isolated condition must return Inconclusive, never ProvedUnsat"
    );
    assert!(
        rep_vac.witness.iter().any(|w| w.contains("vacuous")),
        "expected vacuity diagnostic, got {:?}",
        rep_vac.witness
    );
}

// ---------------------------------------------------------------------------
// Finding 3 [CRITICAL]: NBA (`<=`) in combinational blocks + SV emitter downgrade
// ---------------------------------------------------------------------------

#[test]
fn f03_comb_nba_with_self_read_rejected_and_emitters_preserve_semantics() {
    let sv_star = r#"
module comb_nba_bug(
    input  logic [7:0] x,
    output logic [7:0] y
);
    logic [7:0] t;
    always @* begin
        t <= x;
        y = t + 8'd1;
        t <= x + 8'd2;
    end
endmodule
"#;
    let err = lower_hdl_design("comb_nba_bug.sv", sv_star, &[])
        .expect_err("NBA to a signal also read in the same `always @*` must fail closed");
    assert!(
        err.message.contains("nonblocking assignment to 't'"),
        "unexpected error: {err}"
    );

    let sv_comb = sv_star.replace("always @*", "always_comb");
    let err2 = lower_hdl_design("comb_nba_comb.sv", &sv_comb, &[])
        .expect_err("NBA to a signal also read in `always_comb` must fail closed");
    assert!(
        err2.message.contains("nonblocking assignment to 't'"),
        "unexpected error: {err2}"
    );

    // Defense-in-depth on synthetic IR `ProcKind::Comb` containing NBA + read of `t`:
    // 1. `svcc-emit-sc` must keep `t` in `sensitive << ...` so delta updates re-trigger.
    // 2. `svcc-emit-sv` must preserve `<=` instead of silently rewriting to `=`.
    let u8 = Ty::unsigned(8);
    let design = Design {
        modules: vec![Module {
            name: "comb_nba_ir".into(),
            definition: "comb_nba_ir".into(),
            params: Vec::new(),
            ports: vec![
                Port {
                    name: "x".into(),
                    dir: Dir::In,
                    ty: u8,
                    scalar: false,
                    dims: Vec::new(),
                },
                Port {
                    name: "y".into(),
                    dir: Dir::Out,
                    ty: u8,
                    scalar: false,
                    dims: Vec::new(),
                },
            ],
            signals: vec![Signal {
                name: "t".into(),
                ty: u8,
                scalar: false,
                dims: Vec::new(),
                init: None,
            }],
            functions: Vec::new(),
            processes: vec![Process {
                name: "comb_0".into(),
                kind: ProcKind::Comb,
                locals: Vec::new(),
                body: vec![
                    Stmt::Assign {
                        lhs: Lval {
                            base: LvBase::Sig {
                                name: "t".into(),
                                ty: u8,
                            },
                            sel: None,
                        },
                        rhs: Expr::Sig {
                            name: "x".into(),
                            ty: u8,
                        },
                        nonblocking: true,
                    },
                    Stmt::Assign {
                        lhs: Lval {
                            base: LvBase::Sig {
                                name: "y".into(),
                                ty: u8,
                            },
                            sel: None,
                        },
                        rhs: Expr::Binary {
                            op: BinOp::Add,
                            lhs: Box::new(Expr::Sig {
                                name: "t".into(),
                                ty: u8,
                            }),
                            rhs: Box::new(Expr::konst(u8, 1)),
                            ty: u8,
                        },
                        nonblocking: false,
                    },
                ],
                merged_from: 1,
                line: 0,
                column: 0,
                macro_expansion: None,
            }],
            instances: Vec::new(),
            file: String::new(),
            line: 0,
            column: 0,
            macro_expansion: None,
        }],
        tops: vec!["comb_nba_ir".into()],
        notes: Vec::new(),
    };

    let sc = emit_hdl_design(&design).expect("emit sc");
    assert!(
        sc.contains("sensitive << t << x;") || sc.contains("sensitive << x << t;"),
        "combinational NBA target read in same process must remain in SC_METHOD sensitivity:\n{sc}"
    );

    let sv = emit_hdl_design_sv(&design, "").expect("emit sv");
    assert!(
        sv.contains("t <= x;"),
        "SV emitter must preserve `<=` in combinational blocks instead of rewriting to `=`:\n{sv}"
    );
}

// ---------------------------------------------------------------------------
// Finding 4 [CRITICAL]: Dynamic part-select wider than base / wide / unsigned wrap
// ---------------------------------------------------------------------------

#[test]
fn f04_dynamic_part_select_wider_than_base_wide_and_unsigned_wrap() {
    let sv = r#"
module dyn_slice_wider(
    input  logic [3:0]        a,
    input  logic [7:0]        b,
    input  logic signed [7:0] idx,
    input  logic [63:0]       u64,
    output logic [7:0]        y_wider,
    output logic [79:0]       y_wide80,
    output logic [1:0]        y_u64_wrap,
    output logic [7:0]        y_lhs_wrap
);
    assign y_wider    = a[idx +: 8];
    assign y_wide80   = a[idx +: 80];
    assign y_u64_wrap = b[u64 + 64'd4 +: 2];
    always_comb begin
        y_lhs_wrap = b;
        y_lhs_wrap[u64 + 64'd4 +: 2] = 2'b11;
    end
endmodule
"#;
    let rep = prove_rtl("dyn_slice_wider.sv", sv, &RtlProveOptions::default())
        .expect("prove_rtl dyn_slice_wider");
    assert_eq!(rep.lowering.verdict, PairVerdict::ProvedInductive);
    assert_eq!(
        cpp_verdict(&rep),
        PairVerdict::ProvedInductive,
        "dynamic part-selects with W > base.w, W > 64, and unsigned 64-bit lo offset must prove equivalent: {:?}",
        rep.generated_cpp
    );
}

// ---------------------------------------------------------------------------
// Finding 5 [CRITICAL]: Signed 64-bit/32-bit UnOp::Neg and 32-bit int Div/Mod UB
// ---------------------------------------------------------------------------

#[test]
fn f05_signed_64_32_neg_and_int_div_mod_ub_free() {
    let sv = r#"
module signed_ub(
    input  logic signed [63:0] a,
    input  int                 x,
    input  int                 y,
    output logic signed [63:0] neg_a,
    output int                 neg_x,
    output int                 quot,
    output int                 rem
);
    function automatic int sneg(input int p);
        return -p;
    endfunction
    function automatic int sdiv(input int p, input int q);
        return p / q;
    endfunction
    function automatic int smod(input int p, input int q);
        return p % q;
    endfunction
    assign neg_a = -a;
    assign neg_x = sneg(x);
    assign quot  = sdiv(x, y);
    assign rem   = smod(x, y);
endmodule
"#;
    let rep =
        prove_rtl("signed_ub.sv", sv, &RtlProveOptions::default()).expect("prove_rtl signed_ub");
    assert_eq!(rep.lowering.verdict, PairVerdict::ProvedInductive);
    assert_eq!(
        cpp_verdict(&rep),
        PairVerdict::ProvedInductive,
        "64-bit/32-bit signed negation and 32-bit int div/mod must be UB-free: {:?}",
        rep.generated_cpp
    );
}

// ---------------------------------------------------------------------------
// Finding 6 [CRITICAL]: Unhygienic emitter temporaries shadowing user locals/signals
// ---------------------------------------------------------------------------

#[test]
fn f06_hygienic_emitter_temporaries_never_shadow_user_names() {
    let sv = r#"
module shadow_bug(
    input  logic [7:0] sel,
    input  logic [7:0] d,
    input  logic [2:0] pos,
    input  logic [3:0] _b,
    input  logic [3:0] _e,
    input  logic [7:0] svcc_tmp_sel1,
    output logic [7:0] y,
    output logic [7:0] z,
    output logic [127:0] rep_out,
    output logic [7:0] fn_out,
    output int         fn_loop_out
);
    function automatic logic [7:0] id_fn(input logic [7:0] _ret);
        return _ret ^ 8'h5A;
    endfunction

    function automatic int fn_for_ret(input int lim);
        int acc;
        acc = 0;
        for (fn_for_ret = 0; fn_for_ret < 4; fn_for_ret = fn_for_ret + 1) begin
            acc = acc + lim;
        end
        fn_for_ret = acc;
    endfunction

    always_comb begin
        automatic logic [7:0] _sel1 = d;
        automatic logic [7:0] _p1 = d;
        automatic logic [7:0] _s = d;
        automatic logic [7:0] _k = d;
        casez (sel)
            8'b1???_????: y = _sel1 ^ svcc_tmp_sel1;
            default:      y = _p1 ^ _s ^ _k;
        endcase
    end

    always_comb begin
        automatic logic [7:0] _p1 = d;
        automatic logic [7:0] _s = 8'h3C;
        automatic logic [7:0] _k = 8'h0F;
        z = _p1;
        z[pos +: 2] = _s[1:0] ^ _k[1:0];
    end

    always_comb begin
        automatic logic [3:0] _x = _b;
        automatic logic [3:0] _r = _e;
        automatic logic [3:0] _k = d[3:0];
        rep_out = {32{_x ^ _r ^ _k}};
    end

    assign fn_out = id_fn(d);
    assign fn_loop_out = fn_for_ret({24'd0, d});
endmodule
"#;
    let (sc_shadow, _) = svcc::sv_rtl_to_sc("shadow_bug.sv", sv, &[]).expect("rtl2sc shadow_bug");
    assert!(
        sc_shadow.contains("for (svcc_tmp_ret = 0;"),
        "`inline_assigns` in function `for` header must map implicit `_ret` to `svcc_tmp_ret`:\n{sc_shadow}"
    );
    let rep =
        prove_rtl("shadow_bug.sv", sv, &RtlProveOptions::default()).expect("prove_rtl shadow_bug");
    assert_eq!(rep.lowering.verdict, PairVerdict::ProvedInductive);
    assert_eq!(
        cpp_verdict(&rep),
        PairVerdict::ProvedInductive,
        "emitter temporaries must never shadow user variables: {:?}",
        rep.generated_cpp
    );

    // Also verify dynamic `**` lambda temporaries (`svcc_tmp_b`, `svcc_tmp_e`, `svcc_tmp_acc`,
    // `svcc_tmp_base`, `svcc_tmp_exp`) never collide with user signals named `_b`/`_e`/`_acc`/`_base`.
    let sv_pow = r#"
module pow_shadow(
    input  logic [7:0] _b,
    input  logic [7:0] _e,
    input  logic [7:0] _acc,
    input  logic [7:0] _base,
    output logic [7:0] y
);
    assign y = (_b ** _e) ^ _acc ^ _base;
endmodule
"#;
    let (sc_pow, _) = svcc::sv_rtl_to_sc("pow_shadow.sv", sv_pow, &[]).expect("rtl2sc pow_shadow");
    assert!(
        sc_pow.contains("svcc_tmp_b")
            && sc_pow.contains("svcc_tmp_e")
            && sc_pow.contains("svcc_tmp_acc")
            && sc_pow.contains("svcc_tmp_base"),
        "dynamic power lambda must use hygienic svcc_tmp_* temporaries:\n{sc_pow}"
    );
    assert!(
        !sc_pow.contains("const sc_dt::sc_uint<8> _b ="),
        "power lambda must not declare unhygienic `_b`:\n{sc_pow}"
    );
}

// ---------------------------------------------------------------------------
// Finding 7 [CRITICAL]: CRV miter type clobber, unsigned %/>>, SVA max_delay clamp
// ---------------------------------------------------------------------------

#[test]
fn f07_crv_miter_type_mismatch_signed_ops_and_sva_no_clamp() {
    // Part A: CRV miter must reject differing rand field widths/signedness instead of clobbering.
    let mut lhs_arena = CrvArena::new();
    let mut rhs_arena = CrvArena::new();
    let lx = lhs_arena.alloc(CrvExpr::Var("x".into()));
    let lc = lhs_arena.alloc(CrvExpr::Const {
        value: 0,
        width: 8,
        signed: true,
    });
    let lpred = lhs_arena.alloc(CrvExpr::Binary {
        op: CrvBinaryOp::Ge,
        lhs: lx,
        rhs: lc,
    });
    let rx = rhs_arena.alloc(CrvExpr::Var("x".into()));
    let rc = rhs_arena.alloc(CrvExpr::Const {
        value: 0,
        width: 16,
        signed: false,
    });
    let rpred = rhs_arena.alloc(CrvExpr::Binary {
        op: CrvBinaryOp::Ge,
        lhs: rx,
        rhs: rc,
    });

    let make_cls = |width: u32, signed: bool, expr| ClassDecl {
        name: "pkt".into(),
        package_or_namespace: String::new(),
        role: UvmRole::SequenceItem,
        base_class: None,
        item_type: None,
        type_params: Vec::new(),
        implements: Vec::new(),
        registered_callbacks: Vec::new(),
        ownership: OwnershipMode::Unspecified,
        sv_signedness: false,
        needs_value_copy_ctor: false,
        synthesize_field_methods: false,
        reg_width_bits: None,
        ral_map: None,
        subcomponents: Vec::new(),
        fields: vec![FieldDecl {
            name: "x".into(),
            ty: IrType::bitvec(width, signed),
            is_rand: true,
            is_randc: false,
            ops: FieldOps::default(),
            ral_meta: None,
            macro_use: None,
        }],
        constraints: vec![ConstraintBlock {
            name: "c".into(),
            clauses: vec![ConstraintClause {
                expr,
                is_soft: false,
                soft_weight: None,
            }],
        }],
        covergroups: Vec::new(),
        tlm_ports: Vec::new(),
        tlm_connections: Vec::new(),
        methods: Vec::new(),
        provenance: Default::default(),
    };

    let lhs_cls = make_cls(8, true, lpred);
    let rhs_cls = make_cls(16, false, rpred);
    let err = build_smtlib2_crv_miter(&lhs_cls, &lhs_arena, &[], &rhs_cls, &rhs_arena, &[])
        .expect_err("CRV miter must reject rand field width/signedness mismatch");
    assert!(
        err.message.contains("type mismatch"),
        "expected type mismatch error, got: {err}"
    );

    // Part B: Signed `%` and `>>` must emit `bvsrem` and `bvashr` (not `bvurem`/`bvlshr`).
    let mut s_arena = CrvArena::new();
    let vx = s_arena.alloc(CrvExpr::Var("x".into()));
    let c4 = s_arena.alloc(CrvExpr::Const {
        value: 4,
        width: 8,
        signed: true,
    });
    let rem_e = s_arena.alloc(CrvExpr::Binary {
        op: CrvBinaryOp::Rem,
        lhs: vx,
        rhs: c4,
    });
    let neg1 = s_arena.alloc(CrvExpr::Const {
        value: 0xFF,
        width: 8,
        signed: true,
    });
    let c_rem = s_arena.alloc(CrvExpr::Binary {
        op: CrvBinaryOp::Eq,
        lhs: rem_e,
        rhs: neg1,
    });
    let c1 = s_arena.alloc(CrvExpr::Const {
        value: 1,
        width: 8,
        signed: true,
    });
    let shr_e = s_arena.alloc(CrvExpr::Binary {
        op: CrvBinaryOp::Shr,
        lhs: vx,
        rhs: c1,
    });
    let c_shr = s_arena.alloc(CrvExpr::Binary {
        op: CrvBinaryOp::Eq,
        lhs: shr_e,
        rhs: neg1,
    });
    let both = s_arena.alloc(CrvExpr::Binary {
        op: CrvBinaryOp::LogAnd,
        lhs: c_rem,
        rhs: c_shr,
    });
    let signed_cls = make_cls(8, true, both);
    let smt = build_smtlib2_crv_miter(&signed_cls, &s_arena, &[], &signed_cls, &s_arena, &[])
        .expect("signed crv smt");
    assert!(
        smt.contains("bvsrem"),
        "signed CRV `%` must emit bvsrem:\n{smt}"
    );
    assert!(
        smt.contains("bvashr"),
        "signed CRV `>>` must emit bvashr:\n{smt}"
    );

    // Verify signed arithmetic right shift on negative value differs from unsigned constant 0x7F.
    let mut u_arena = CrvArena::new();
    let ux = u_arena.alloc(CrvExpr::Var("x".into()));
    let u1 = u_arena.alloc(CrvExpr::Const {
        value: 1,
        width: 8,
        signed: true,
    });
    let ushr = u_arena.alloc(CrvExpr::Binary {
        op: CrvBinaryOp::Shr,
        lhs: ux,
        rhs: u1,
    });
    let c_7f = u_arena.alloc(CrvExpr::Const {
        value: 0x7F,
        width: 8,
        signed: true,
    });
    let eq_7f = u_arena.alloc(CrvExpr::Binary {
        op: CrvBinaryOp::Eq,
        lhs: ushr,
        rhs: c_7f,
    });
    let lhs_shr = make_cls(8, true, c_shr);
    let rhs_shr = make_cls(8, true, eq_7f);
    let eq_rep =
        prove_class_equivalence(&lhs_shr, &s_arena, &rhs_shr, &u_arena).expect("prove crv");
    assert_eq!(eq_rep.hard_crv_verdict, SmtVerdict::CounterexampleSat);

    // Part C: SVA observer with `max_delay = 100` must NOT silently clamp to 62.
    let prop_100 = SvaPropertyDecl {
        name: "p_long".into(),
        clock_signal: "clk".into(),
        disable_iff: None,
        antecedent: "req".into(),
        consequent: "ack".into(),
        min_delay: 0,
        max_delay: 100,
        is_cover: false,
    };
    let mut ir = IrModule::new("sva_long");
    ir.properties.push(prop_100.clone());

    let emitted = ScEmitter::new().emit(&ir).expect("emit long sva");
    assert!(
        emitted.contains("max=100") && emitted.contains("std::array<uint32_t, 101U>"),
        "SVA observer with max_delay=100 must use exact 101-entry std::array, never clamp to 62:\n{emitted}"
    );
    assert!(
        !emitted.contains("max=62"),
        "SVA observer must not silently clamp max_delay to 62:\n{emitted}"
    );

    let mut bitmask_emitter = ScEmitter::new();
    bitmask_emitter.force_bitmask_sva = true;
    bitmask_emitter
        .emit(&ir)
        .expect_err("force_bitmask_sva with max_delay > 62 must fail closed");

    let mut prop_62 = prop_100.clone();
    prop_62.max_delay = 62;
    let pair = prove_sva_pair_equivalence(&prop_100, &prop_62, 4).expect("sva pair");
    assert_eq!(
        pair.verdict,
        SmtVerdict::CounterexampleSat,
        "clamped max_delay=62 observer must be refuted against max_delay=100 spec"
    );
}

// ---------------------------------------------------------------------------
// Finding 8 [HIGH]: Mixed-direction unpacked array copy & child port binding
// ---------------------------------------------------------------------------

#[test]
fn f08_mixed_direction_unpacked_array_copy_and_child_port() {
    let sv_copy = r#"
module array_dir_bug(
    input  logic [31:0] flat_in,
    output logic [31:0] flat_out
);
    logic [7:0] in_desc [3:0];
    logic [7:0] out_asc [0:3];
    always_comb begin
        in_desc[3] = flat_in[31:24];
        in_desc[2] = flat_in[23:16];
        in_desc[1] = flat_in[15:8];
        in_desc[0] = flat_in[7:0];
    end
    always_comb begin
        out_asc = in_desc;
    end
    assign flat_out = {out_asc[0], out_asc[1], out_asc[2], out_asc[3]};
endmodule
"#;
    // IEEE 1800-2023 §7.6 left-to-right element mapping:
    // out_asc[0] = in_desc[3] = flat_in[31:24], ..., out_asc[3] = in_desc[0] = flat_in[7:0],
    // so flat_out == flat_in! (Before the fix, svcc reversed out_asc, giving byte-swapped flat_in.)
    let sv_copy_ref = r#"
module array_dir_bug(
    input  logic [31:0] flat_in,
    output logic [31:0] flat_out
);
    assign flat_out = flat_in;
endmodule
"#;
    let (sc_copy, _) = svcc::sv_rtl_to_sc("array_dir_bug.sv", sv_copy, &[]).expect("rtl2sc copy");
    let rep_copy = prove_sec(
        "array_dir_bug.hpp",
        &sc_copy,
        "array_dir_bug_ref.sv",
        sv_copy_ref,
        &SecOptions::default(),
    )
    .expect("prove_sec array_dir_bug");
    assert_eq!(
        rep_copy.verdict,
        PairVerdict::ProvedInductive,
        "mixed-direction unpacked array copy [3:0] -> [0:3] must preserve IEEE 1800 left-to-right element order: {:?}",
        rep_copy.notes
    );

    // Mixed-direction child array port binding (`[3:0]` <-> `[0:3]`).
    let sv_port = r#"
module child_asc(
    input  logic [7:0] p_asc [0:3],
    output logic [7:0] q_desc [3:0]
);
    always_comb begin
        q_desc[3] = p_asc[0] ^ 8'h01;
        q_desc[2] = p_asc[1] ^ 8'h02;
        q_desc[1] = p_asc[2] ^ 8'h03;
        q_desc[0] = p_asc[3] ^ 8'h04;
    end
endmodule

module array_port_dir_top(
    input  logic [31:0] flat_in,
    input  logic [7:0]  _i0,
    output logic [31:0] flat_out
);
    logic [7:0] in_desc [3:0];
    logic [7:0] out_asc [0:3];
    always_comb begin
        in_desc[3] = flat_in[31:24] ^ _i0;
        in_desc[2] = flat_in[23:16];
        in_desc[1] = flat_in[15:8];
        in_desc[0] = flat_in[7:0];
    end
    child_asc u_c(.p_asc(in_desc), .q_desc(out_asc));
    assign flat_out = {out_asc[0], out_asc[1], out_asc[2], out_asc[3]};
endmodule
"#;
    // IEEE 1800-2023 §23.3.3.6:
    // p_asc[0]=in_desc[3] -> q_desc[3]=in_desc[3]^1 -> out_asc[0]=(flat_in[31:24]^_i0)^1, ..., out_asc[3]=in_desc[0]^4.
    let sv_port_ref = r#"
module array_port_dir_top(
    input  logic [31:0] flat_in,
    input  logic [7:0]  _i0,
    output logic [31:0] flat_out
);
    assign flat_out = {flat_in[31:24] ^ _i0, flat_in[23:0]} ^ 32'h01020304;
endmodule
"#;
    let (sc_port, _) = svcc::sv_rtl_to_sc(
        "array_port_dir_top.sv",
        sv_port,
        &["array_port_dir_top".into()],
    )
    .expect("rtl2sc array_port_dir_top");
    let rep_port = prove_sec(
        "array_port_dir_top.hpp",
        &sc_port,
        "array_port_dir_top_ref.sv",
        sv_port_ref,
        &SecOptions {
            top: Some("array_port_dir_top".into()),
            ..Default::default()
        },
    )
    .expect("prove_sec array_port_dir_top");
    assert_eq!(
        rep_port.verdict,
        PairVerdict::ProvedInductive,
        "mixed-direction child array port binding must map elements left-to-right: {:?}",
        rep_port.notes
    );
}

// ---------------------------------------------------------------------------
// Finding 9 [HIGH]: Verilator bridge masks signed sub-word output ports
// ---------------------------------------------------------------------------

#[test]
fn f09_verilator_bridge_masks_signed_subword_outputs() {
    let sv = r#"
module signed_bridge_out(
    input  logic signed [7:0]  a8,
    input  logic signed [39:0] a40,
    input  logic [7:0]         u8_in,
    output logic signed [7:0]  y8,
    output logic signed [39:0] y40,
    output logic [7:0]         u8_out
);
    assign y8     = a8;
    assign y40    = a40;
    assign u8_out = u8_in;
endmodule
"#;
    let design = lower_hdl_design("signed_bridge_out.sv", sv, &[]).expect("lower");
    let bridge = emit_verilator_bridge(&design);
    assert!(
        bridge.contains(
            "y8.write(static_cast<uint32_t>(sc_dt::sc_uint<8>(svcc_sig_y8.read()).to_uint()));"
        ),
        "signed 8-bit bridge output must mask upper bits through sc_uint<8>:\n{bridge}"
    );
    assert!(
        bridge.contains(
            "y40.write(static_cast<uint64_t>(sc_dt::sc_uint<40>(svcc_sig_y40.read()).to_uint64()));"
        ),
        "signed 40-bit bridge output must mask upper bits through sc_uint<40>:\n{bridge}"
    );
    assert!(
        !bridge.contains("svcc_sig_y8.read().to_uint()"),
        "bridge must not call raw sc_int::to_uint() on signed sub-word port:\n{bridge}"
    );
    assert!(
        !bridge.contains("svcc_sig_y40.read().to_uint64()"),
        "bridge must not call raw sc_int::to_uint64() on signed sub-word port:\n{bridge}"
    );
}

// ---------------------------------------------------------------------------
// Finding 10 [HIGH]: 4-state `===`/`!==` against `x`/`z` must not collapse to `== 0`
// ---------------------------------------------------------------------------

#[test]
fn f10_case_eq_x_z_does_not_collapse_to_zero_comparison() {
    let sv = r#"
module case_eq_x_bug(
    input  logic [3:0] a,
    output logic       is_x,
    output logic       not_x,
    output logic       is_z,
    output logic       is_zero
);
    assign is_x    = (a === 4'bxxxx);
    assign not_x   = (a !== 4'bxxxx);
    assign is_z    = (4'bzzzz === a);
    assign is_zero = (a === 4'b0000);
endmodule
"#;
    let (sc, _) = svcc::sv_rtl_to_sc("case_eq_x_bug.sv", sv, &[]).expect("rtl2sc");
    assert!(
        sc.contains("is_x.write(false);"),
        "`a === 4'bxxxx` in 2-state must fold to false, not `a == 0`:\n{sc}"
    );
    assert!(
        sc.contains("not_x.write(true);"),
        "`a !== 4'bxxxx` in 2-state must fold to true:\n{sc}"
    );
    assert!(
        sc.contains("is_z.write(false);"),
        "`4'bzzzz === a` in 2-state must fold to false:\n{sc}"
    );
    assert!(
        sc.contains("a.read() == 0U"),
        "`a === 4'b0000` (known constant) must still compare against 0:\n{sc}"
    );

    // Single-sided DefiniteUnknown inside a Concat (including widening Resize): `a === {b, 2'bxx}` -> false.
    let sv_concat_x = r#"
module case_eq_concat_x(
    input  logic [7:0] a,
    input  logic [1:0] b,
    output logic       eq_concat,
    output logic       neq_concat
);
    assign eq_concat  = (a === {b, 2'bxx});
    assign neq_concat = (a !== {b, 2'bxx});
endmodule
"#;
    let (sc_cx, _) =
        svcc::sv_rtl_to_sc("case_eq_concat_x.sv", sv_concat_x, &[]).expect("rtl2sc concat_x");
    assert!(
        sc_cx.contains("eq_concat.write(false);") && sc_cx.contains("neq_concat.write(true);"),
        "`a === {{b, 2'bxx}}` (with widening Resize) must fold to false/true:\n{sc_cx}"
    );

    // Dynamic `x`/`z` on BOTH sides of `===` (including width-mismatched Resize) must fail closed.
    let sv_both = r#"
module case_eq_both_x(
    input  logic [2:0] a,
    input  logic [1:0] b,
    output logic       eq
);
    assign eq = ({a, 2'bxx} === {b, 2'bxx});
endmodule
"#;
    lower_hdl_design("case_eq_both_x.sv", sv_both, &[])
        .expect_err("width-mismatched dynamic x/z on both sides of === must fail closed");

    // Conditional `x`/`z` (`PossibleUnknown`) must fail closed rather than silently folding.
    let sv_cond_x = r#"
module case_eq_cond_x(
    input  logic       sel,
    input  logic [3:0] a,
    output logic       eq
);
    assign eq = (a === (sel ? 4'bxxxx : 4'b0000));
endmodule
"#;
    lower_hdl_design("case_eq_cond_x.sv", sv_cond_x, &[])
        .expect_err("conditional x/z (`sel ? 4'bxxxx : 4'b0000`) in === must fail closed");
}

// ---------------------------------------------------------------------------
// Bonus 1 [HIGH]: 64-bit `case` statement emits `ULL` suffix for > INT64_MAX
// ---------------------------------------------------------------------------

#[test]
fn b01_case_64bit_high_bit_literal_has_ull_suffix() {
    let sv = r#"
module case_u64_hi(
    input  logic [63:0] x,
    output logic [7:0]  y
);
    always_comb begin
        case (x)
            64'h8000_0000_0000_0000: y = 8'hAA;
            64'hFFFF_FFFF_FFFF_FFFF: y = 8'hBB;
            default:                 y = 8'h00;
        endcase
    end
endmodule
"#;
    let (sc, _) = svcc::sv_rtl_to_sc("case_u64_hi.sv", sv, &[]).expect("rtl2sc");
    assert!(
        sc.contains("0x8000000000000000ULL:") && sc.contains("0xffffffffffffffffULL:"),
        "64-bit case labels > INT64_MAX must have ULL suffix:\n{sc}"
    );
    let rep = prove_rtl("case_u64_hi.sv", sv, &RtlProveOptions::default())
        .expect("prove_rtl case_u64_hi");
    assert_eq!(rep.lowering.verdict, PairVerdict::ProvedInductive);
    assert_eq!(cpp_verdict(&rep), PairVerdict::ProvedInductive);
}

// ---------------------------------------------------------------------------
// Bonus 2 [HIGH]: Expression-based async reset classified as `is_async_ctrl = true`
// ---------------------------------------------------------------------------

#[test]
fn b02_expr_async_reset_classified_as_async_ctrl() {
    let sv = r#"
module expr_async_rst(
    input  logic       clk,
    input  logic       rst_n,
    input  logic [1:0] rst_bus,
    input  logic [7:0] d,
    output logic [7:0] q1,
    output logic [7:0] q2
);
    always_ff @(posedge clk or posedge ~rst_n) begin
        if (!rst_n) q1 <= 8'd0;
        else        q1 <= d;
    end
    always_ff @(posedge clk or negedge rst_bus[0]) begin
        if (!rst_bus[0]) q2 <= 8'd0;
        else             q2 <= d;
    end
endmodule
"#;
    let design = lower_hdl_design("expr_async_rst.sv", sv, &[]).expect("lower");
    let top = design.module("expr_async_rst").expect("top");
    let seq_procs: Vec<_> = top
        .processes
        .iter()
        .filter_map(|p| match &p.kind {
            ProcKind::Seq { edges } => Some(edges),
            ProcKind::Comb => None,
        })
        .collect();
    assert_eq!(seq_procs.len(), 2, "expected 2 sequential processes");
    for edges in seq_procs {
        assert_eq!(edges.len(), 2, "expected clock + async reset edge");
        let clk_e = edges.iter().find(|e| e.sig == "clk").expect("clk edge");
        let rst_e = edges
            .iter()
            .find(|e| e.sig != "clk")
            .expect("async reset helper edge");
        assert!(!clk_e.is_async_ctrl, "clk must NOT be marked is_async_ctrl");
        assert!(
            rst_e.is_async_ctrl,
            "expression-based async reset '{}' MUST be marked is_async_ctrl=true",
            rst_e.sig
        );
    }

    let sv_bus_rst = r#"
module expr_bus_rst(
    input  logic       clk,
    input  logic [1:0] rst_bus,
    input  logic [7:0] d,
    output logic [7:0] q
);
    always_ff @(posedge clk or negedge rst_bus[0]) begin
        if (!rst_bus[0]) q <= 8'd0;
        else             q <= d;
    end
endmodule
"#;
    let rep = prove_rtl("expr_bus_rst.sv", sv_bus_rst, &RtlProveOptions::default())
        .expect("prove_rtl expr_bus_rst");
    assert_eq!(rep.lowering.verdict, PairVerdict::ProvedInductive);
    assert_eq!(cpp_verdict(&rep), PairVerdict::ProvedInductive);
}

// ---------------------------------------------------------------------------
// Bonus 3 [MEDIUM]: `rtl-cosim` includes `[0:0]` single-bit vector clock
// ---------------------------------------------------------------------------

#[test]
fn b03_cosim_includes_single_bit_vector_clock() {
    let sv = r#"
module vec1_clk(
    input  logic [0:0] clk,
    input  logic [7:0] d,
    output logic [7:0] q
);
    always_ff @(posedge clk) q <= d;
endmodule
"#;
    let design = lower_hdl_design("vec1_clk.sv", sv, &[]).expect("lower");
    let top = design.module("vec1_clk").expect("top");

    let (sc, _) = svcc::sv_rtl_to_sc("vec1_clk.sv", sv, &[]).expect("rtl2sc");
    assert!(
        !sc.contains("clk.pos()"),
        "sc_in<sc_uint<1>> has no .pos() method; must route through bool edge helper:\n{sc}"
    );

    let harness = harness_source(
        &design,
        top,
        "vec1_clk.hpp",
        &CosimOptions {
            design_args: Vec::new(),
            top: None,
            steps: 10,
            seed: 1,
            work_dir: None,
            header: None,
        },
    );
    assert!(
        harness.contains("bool cur_clk = false; set_clk(0);"),
        "rtl-cosim harness must drive `[0:0] clk` as a clock, not a data input:\n{harness}"
    );

    let rep =
        prove_rtl("vec1_clk.sv", sv, &RtlProveOptions::default()).expect("prove_rtl vec1_clk");
    assert_eq!(rep.lowering.verdict, PairVerdict::ProvedInductive);
    assert_eq!(cpp_verdict(&rep), PairVerdict::ProvedInductive);
}

// ---------------------------------------------------------------------------
// Regression: SC->IR lifting skips synthetic `svcc_*` runtime helper templates
// (e.g. `svcc_bit_width`, `svcc_has_to_uint64`, `svcc_logic_vec_word`) during roundtrip.
// ---------------------------------------------------------------------------

#[test]
fn sc_frontend_skips_emitted_svcc_runtime_helper_templates() {
    let sv = include_str!("../../../testdata/sv/axi4_burst_env.sv");
    let sc = svcc::sv_to_sc("axi4_burst_env.sv", sv).expect("sv_to_sc axi4_burst_env");
    assert!(
        sc.contains("struct svcc_bit_width"),
        "expected emitted SystemC to include svcc_bit_width runtime helper"
    );
    let rt_sv = svcc::sc_to_sv("axi4_burst_env.hpp", &sc).expect("sc_to_sv axi4_burst_env");
    assert!(
        !rt_sv.contains("svcc_bit_width") && !rt_sv.contains("svcc_has_to_uint64"),
        "synthetic C++ runtime helper structs must not be lifted into roundtripped SV classes:\n{rt_sv}"
    );
}
