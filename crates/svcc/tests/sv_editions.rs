//! Comprehensive IEEE 1800-2005 through IEEE 1800-2023 edition conformance and
//! [`EditionPolicy`] test suite for `svcc`.
//!
//! Verifies:
//! - Table-driven [`EditionPolicy`] runtime & compile-time edition/feature gating
//!   (IEEE 1800-2023 §22.14).
//! - IEEE 1800-2005 baseline RTL, packages, interfaces, `alias`, and `` `begin_keywords "1800-2005" ``
//!   keyword isolation.
//! - IEEE 1800-2009 `checker`, `let`, `unique0`, and package `export`.
//! - IEEE 1800-2012 `interface class` (`implements`, positive & negative), `nettype`,
//!   `interconnect`, and `soft`/`unique` constraints.
//! - IEEE 1800-2017 deferred immediate assertions (`assert #0`, `assert final`) and static casts.
//! - IEEE 1800-2023 triple-quoted strings (`"""..."""`), override specifiers
//!   (`:initial`, `:extends`, `:final`), `new(default)`, `type(...)`, `union soft packed`,
//!   and preprocessor `` `ifdef `` boolean expressions.

use svcc::{
    compile_sv_with_edition_policy, sv_rtl_to_sc, sv_rtl_to_sc_with_policy, sv_to_sc,
    sv_to_sc_with_options, CompileOptions, EditionPolicy, LrmEdition, LrmFeature,
};
use svcc_emit_sc::ScEmitter;
use svcc_front_sv::hdl_lower::lower_hdl_design_with_policy;
use svcc_front_sv::SvFrontend;
use svcc_ir::{BackendEmitter, Frontend};

#[test]
fn svcc_edition_policy_disables_older_editions() {
    // 1. `min_edition(Sv2012)` disables 1364-* / 1800-2005 / 1800-2009 while keeping 2012..=2023.
    let min_2012 = EditionPolicy::min_edition(LrmEdition::Sv2012);
    assert!(!min_2012.is_edition_enabled(LrmEdition::V1364_1995));
    assert!(!min_2012.is_edition_enabled(LrmEdition::V1364_2005));
    assert!(!min_2012.is_edition_enabled(LrmEdition::Sv2005));
    assert!(!min_2012.is_edition_enabled(LrmEdition::Sv2009));
    assert_eq!(
        min_2012.is_edition_enabled(LrmEdition::Sv2012),
        cfg!(feature = "edition-2012")
    );
    assert_eq!(
        min_2012.is_edition_enabled(LrmEdition::Sv2017),
        cfg!(feature = "edition-2017")
    );
    assert!(min_2012.is_edition_enabled(LrmEdition::Sv2023));

    // 2. `sv2023_only()` permits only 1800-2023.
    let only_2023 = EditionPolicy::sv2023_only();
    for ed in LrmEdition::ALL {
        assert_eq!(
            only_2023.is_edition_enabled(ed),
            ed == LrmEdition::Sv2023,
            "unexpected enabled state for {ed:?}"
        );
    }

    // 3. `disable(Sv2005)` selectively retires 1800-2005 while preserving 1800-2009+ (if compiled in).
    let no_2005 = EditionPolicy::all().disable(LrmEdition::Sv2005);
    assert!(!no_2005.is_edition_enabled(LrmEdition::Sv2005));
    assert_eq!(
        no_2005.is_edition_enabled(LrmEdition::Sv2009),
        cfg!(feature = "edition-2009")
    );
    assert!(no_2005.is_edition_enabled(LrmEdition::Sv2023));

    // 4. Reject `` `begin_keywords "1800-2005" `` across SvFrontend, HDL lowerer, and top-level SDK.
    let sv2005_rtl = r#"
`begin_keywords "1800-2005"
module legacy_add(
    input  logic [7:0] a,
    input  logic [7:0] b,
    output logic [7:0] y
);
    assign y = a + b;
endmodule
`end_keywords
"#;
    for (label, policy) in [
        ("min_edition(Sv2012)", min_2012),
        ("sv2023_only()", only_2023),
        ("disable(Sv2005)", no_2005),
    ] {
        let err = SvFrontend::new()
            .with_edition_policy(policy)
            .lower_str("legacy_add.sv", sv2005_rtl)
            .expect_err("1800-2005 source must be rejected");
        assert!(
            err.message.contains("22.14") && err.message.contains("1800-2005"),
            "{label}: unexpected SvFrontend error: {err}"
        );

        let err_hdl = lower_hdl_design_with_policy("legacy_add.sv", sv2005_rtl, &[], policy)
            .expect_err("1800-2005 HDL lowering must be rejected");
        assert!(
            err_hdl.message.contains("22.14"),
            "{label}: unexpected HDL error: {err_hdl}"
        );

        let err_sdk = compile_sv_with_edition_policy("legacy_add.sv", sv2005_rtl, policy)
            .expect_err("compile_sv_with_edition_policy must reject 1800-2005");
        assert!(
            err_sdk.message.contains("22.14"),
            "{label}: unexpected SDK error: {err_sdk}"
        );
    }

    // 5. `disable_feature(LrmFeature::SV2005_DEFPARAM)` rejects `defparam` even under 1800-2023.
    let no_defparam = EditionPolicy::all().disable_feature(LrmFeature::SV2005_DEFPARAM);
    assert!(!no_defparam.supports(LrmEdition::Sv2023, LrmFeature::SV2005_DEFPARAM));
    assert!(no_defparam.supports(LrmEdition::Sv2023, LrmFeature::SV2005_LOGIC_PACKED));

    let defparam_sv = r#"
module child #(parameter int W = 4) (
    input  logic [W-1:0] d,
    output logic [W-1:0] q
);
    assign q = d;
endmodule

module top_defparam(
    input  logic [7:0] d,
    output logic [7:0] q
);
    child u(.d(d), .q(q));
    defparam u.W = 8;
endmodule
"#;
    let err_dp = sv_to_sc_with_options(
        "top_defparam.sv",
        defparam_sv,
        &CompileOptions {
            edition_policy: no_defparam,
        },
    )
    .expect_err("defparam must be rejected when SV2005_DEFPARAM is disabled");
    assert!(
        err_dp.message.contains("SV2005_DEFPARAM") && err_dp.message.contains("22.14"),
        "unexpected defparam policy error: {err_dp}"
    );

    // 6. Clean IEEE 1800-2023 RTL compiles end-to-end under `sv2023_only()` + no `defparam`.
    let modern_sv = r#"
`begin_keywords "1800-2023"
module modern_xor(
    input  logic [7:0] a,
    input  logic [7:0] b,
    output logic [7:0] y
);
    always_comb begin
        y = a ^ b;
    end
endmodule
`end_keywords
"#;
    let strict_policy = only_2023.disable_feature(LrmFeature::SV2005_DEFPARAM);
    let (sc_code, design) =
        sv_rtl_to_sc_with_policy("modern_xor.sv", modern_sv, &[], strict_policy)
            .expect("modern 1800-2023 RTL compiles under sv2023_only()");
    assert!(design.module("modern_xor").is_some());
    assert!(sc_code.contains("SC_MODULE(modern_xor)"));
}

#[test]
fn svcc_sv2005_baseline_and_keyword_isolation() {
    if !cfg!(feature = "edition-2005") {
        // Under compile-time retirement of edition-2005, verify isolation metadata directly.
        assert!(!LrmEdition::Sv2005.is_keyword("checker"));
        assert!(!LrmEdition::Sv2005.is_keyword("let"));
        assert!(!LrmEdition::Sv2005.is_keyword("unique0"));
        assert!(!LrmEdition::Sv2005.is_keyword("nettype"));
        assert!(!LrmEdition::Sv2005.is_keyword("interconnect"));
        assert!(!LrmEdition::Sv2005.is_keyword("implements"));
        assert!(!LrmEdition::Sv2005.is_keyword("soft"));
        return;
    }

    // 1. IEEE 1800-2005 RTL + package + interface (plain signals) + alias + `begin_keywords "1800-2005"`
    //    with IEEE 1800-2009 / 1800-2012 keywords used as ordinary identifiers.
    let sv2005_iso = r#"
`begin_keywords "1800-2005"
package sv2005_pkg;
    typedef enum logic [1:0] {
        ST_IDLE = 2'd0,
        ST_RUN  = 2'd1,
        ST_DONE = 2'd2
    } state_e;

    typedef struct packed {
        logic [3:0] tag;
        logic [3:0] len;
    } hdr_t;

    function automatic logic [7:0] pack_hdr(input logic [3:0] tag, input logic [3:0] len);
        hdr_t h;
        h.tag = tag;
        h.len = len;
        return h;
    endfunction
endpackage

interface sv2005_bus_if(input logic clk);
    logic       valid;
    logic [7:0] data;
endinterface

module sv2005_iso_dut(
    input  logic       clk,
    input  logic       rst_n,
    input  logic [7:0] checker,
    input  logic [7:0] let,
    input  logic [7:0] unique0,
    input  logic [7:0] soft,
    input  logic [7:0] nettype,
    input  logic [7:0] interconnect,
    input  logic [7:0] implements,
    output logic [7:0] out_q
);
    wire [7:0] bus_a;
    wire [7:0] bus_b;
    alias bus_a = bus_b;
    assign bus_a = checker ^ let ^ unique0 ^ soft ^ nettype ^ interconnect ^ implements;

    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n)
            out_q <= 8'd0;
        else
            out_q <= bus_b;
    end
endmodule
`end_keywords
"#;
    let (ir, _) = SvFrontend::new()
        .lower_str("sv2005_iso.sv", sv2005_iso)
        .expect("SvFrontend accepts 1800-2005 baseline with 2009/2012 keywords as identifiers");
    assert!(ir.module_names.iter().any(|m| m == "sv2005_iso_dut"));
    assert!(ir.enums.iter().any(|e| e.name == "state_e"));

    // 2. Pure synthesizable 1800-2005 RTL module with 2009/2012 keywords as port names lowers
    //    end-to-end to SystemC via `sv_rtl_to_sc`.
    //    (Note: `alias` net declarations are parsed/validated by the SV frontend above;
    //    typed HDL SystemC lowering handles standard continuous/procedural RTL below.)
    let sv2005_rtl = r#"
`begin_keywords "1800-2005"
module sv2005_rtl_alu(
    input  logic [7:0] checker,
    input  logic [7:0] soft,
    input  logic [7:0] nettype,
    output logic [7:0] y
);
    always_comb begin
        y = (checker + soft) ^ nettype;
    end
endmodule
`end_keywords
"#;
    let (sc_code, design) = sv_rtl_to_sc("sv2005_rtl_alu.sv", sv2005_rtl, &[])
        .expect("sv_rtl_to_sc lowers 1800-2005 isolated-keyword RTL to SystemC");
    assert!(design.module("sv2005_rtl_alu").is_some());
    assert!(sc_code.contains("SC_MODULE(sv2005_rtl_alu)"));
}

#[test]
fn svcc_sv2009_checker_let_unique0_and_export() {
    if !cfg!(feature = "edition-2009") {
        assert!(LrmEdition::Sv2009.is_keyword("checker"));
        assert!(LrmEdition::Sv2009.is_keyword("let"));
        assert!(LrmEdition::Sv2009.is_keyword("unique0"));
        return;
    }

    // 1. IEEE 1800-2009 frontend conformance: `export` package chaining (§26.6), `let` (§11.12),
    //    `checker ... endchecker` (§17), and `unique0 case` / `unique0 if` (§12.4.2 / §12.5.3).
    let sv2009_front = r#"
`begin_keywords "1800-2009"
package p_base_2009;
    localparam int BASE_W = 8;
    function automatic logic [7:0] inc_byte(input logic [7:0] v);
        return v + 8'd1;
    endfunction
endpackage

package p_reexport_2009;
    import p_base_2009::*;
    export p_base_2009::*;
endpackage

checker req_ack_chk(input logic clk, input logic req, input logic ack);
    assert property (@(posedge clk) req |-> ##[0:2] ack);
endchecker

module sv2009_features_dut(
    input  logic       clk,
    input  logic [1:0] sel,
    input  logic [7:0] a,
    input  logic [7:0] b,
    output logic [7:0] y
);
    import p_reexport_2009::*;
    let mix(x, z) = (x ^ z);

    always_comb begin
        y = 8'd0;
        unique0 case (sel)
            2'b00: y = inc_byte(a);
            2'b01: y = mix(a, b);
            2'b10: y = b;
        endcase
    end
endmodule
`end_keywords
"#;
    let (ir, _) = SvFrontend::new()
        .lower_str("sv2009_features.sv", sv2009_front)
        .expect("SvFrontend accepts IEEE 1800-2009 checker/let/unique0/export");
    assert!(ir.module_names.iter().any(|m| m == "sv2009_features_dut"));

    // 2. Synthesizable `unique0 case` + `unique0 if` lowers end-to-end to SystemC.
    //    (Note: `checker` blocks and `let` expressions are verified at the SV frontend/AST stage
    //    above; `unique0` procedural branching lowers all the way into typed SystemC.)
    let sv2009_rtl = r#"
`begin_keywords "1800-2009"
module sv2009_unique0_mux(
    input  logic [1:0] sel,
    input  logic [7:0] d0,
    input  logic [7:0] d1,
    input  logic [7:0] d2,
    output logic [7:0] y
);
    always_comb begin
        y = 8'd0;
        unique0 case (sel)
            2'd0: y = d0;
            2'd1: y = d1;
            2'd2: y = d2;
        endcase
        unique0 if (sel == 2'd3) begin
            y = d0 ^ d1;
        end
    end
endmodule
`end_keywords
"#;
    let (sc_code, design) = sv_rtl_to_sc("sv2009_unique0_mux.sv", sv2009_rtl, &[])
        .expect("sv_rtl_to_sc lowers 1800-2009 unique0 case/if RTL");
    assert!(design.module("sv2009_unique0_mux").is_some());
    assert!(sc_code.contains("SC_MODULE(sv2009_unique0_mux)"));
}

#[test]
fn svcc_sv2012_interface_class_nettype_and_constraints() {
    if !cfg!(feature = "edition-2012") {
        assert!(LrmEdition::Sv2012.is_keyword("implements"));
        assert!(LrmEdition::Sv2012.is_keyword("nettype"));
        assert!(LrmEdition::Sv2012.is_keyword("interconnect"));
        assert!(LrmEdition::Sv2012.is_keyword("soft"));
        return;
    }

    // 1. Positive `interface class` + `implements` (§8.26) + `soft` & `unique` constraints (§18.5.14, §18.5.5)
    //    lowers through SvFrontend and emits valid C++ / CRAVE SystemC.
    let sv2012_oop = r#"
`begin_keywords "1800-2012"
interface class IPacket;
    pure virtual function int get_len();
endclass

class eth_pkt extends uvm_sequence_item implements IPacket;
    rand bit [7:0] id0;
    rand bit [7:0] id1;
    rand bit [7:0] len;

    constraint c_soft_len {
        soft len inside {[8'd16:8'd64]};
    }
    constraint c_unique_ids {
        unique {id0, id1};
    }

    virtual function int get_len();
        return len;
    endfunction
endclass
`end_keywords
"#;
    let (ir_oop, _) = SvFrontend::new()
        .lower_str("sv2012_oop.sv", sv2012_oop)
        .expect("SvFrontend accepts 1800-2012 interface class + soft/unique constraints");
    let sc_oop = ScEmitter::new()
        .emit(&ir_oop)
        .expect("ScEmitter emits 1800-2012 interface class and constraints");
    assert!(
        sc_oop.contains("= 0;"),
        "missing pure virtual method:\n{sc_oop}"
    );
    assert!(
        sc_oop.contains("public virtual IPacket"),
        "missing interface class inheritance:\n{sc_oop}"
    );
    let full_sc = sv_to_sc("sv2012_oop.sv", sv2012_oop)
        .expect("sv_to_sc compiles 1800-2012 interface class + soft/unique constraints");
    assert!(full_sc.contains("class eth_pkt"));

    // 2. Negative `interface class` conformance: non-pure member & unimplemented method rejected.
    let bad_iface_member = r#"
`begin_keywords "1800-2012"
interface class BadIface2012;
    int illegal_field;
    pure virtual function void run();
endclass
`end_keywords
"#;
    let err_member = SvFrontend::strict_semantic_only()
        .lower_str("bad_iface_2012.sv", bad_iface_member)
        .expect_err("data member inside interface class must be rejected");
    assert!(!err_member.message.is_empty());

    let bad_iface_unimpl = r#"
`begin_keywords "1800-2012"
interface class IRequired2012;
    pure virtual function void must_implement();
endclass
class MissingImpl2012 implements IRequired2012;
    int x;
endclass
`end_keywords
"#;
    let err_unimpl = SvFrontend::strict_semantic_only()
        .lower_str("bad_unimpl_2012.sv", bad_iface_unimpl)
        .expect_err("missing pure virtual implementation must be rejected");
    assert!(!err_unimpl.message.is_empty());

    // 3. IEEE 1800-2012 `nettype` (§6.6.7) and `interconnect` (§6.6.8) verified at SV frontend stage.
    //    (Note: user-defined `nettype` / typeless `interconnect` are analog/generic-net constructs
    //    validated by the SV frontend parser/semantic checker rather than lowered to digital SystemC.)
    let sv2012_nets = r#"
`begin_keywords "1800-2012"
package sv2012_net_pkg;
    typedef struct {
        real voltage;
        real current;
    } power_t;

    function automatic power_t resolve_pwr(input power_t drivers[]);
        power_t acc;
        acc.voltage = 0.0;
        acc.current = 0.0;
        return acc;
    endfunction

    nettype power_t pwr_net with resolve_pwr;
endpackage

module sv2012_interconnect_leaf(
    inout interconnect pin_a
);
endmodule

module sv2012_interconnect_top;
    interconnect wire_ic;
    sv2012_interconnect_leaf u_leaf(.pin_a(wire_ic));
endmodule
`end_keywords
"#;
    let (ir_nets, _) = SvFrontend::new()
        .lower_str("sv2012_nets.sv", sv2012_nets)
        .expect("SvFrontend accepts 1800-2012 nettype and interconnect");
    assert!(ir_nets
        .module_names
        .iter()
        .any(|m| m == "sv2012_interconnect_top"));
}

#[test]
fn svcc_sv2017_deferred_assertions_and_casts() {
    if !cfg!(feature = "edition-2017") {
        assert!(LrmEdition::Sv2017
            .descriptor()
            .features
            .contains(LrmFeature::SV2017_DEFERRED_ASSERT_FINAL));
        return;
    }

    // IEEE 1800-2017 deferred immediate assertions (`assert #0`, `assert final`, §16.4)
    // and static casts (width cast, type cast, signed/unsigned cast, §6.24.1).
    let sv2017_rtl = r#"
`begin_keywords "1800-2017"
module sv2017_cast_and_assert(
    input  logic [15:0] raw_in,
    input  logic        en,
    output logic [7:0]  narrow_out,
    output logic signed [7:0] signed_out
);
    typedef logic [7:0] byte_t;

    always_comb begin
        narrow_out = byte_t'(raw_in[7:0]);
        signed_out = signed'(8'(raw_in >> 8));
        assert #0 (!en || (narrow_out == raw_in[7:0]));
        assert final (!en || (signed_out == signed'(raw_in[15:8])));
    end
endmodule
`end_keywords
"#;
    let (ir, _) = SvFrontend::new()
        .lower_str("sv2017_cast_and_assert.sv", sv2017_rtl)
        .expect("SvFrontend accepts 1800-2017 deferred assertions and static casts");
    assert!(ir
        .module_names
        .iter()
        .any(|m| m == "sv2017_cast_and_assert"));

    // Typed HDL lowering lowers the casts into SystemC and records skipped assertions in `notes`.
    let (sc_code, design) = sv_rtl_to_sc("sv2017_cast_and_assert.sv", sv2017_rtl, &[])
        .expect("sv_rtl_to_sc lowers 1800-2017 static casts and skips deferred assertions cleanly");
    assert!(design.module("sv2017_cast_and_assert").is_some());
    assert!(sc_code.contains("SC_MODULE(sv2017_cast_and_assert)"));
}

#[test]
fn svcc_sv2023_triple_quote_overrides_and_type_features() {
    // 1. IEEE 1800-2023 §5.9 triple-quoted strings + §22.6 `` `ifdef `` boolean ops
    //    lower end-to-end through both SvFrontend and typed SystemC RTL (`sv_rtl_to_sc`).
    let sv2023_rtl = r#"
`begin_keywords "1800-2023"
`define FEAT_A 1
`define FEAT_B 1

module sv2023_rtl_features #(
    parameter int W = 8
) (
    input  logic [W-1:0] a,
    input  logic [W-1:0] b,
    output logic [W-1:0] y
);
    localparam string INFO = """
IEEE 1800-2023
"triple-quoted" banner
""";

    always_comb begin
`ifdef (FEAT_A && FEAT_B && !FEAT_OFF)
        y = a ^ b;
`else
        y = a & b;
`endif
    end
endmodule
`end_keywords
"#;
    let (ir_rtl, _) = SvFrontend::new()
        .lower_str("sv2023_rtl_features.sv", sv2023_rtl)
        .expect("SvFrontend accepts 1800-2023 triple-quote and `ifdef bool ops");
    assert!(ir_rtl
        .module_names
        .iter()
        .any(|m| m == "sv2023_rtl_features"));

    let (sc_code, design) = sv_rtl_to_sc("sv2023_rtl_features.sv", sv2023_rtl, &[])
        .expect("sv_rtl_to_sc lowers 1800-2023 triple-quote + `ifdef bool ops");
    assert!(design.module("sv2023_rtl_features").is_some());
    assert!(sc_code.contains("SC_MODULE(sv2023_rtl_features)"));
    // Verify the `ifdef (FEAT_A && FEAT_B && !FEAT_OFF)` branch (XOR) was taken, not AND.
    assert!(
        sc_code.contains('^'),
        "expected XOR branch from `ifdef boolean expression:\n{sc_code}"
    );

    // 2. IEEE 1800-2023 §6.23 `type(...)` operator, §7.3.1 `union soft packed`,
    //    §8.20 `:initial` / `:extends` / `:final` override specifiers, and §8.15 `new(default)`
    //    verified through SV frontend parse & semantic analysis.
    //    (Note: `type(expr)` declarations, `union soft packed`, `:initial/:extends/:final`
    //    override specifiers, and `new(default)` are validated by `SvFrontend`; typed SystemC
    //    RTL lowering does not yet lower `type(expr)` local variables or `union soft packed`.)
    let sv2023_type_and_union = r#"
`begin_keywords "1800-2023"
typedef union soft packed {
    logic [15:0] wide;
    logic [7:0]  narrow;
} soft_u;

module sv2023_type_op_dut(
    input  logic [7:0] a,
    input  logic [7:0] b,
    output logic [7:0] y
);
    type(a) tmp;
    always_comb begin
        tmp = a + b;
        y = tmp;
    end
endmodule
`end_keywords
"#;
    let (ir_type, _) = SvFrontend::strict_semantic_only()
        .lower_str("sv2023_type_and_union.sv", sv2023_type_and_union)
        .expect("SvFrontend strict semantic check accepts 1800-2023 type() and union soft packed");
    assert!(ir_type
        .module_names
        .iter()
        .any(|m| m == "sv2023_type_op_dut"));

    let sv2023_oo = r#"
`begin_keywords "1800-2023"
class sv2023_base;
    int tag;
    function new(int t = 1);
        tag = t;
    endfunction
    virtual function :initial int compute(int x);
        return x + tag;
    endfunction
endclass

class sv2023_mid extends sv2023_base;
    function new(default);
    endfunction
    virtual function :extends int compute(int x);
        return x + tag + 1;
    endfunction
endclass

class :final sv2023_leaf extends sv2023_mid;
    function new(default);
    endfunction
    virtual function :final int compute(int x);
        return x + tag + 2;
    endfunction
endclass
`end_keywords
"#;
    let (ir_oo, _) = SvFrontend::strict_semantic_only()
        .lower_str("sv2023_oo.sv", sv2023_oo)
        .expect("SvFrontend strict semantic check accepts 1800-2023 :initial/:extends/:final and new(default)");
    assert!(ir_oo.classes.iter().any(|c| c.name == "sv2023_base"));
    assert!(ir_oo.classes.iter().any(|c| c.name == "sv2023_mid"));
    assert!(ir_oo.classes.iter().any(|c| c.name == "sv2023_leaf"));

    // Negative IEEE 1800-2023 §8.20 check: extending a `:final` class must be rejected.
    let bad_extend_final = r#"
`begin_keywords "1800-2023"
class :final SealedBase;
    int v;
endclass
class IllegalSub extends SealedBase;
    int w;
endclass
`end_keywords
"#;
    let err_final = SvFrontend::strict_semantic_only()
        .lower_str("bad_extend_final.sv", bad_extend_final)
        .expect_err("extending a `:final` class must be rejected");
    assert!(!err_final.message.is_empty());
}
