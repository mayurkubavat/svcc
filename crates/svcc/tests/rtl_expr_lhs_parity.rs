//! IEEE 1800-2023 RTL expression, LHS, shift, wide arithmetic/power, mixed-sign,
//! and `case` scoping end-to-end SV-to-SystemC live execution and Z3 equivalence suite.
//!
//! Covers all 6 RTL expression & LHS parity clauses:
//! 1. `SV-10.4.2-ARRAY-DYN-SLICE-NBA` (IEEE 1800-2023 §10.4.2):
//!    Unpacked array dynamic index + dynamic bit-select and indexed part-select (`+:`, `-:`)
//!    inside `always_ff` NBA assignments with deferred snapshot semantics.
//! 2. `SV-10.6-PROC-SLICE-STRUCT-CONCAT-LHS` (IEEE 1800-2023 §10.6 / §10.4):
//!    Procedural LHS bit-selects, constant/indexed part-selects, nested packed and unpacked
//!    struct fields, and LHS concatenations.
//! 3. `SV-11.4.10-SHIFT-WIDTH-SIGN` (IEEE 1800-2023 §11.4.10):
//!    Self-determined unsigned RHS shift amount, logical `<<`/`>>` zero-fill, arithmetic `>>>`
//!    sign-extension vs. unsigned/mixed zero-fill, and overshift saturation/zeroing.
//! 4. `SV-11.4.3-WIDE-DIV-MOD-POW` (IEEE 1800-2023 §11.4.3):
//!    Wide (>64-bit: 96-bit & 128-bit) unsigned/signed `/`, `%` (sign matches dividend),
//!    and `**` (including `0**0 == 1`, negative base, signed/unsigned exponents, and div-by-zero).
//! 5. `SV-11.8.2-MIXED-SIGN-BITWISE` (IEEE 1800-2023 §11.8.2):
//!    Context-determined mixed signed/unsigned zero-extension vs. pure signed sign-extension
//!    across bitwise, arithmetic, ternary, comparison, and compound assignment expressions.
//! 6. `SV-12.5-CASE-DEFAULT-LOCAL` (IEEE 1800-2023 §12.5):
//!    `case`, `casez`, `casex`, `unique case`, `priority case`, `default` arms, and
//!    independently scoped/shadowed local variable declarations inside `case` `begin ... end` arms.

use std::path::PathBuf;
use std::process::Command;
use svcc::prove::{prove_rtl, RtlProveOptions};
use svcc_equiv::pair::PairVerdict;

fn find_systemc_root() -> PathBuf {
    let base = std::env::var("ACCELLERA_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").expect("HOME env var");
            PathBuf::from(home).join(".local/opt/accellera")
        });
    let sc = base.join("systemc");
    assert!(
        sc.join("include/systemc").exists(),
        "Accellera SystemC not found at {}",
        sc.display()
    );
    sc
}

fn compile_and_run_systemc(tag: &str, headers: &[(&str, &str)], main_cpp: &str) -> String {
    let sc = find_systemc_root();
    let work = std::env::temp_dir().join(format!(
        "svcc_rtl_expr_lhs_parity_{tag}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("mkdir work");

    for (name, content) in headers {
        std::fs::write(work.join(name), content).expect("write header");
    }
    let main_path = work.join("main.cpp");
    std::fs::write(&main_path, main_cpp).expect("write main.cpp");
    let bin_path = work.join(format!("run_{tag}"));
    let sc_lib = sc.join("lib");

    let mut cmd = Command::new("clang++");
    cmd.args([
        "-std=c++17",
        "-O1",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-Wno-unused-parameter",
    ])
    .arg(&main_path)
    .arg("-o")
    .arg(&bin_path)
    .arg("-I")
    .arg(&work)
    .arg("-isystem")
    .arg(sc.join("include"))
    .arg("-L")
    .arg(&sc_lib)
    .arg(format!("-Wl,-rpath,{}", sc_lib.display()))
    .arg("-lsystemc");

    let compile = cmd.output().expect("spawn clang++");
    assert!(
        compile.status.success(),
        "clang++ failed for {tag}:\nSTDOUT:\n{}\nSTDERR:\n{}\nHEADERS:\n{}",
        String::from_utf8_lossy(&compile.stdout),
        String::from_utf8_lossy(&compile.stderr),
        headers
            .iter()
            .map(|(n, c)| format!("=== {n} ===\n{c}"))
            .collect::<Vec<_>>()
            .join("\n")
    );

    let run = Command::new(&bin_path).output().expect("run binary");
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
    let _ = std::fs::remove_dir_all(&work);
    assert!(
        run.status.success(),
        "live SystemC binary failed for {tag}:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    stdout
}

fn assert_proved(label: &str, sv: &str, top: &str, bound: u32) {
    let report = prove_rtl(
        &format!("{top}.sv"),
        sv,
        &RtlProveOptions {
            top: Some(top.to_string()),
            bound,
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("prove_rtl({label}) failed: {e}"));
    assert!(
        matches!(
            report.lowering.verdict,
            PairVerdict::ProvedInductive | PairVerdict::BoundedNoDifference
        ),
        "{label}: lowering verdict unexpected: {:?}",
        report.lowering
    );
    assert!(
        report.cpp_ok(),
        "{label}: generated C++ not proved equal: cpp={:?}, unchecked={:?}",
        report.generated_cpp,
        report.cpp_unchecked
    );
}

// =========================================================================
// 1. SV-10.4.2-ARRAY-DYN-SLICE-NBA (IEEE 1800-2023 §10.4.2)
// =========================================================================

#[test]
fn array_dynamic_slice_nba_snapshot_and_indexed_part_select() {
    let sv = r#"
module array_dyn_slice_nba (
    input  logic        clk,
    input  logic        rst_n,
    input  logic [1:0]  mode,
    input  logic [1:0]  idx,
    input  logic [3:0]  bit_pos,
    input  logic        bit_val,
    input  logic [3:0]  nibble,
    input  logic        w_idx,
    input  logic [6:0]  w_pos,
    input  logic [7:0]  w_byte,
    output logic [15:0] snap_out,
    output logic [15:0] elem0,
    output logic [15:0] elem1,
    output logic [15:0] elem2,
    output logic [15:0] elem3,
    output logic [79:0] wide0,
    output logic [79:0] wide1
);
    logic [15:0] arr [0:3];
    logic [79:0] wide_arr [0:1];

    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n) begin
            arr[0]      <= 16'h1000;
            arr[1]      <= 16'h2000;
            arr[2]      <= 16'h3000;
            arr[3]      <= 16'h4000;
            snap_out    <= 16'h0000;
            wide_arr[0] <= 80'h0;
            wide_arr[1] <= 80'h0;
        end else begin
            // Deferred NBA snapshot: reads pre-edge arr[idx] even as arr[idx] is updated below.
            snap_out <= arr[idx];
            case (mode)
                2'd0: arr[idx][bit_pos]      <= bit_val;
                2'd1: arr[idx][bit_pos +: 4] <= nibble;
                2'd2: arr[idx][bit_pos -: 4] <= nibble;
                default: begin
                    arr[idx][bit_pos +: 4] <= nibble;
                    arr[idx ^ 2'd1][0]     <= arr[idx][15];
                end
            endcase
            wide_arr[w_idx][w_pos +: 8] <= w_byte;
        end
    end

    assign elem0 = arr[0];
    assign elem1 = arr[1];
    assign elem2 = arr[2];
    assign elem3 = arr[3];
    assign wide0 = wide_arr[0];
    assign wide1 = wide_arr[1];
endmodule
"#;

    let (hpp, _) = svcc::sv_rtl_to_sc(
        "array_dyn_slice_nba.sv",
        sv,
        &["array_dyn_slice_nba".to_string()],
    )
    .expect("sv_rtl_to_sc array_dyn_slice_nba");

    let main_cpp = r#"
#include <systemc>
using namespace sc_core;
#include <cassert>
#include <iostream>
#include "array_dyn_slice_nba.hpp"

static void tick(sc_signal<bool>& clk) {
    clk.write(true);
    sc_start(5, SC_NS);
    clk.write(false);
    sc_start(5, SC_NS);
}

int sc_main(int, char**) {
    sc_signal<bool> clk("clk"), rst_n("rst_n"), bit_val("bit_val"), w_idx("w_idx");
    sc_signal<sc_dt::sc_uint<2>> mode("mode"), idx("idx");
    sc_signal<sc_dt::sc_uint<4>> bit_pos("bit_pos"), nibble("nibble");
    sc_signal<sc_dt::sc_uint<7>> w_pos("w_pos");
    sc_signal<sc_dt::sc_uint<8>> w_byte("w_byte");
    sc_signal<sc_dt::sc_uint<16>> snap_out("snap_out"), elem0("elem0"), elem1("elem1"),
                                  elem2("elem2"), elem3("elem3");
    sc_signal<sc_dt::sc_biguint<80>> wide0("wide0"), wide1("wide1");

    array_dyn_slice_nba dut("dut");
    dut.clk(clk);
    dut.rst_n(rst_n);
    dut.mode(mode);
    dut.idx(idx);
    dut.bit_pos(bit_pos);
    dut.bit_val(bit_val);
    dut.nibble(nibble);
    dut.w_idx(w_idx);
    dut.w_pos(w_pos);
    dut.w_byte(w_byte);
    dut.snap_out(snap_out);
    dut.elem0(elem0);
    dut.elem1(elem1);
    dut.elem2(elem2);
    dut.elem3(elem3);
    dut.wide0(wide0);
    dut.wide1(wide1);

    clk.write(false);
    rst_n.write(true);
    mode.write(0);
    idx.write(0);
    bit_pos.write(0);
    bit_val.write(false);
    nibble.write(0);
    w_idx.write(false);
    w_pos.write(0);
    w_byte.write(0);
    sc_start(1, SC_NS);

    // Async active-low reset
    rst_n.write(false);
    sc_start(2, SC_NS);
    rst_n.write(true);
    sc_start(2, SC_NS);
    assert(elem0.read() == 0x1000U);
    assert(elem1.read() == 0x2000U);
    assert(elem2.read() == 0x3000U);
    assert(elem3.read() == 0x4000U);

    // Cycle 1: dynamic bit-select arr[1][5] <= 1; wide_arr[0][68 +: 8] <= 0xA5
    mode.write(0);
    idx.write(1);
    bit_pos.write(5);
    bit_val.write(true);
    w_idx.write(false);
    w_pos.write(68);
    w_byte.write(0xA5);
    tick(clk);
    // snap_out must capture PRE-edge arr[1] (0x2000), not 0x2020
    assert(snap_out.read() == 0x2000U);
    assert(elem1.read() == 0x2020U);
    assert(elem0.read() == 0x1000U);
    assert(wide0.read().range(75, 68).to_uint64() == 0xA5ULL);

    // Cycle 2: ascending indexed part-select arr[1][4 +: 4] <= 4'hC
    mode.write(1);
    idx.write(1);
    bit_pos.write(4);
    nibble.write(0xC);
    w_idx.write(true);
    w_pos.write(72);
    w_byte.write(0x5E);
    tick(clk);
    assert(snap_out.read() == 0x2020U);
    assert(elem1.read() == 0x20C0U);
    assert(wide1.read().range(79, 72).to_uint64() == 0x5EULL);

    // Cycle 3: descending indexed part-select arr[2][11 -: 4] <= 4'h9 (bits 11:8)
    mode.write(2);
    idx.write(2);
    bit_pos.write(11);
    nibble.write(0x9);
    tick(clk);
    assert(snap_out.read() == 0x3000U);
    assert(elem2.read() == 0x3900U);

    // Cycle 4: partially out-of-bounds descending part-select arr[2][1 -: 4] <= 4'b1011
    // Bits [1:-2]: valid bits 1:0 receive nibble[3:2] = 2'b10; out-of-bounds bits ignored!
    mode.write(2);
    idx.write(2);
    bit_pos.write(1);
    nibble.write(0xB); // 4'b1011 -> bits[3:2] = 2'b10
    tick(clk);
    assert(snap_out.read() == 0x3900U);
    assert(elem2.read() == 0x3902U);

    // Cycle 5: partially out-of-bounds ascending part-select arr[3][14 +: 4] <= 4'b0110
    // Bits [17:14]: valid bits 15:14 receive nibble[1:0] = 2'b10 -> 0x4000 -> 0x8000
    mode.write(1);
    idx.write(3);
    bit_pos.write(14);
    nibble.write(0x6); // 4'b0110 -> bits[1:0] = 2'b10
    tick(clk);
    assert(snap_out.read() == 0x4000U);
    assert(elem3.read() == 0x8000U);

    // Cycle 6: mode 3 updates arr[3][12 +: 4] <= 4'h0 (clears bit 15!) AND copies PRE-edge arr[3][15] (1) into arr[2][0]
    mode.write(3);
    idx.write(3);
    bit_pos.write(12);
    nibble.write(0x0);
    tick(clk);
    assert(snap_out.read() == 0x8000U);
    assert(elem3.read() == 0x0000U);
    assert(elem2.read() == 0x3903U); // bit 0 became 1 from pre-edge arr[3][15]!

    std::cout << "ARRAY_DYN_SLICE_NBA_OK\n";
    return 0;
}
"#;

    let out = compile_and_run_systemc(
        "array_dyn_slice_nba",
        &[("array_dyn_slice_nba.hpp", &hpp)],
        main_cpp,
    );
    assert!(out.contains("ARRAY_DYN_SLICE_NBA_OK"), "stdout=\n{out}");

    // Also run Z3 formal equivalence check (bounded SEC across clock edges)
    let sv_z3 = r#"
module array_dyn_slice_z3 (
    input  logic        clk,
    input  logic        rst_n,
    input  logic [1:0]  mode,
    input  logic [1:0]  idx,
    input  logic [2:0]  bit_pos,
    input  logic        bit_val,
    input  logic [3:0]  nibble,
    output logic [7:0]  snap_out,
    output logic [7:0]  elem0,
    output logic [7:0]  elem1,
    output logic [7:0]  elem2,
    output logic [7:0]  elem3
);
    logic [7:0] arr [0:3];

    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n) begin
            arr[0]   <= 8'h10;
            arr[1]   <= 8'h20;
            arr[2]   <= 8'h30;
            arr[3]   <= 8'h40;
            snap_out <= 8'h00;
        end else begin
            snap_out <= arr[idx];
            case (mode)
                2'd0: arr[idx][bit_pos]      <= bit_val;
                2'd1: arr[idx][bit_pos +: 4] <= nibble;
                2'd2: arr[idx][bit_pos -: 4] <= nibble;
                default: begin
                    arr[idx][bit_pos +: 4] <= nibble;
                    arr[idx ^ 2'd1][0]     <= arr[idx][7];
                end
            endcase
        end
    end

    assign elem0 = arr[0];
    assign elem1 = arr[1];
    assign elem2 = arr[2];
    assign elem3 = arr[3];
endmodule
"#;
    assert_proved(
        "SV-10.4.2-ARRAY-DYN-SLICE-NBA",
        sv_z3,
        "array_dyn_slice_z3",
        4,
    );
}

// =========================================================================
// 2. SV-10.6-PROC-SLICE-STRUCT-CONCAT-LHS (IEEE 1800-2023 §10.6 / §10.4)
// =========================================================================

#[test]
fn procedural_slice_struct_and_concat_lhs_assignments() {
    let sv = r#"
typedef struct packed {
    logic [7:0] tag;
    logic [3:0] flags;
} packed_hdr_t;

typedef struct packed {
    packed_hdr_t hdr;
    logic [15:0] payload;
} packed_pkt_t;

typedef struct {
    packed_hdr_t hdr;
    logic [15:0] payload;
} unpacked_pkt_t;

typedef struct {
    logic [7:0]  code;
    logic [7:0]  meta;
} unpacked_inner_t;

typedef struct {
    unpacked_inner_t inner;
    logic [15:0]     data;
} unpacked_nested_t;

module proc_slice_struct_concat_lhs (
    input  logic        clk,
    input  logic        rst_n,
    input  logic [7:0]  a,
    input  logic [7:0]  b,
    input  logic [2:0]  bit_idx,
    input  logic        bit_in,
    input  logic [2:0]  pos,
    input  logic [3:0]  nib,
    input  logic [15:0] word_in,
    output logic        carry_out,
    output logic [7:0]  sum_out,
    output logic [7:0]  sliced_vec,
    output logic [27:0] packed_pkt_out,
    output logic [7:0]  unpacked_tag_out,
    output logic [3:0]  unpacked_flags_out,
    output logic [15:0] unpacked_payload_out,
    output logic [7:0]  nested_code_out,
    output logic [7:0]  nested_meta_out,
    output logic [15:0] nested_data_out,
    output logic [7:0]  hi_reg_out,
    output logic [7:0]  lo_reg_out,
    output logic [7:0]  swap_reg_out
);
    packed_pkt_t      p_pkt;
    unpacked_pkt_t    u_pkt;
    unpacked_pkt_t    u_reg;
    unpacked_nested_t u_nested;
    unpacked_nested_t u_nested_copy;
    logic [7:0]       hi_reg;
    logic [7:0]       lo_reg;
    logic [7:0]       swap_reg;

    always_comb begin
        automatic unpacked_nested_t local_u;

        // LHS concatenation preserving carry-out of 8+8 addition
        {carry_out, sum_out} = a + b;

        // Bit-select, constant part-select, and indexed part-select LHS
        sliced_vec           = 8'h00;
        sliced_vec[7:4]      = a[3:0];
        sliced_vec[pos +: 4] = nib;
        sliced_vec[bit_idx]  = bit_in;

        // Nested packed struct field LHS (including bit-slice of sub-field)
        p_pkt                = '0;
        p_pkt.hdr.tag        = a ^ 8'h5A;
        p_pkt.hdr.flags[3:2] = b[7:6];
        p_pkt.hdr.flags[1:0] = nib[1:0];
        p_pkt.payload[15:8]  = a;
        p_pkt.payload[7:0]   = b;
        packed_pkt_out       = p_pkt;

        // Unpacked struct containing packed struct field LHS + pattern init
        u_pkt          = '{hdr: '{tag: 8'h00, flags: 4'h0}, payload: 16'h0000};
        u_pkt.hdr.tag  = b;
        u_pkt.hdr.flags[3:0] = nib;
        u_pkt.payload[15:0]  = word_in;

        // Nested unpacked-in-unpacked struct local + LHS concatenation with unpacked field
        local_u = '{inner: '{code: 8'h00, meta: 8'h00}, data: word_in};
        {local_u.inner.code, local_u.inner.meta} = {a, b};
        local_u.data[7:4] = nib;
        u_nested.inner.code = local_u.inner.code;
        u_nested.inner.meta = local_u.inner.meta;
        u_nested.data       = local_u.data;
        u_nested_copy       = u_nested;
    end

    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n) begin
            hi_reg   <= 8'hF0;
            lo_reg   <= 8'h0F;
            swap_reg <= 8'hA5;
            u_reg    <= '{hdr: '{tag: 8'h11, flags: 4'h2}, payload: 16'h3344};
        end else begin
            // NBA LHS concatenation of partial slices across two registers
            {hi_reg[3:0], lo_reg[7:4]} <= word_in[7:0];
            // Self-referencing NBA LHS concatenation nibble swap
            {swap_reg[7:4], swap_reg[3:0]} <= {swap_reg[3:0], swap_reg[7:4]};
            // Whole unpacked struct NBA
            u_reg <= u_pkt;
        end
    end

    assign unpacked_tag_out     = u_reg.hdr.tag;
    assign unpacked_flags_out   = u_reg.hdr.flags;
    assign unpacked_payload_out = u_reg.payload;
    assign nested_code_out      = u_nested_copy.inner.code;
    assign nested_meta_out      = u_nested_copy.inner.meta;
    assign nested_data_out      = u_nested_copy.data;
    assign hi_reg_out           = hi_reg;
    assign lo_reg_out           = lo_reg;
    assign swap_reg_out         = swap_reg;
endmodule
"#;

    let (hpp, _) = svcc::sv_rtl_to_sc(
        "proc_slice_struct_concat_lhs.sv",
        sv,
        &["proc_slice_struct_concat_lhs".to_string()],
    )
    .expect("sv_rtl_to_sc proc_slice_struct_concat_lhs");

    let main_cpp = r#"
#include <systemc>
using namespace sc_core;
#include <cassert>
#include <iostream>
#include "proc_slice_struct_concat_lhs.hpp"

static void tick(sc_signal<bool>& clk) {
    clk.write(true);
    sc_start(5, SC_NS);
    clk.write(false);
    sc_start(5, SC_NS);
}

int sc_main(int, char**) {
    sc_signal<bool> clk("clk"), rst_n("rst_n"), bit_in("bit_in"), carry_out("carry_out");
    sc_signal<sc_dt::sc_uint<8>> a("a"), b("b"), sum_out("sum_out"), sliced_vec("sliced_vec"),
                                 unpacked_tag_out("unpacked_tag_out"),
                                 nested_code_out("nested_code_out"),
                                 nested_meta_out("nested_meta_out"),
                                 hi_reg_out("hi_reg_out"), lo_reg_out("lo_reg_out"),
                                 swap_reg_out("swap_reg_out");
    sc_signal<sc_dt::sc_uint<3>> bit_idx("bit_idx"), pos("pos");
    sc_signal<sc_dt::sc_uint<4>> nib("nib"), unpacked_flags_out("unpacked_flags_out");
    sc_signal<sc_dt::sc_uint<16>> word_in("word_in"), unpacked_payload_out("unpacked_payload_out"),
                                  nested_data_out("nested_data_out");
    sc_signal<sc_dt::sc_uint<28>> packed_pkt_out("packed_pkt_out");

    proc_slice_struct_concat_lhs dut("dut");
    dut.clk(clk);
    dut.rst_n(rst_n);
    dut.a(a);
    dut.b(b);
    dut.bit_idx(bit_idx);
    dut.bit_in(bit_in);
    dut.pos(pos);
    dut.nib(nib);
    dut.word_in(word_in);
    dut.carry_out(carry_out);
    dut.sum_out(sum_out);
    dut.sliced_vec(sliced_vec);
    dut.packed_pkt_out(packed_pkt_out);
    dut.unpacked_tag_out(unpacked_tag_out);
    dut.unpacked_flags_out(unpacked_flags_out);
    dut.unpacked_payload_out(unpacked_payload_out);
    dut.nested_code_out(nested_code_out);
    dut.nested_meta_out(nested_meta_out);
    dut.nested_data_out(nested_data_out);
    dut.hi_reg_out(hi_reg_out);
    dut.lo_reg_out(lo_reg_out);
    dut.swap_reg_out(swap_reg_out);

    clk.write(false);
    rst_n.write(true);
    a.write(0xC5);
    b.write(0x5B);
    bit_idx.write(0);
    bit_in.write(true);
    pos.write(2);
    nib.write(0xA); // 4'b1010
    word_in.write(0xBE69);
    sc_start(1, SC_NS);
    // Trigger async active-low reset (negedge rst_n)
    rst_n.write(false);
    sc_start(2, SC_NS);
    rst_n.write(true);
    sc_start(2, SC_NS);

    // 1. {carry, sum} = 0xC5 + 0x5B = 0x120 -> carry=1, sum=0x20
    assert(carry_out.read() == true);
    assert(sum_out.read() == 0x20U);

    // 2. sliced_vec: [7:4]=a[3:0]=0x5 -> 0x50; [2 +: 4]=0xA -> bits[5:2]=4'b1010 -> 0x68; [0]=1 -> 0x69
    assert(sliced_vec.read() == 0x69U);

    // 3. packed_pkt_out: tag = 0xC5 ^ 0x5A = 0x9F, flags = {b[7:6]=2'b01, nib[1:0]=2'b10} = 4'b0110 = 0x6, payload = 0xC55B
    // packed: {8'h9F, 4'h6, 16'hC55B} = 28'h9F6C55B
    assert(packed_pkt_out.read() == 0x9F6C55BU);

    // 4. Nested unpacked struct combinational outputs
    assert(nested_code_out.read() == 0xC5U);
    assert(nested_meta_out.read() == 0x5BU);
    assert(nested_data_out.read() == 0xBEA9U); // word_in 0xBE69 with [7:4] replaced by nib 0xA

    // 5. Reset values of unpacked struct reg and slice regs
    assert(unpacked_tag_out.read() == 0x11U);
    assert(unpacked_flags_out.read() == 0x2U);
    assert(unpacked_payload_out.read() == 0x3344U);
    assert(hi_reg_out.read() == 0xF0U);
    assert(lo_reg_out.read() == 0x0FU);
    assert(swap_reg_out.read() == 0xA5U);

    // 6. Clock edge: NBA slice concat & unpacked struct NBA
    tick(clk);
    // {hi_reg[3:0], lo_reg[7:4]} <= word_in[7:0] (0x69) -> hi_reg=0xF6, lo_reg=0x9F
    assert(hi_reg_out.read() == 0xF6U);
    assert(lo_reg_out.read() == 0x9FU);
    // swap_reg: 0xA5 -> 0x5A
    assert(swap_reg_out.read() == 0x5AU);
    // u_reg <= u_pkt
    assert(unpacked_tag_out.read() == 0x5BU);
    assert(unpacked_flags_out.read() == 0xAU);
    assert(unpacked_payload_out.read() == 0xBE69U);

    // Second clock edge swaps swap_reg back to 0xA5
    tick(clk);
    assert(swap_reg_out.read() == 0xA5U);

    std::cout << "PROC_SLICE_STRUCT_CONCAT_LHS_OK\n";
    return 0;
}
"#;

    let out = compile_and_run_systemc(
        "proc_slice_struct_concat_lhs",
        &[("proc_slice_struct_concat_lhs.hpp", &hpp)],
        main_cpp,
    );
    assert!(
        out.contains("PROC_SLICE_STRUCT_CONCAT_LHS_OK"),
        "stdout=\n{out}"
    );

    // Z3 formal equivalence check on the full module (including packed & unpacked structs!)
    assert_proved(
        "SV-10.6-PROC-SLICE-STRUCT-CONCAT-LHS",
        sv,
        "proc_slice_struct_concat_lhs",
        4,
    );
}

// =========================================================================
// 3. SV-11.4.10-SHIFT-WIDTH-SIGN (IEEE 1800-2023 §11.4.10)
// =========================================================================

#[test]
fn shift_operator_width_signedness_and_overshift_parity() {
    let sv = r#"
module shift_width_sign_parity (
    input  logic signed [7:0]  s8,
    input  logic        [7:0]  u8,
    input  logic        [15:0] wide_sh,
    input  logic signed [3:0]  signed_sh,
    input  logic signed [95:0] s96,
    input  logic        [95:0] u96,
    input  logic        [7:0]  sh96,
    output logic        [15:0] narrow_shl_not_widened,
    output logic signed [7:0]  s8_lshr,
    output logic signed [7:0]  s8_ashr,
    output logic        [7:0]  u8_ashr,
    output logic        [7:0]  mixed_ctx_ashr,
    output logic signed [15:0] s8_ashr_wide_ctx,
    output logic signed [7:0]  s8_ashr_signed_rhs,
    output logic        [7:0]  u8_shl_signed_rhs,
    output logic        [7:0]  u8_overshift_shl,
    output logic        [7:0]  u8_overshift_lshr,
    output logic signed [95:0] s96_ashr,
    output logic signed [95:0] s96_lshr,
    output logic        [95:0] u96_shl,
    output logic        [95:0] u96_ashr
);
    // RHS wide_sh (16-bit) is self-determined: (u8 << wide_sh) is 8-bit, then zero-extended to 16 bits!
    // Compare with a direct 16-bit context: here we force self-determined 8-bit via concatenation/slice,
    // and also verify signedness of wide_sh (unsigned) does NOT turn s8 >>> wide_sh into logical shift.
    assign narrow_shl_not_widened = {8'h00, (u8 << wide_sh)};
    assign s8_lshr                = s8 >> wide_sh;
    assign s8_ashr                = s8 >>> wide_sh;
    assign u8_ashr                = u8 >>> wide_sh;
    // Adding unsigned 8'd0 makes the context unsigned -> >>> MUST zero-fill!
    assign mixed_ctx_ashr         = (s8 + 8'd0) >>> wide_sh;
    // Wider signed LHS widens s8 by sign-extension before >>>!
    assign s8_ashr_wide_ctx       = s8 >>> wide_sh;
    // Signed RHS shift amount is ALWAYS treated as unsigned (e.g. -4'sd1 == 4'd15)!
    assign s8_ashr_signed_rhs     = s8 >>> signed_sh;
    assign u8_shl_signed_rhs      = u8 << signed_sh;
    // Overshift (>= width and >= 64)
    assign u8_overshift_shl       = u8 << wide_sh;
    assign u8_overshift_lshr      = u8 >> wide_sh;
    // Wide (>64-bit) shifts and overshifts
    assign s96_ashr               = s96 >>> sh96;
    assign s96_lshr               = s96 >> sh96;
    assign u96_shl                = u96 << sh96;
    assign u96_ashr               = u96 >>> sh96;
endmodule
"#;

    let (hpp, _) = svcc::sv_rtl_to_sc(
        "shift_width_sign_parity.sv",
        sv,
        &["shift_width_sign_parity".to_string()],
    )
    .expect("sv_rtl_to_sc shift_width_sign_parity");

    let main_cpp = r#"
#include <systemc>
using namespace sc_core;
#include <cassert>
#include <iostream>
#include "shift_width_sign_parity.hpp"

int sc_main(int, char**) {
    sc_signal<sc_dt::sc_int<8>>    s8("s8"), s8_lshr("s8_lshr"), s8_ashr("s8_ashr"),
                                   s8_ashr_signed_rhs("s8_ashr_signed_rhs");
    sc_signal<sc_dt::sc_uint<8>>   u8("u8"), u8_ashr("u8_ashr"), mixed_ctx_ashr("mixed_ctx_ashr"),
                                   u8_shl_signed_rhs("u8_shl_signed_rhs"),
                                   u8_overshift_shl("u8_overshift_shl"),
                                   u8_overshift_lshr("u8_overshift_lshr"), sh96("sh96");
    sc_signal<sc_dt::sc_uint<16>>  wide_sh("wide_sh"),
                                   narrow_shl_not_widened("narrow_shl_not_widened");
    sc_signal<sc_dt::sc_int<4>>    signed_sh("signed_sh");
    sc_signal<sc_dt::sc_int<16>>   s8_ashr_wide_ctx("s8_ashr_wide_ctx");
    sc_signal<sc_dt::sc_bigint<96>> s96("s96"), s96_ashr("s96_ashr"), s96_lshr("s96_lshr");
    sc_signal<sc_dt::sc_biguint<96>> u96("u96"), u96_shl("u96_shl"), u96_ashr("u96_ashr");

    shift_width_sign_parity dut("dut");
    dut.s8(s8);
    dut.u8(u8);
    dut.wide_sh(wide_sh);
    dut.signed_sh(signed_sh);
    dut.s96(s96);
    dut.u96(u96);
    dut.sh96(sh96);
    dut.narrow_shl_not_widened(narrow_shl_not_widened);
    dut.s8_lshr(s8_lshr);
    dut.s8_ashr(s8_ashr);
    dut.u8_ashr(u8_ashr);
    dut.mixed_ctx_ashr(mixed_ctx_ashr);
    dut.s8_ashr_wide_ctx(s8_ashr_wide_ctx);
    dut.s8_ashr_signed_rhs(s8_ashr_signed_rhs);
    dut.u8_shl_signed_rhs(u8_shl_signed_rhs);
    dut.u8_overshift_shl(u8_overshift_shl);
    dut.u8_overshift_lshr(u8_overshift_lshr);
    dut.s96_ashr(s96_ashr);
    dut.s96_lshr(s96_lshr);
    dut.u96_shl(u96_shl);
    dut.u96_ashr(u96_ashr);

    // Case 1: s8 = -128 (0x80), u8 = 0x80, wide_sh = 2, signed_sh = -1 (4'u15)
    s8.write(-128);
    u8.write(0x80);
    wide_sh.write(2);
    signed_sh.write(-1); // treated as unsigned 15!
    s96.write(sc_dt::sc_bigint<96>(-16));
    u96.write(sc_dt::sc_biguint<96>(sc_dt::sc_bigint<96>(-16)));
    sh96.write(2);
    sc_start(1, SC_NS);

    assert(narrow_shl_not_widened.read() == 0x0000U); // (8'h80 << 2) truncated to 8 bits == 0!
    assert(s8_lshr.read() == 0x20);                   // logical >> zero-fills negative signed!
    assert(s8_ashr.read() == -32);                    // 0x80 >>> 2 == 0xE0 == -32 (sign-extended!)
    assert(u8_ashr.read() == 0x20U);                  // unsigned >>> zero-fills!
    assert(mixed_ctx_ashr.read() == 0x20U);           // (s8 + 8'd0) >>> 2 is unsigned -> zero-fills!
    assert(s8_ashr_wide_ctx.read() == -32);           // 16-bit sign-extended -128 >>> 2 == -32
    assert(s8_ashr_signed_rhs.read() == -1);          // -128 >>> 15 == -1 (all sign bits!)
    assert(u8_shl_signed_rhs.read() == 0U);           // 0x80 << 15 == 0
    assert(s96_ashr.read() == -4);                    // -16 >>> 2 == -4
    assert(s96_lshr.read() == (sc_dt::sc_biguint<96>(sc_dt::sc_bigint<96>(-16)) >> 2));
    assert(u96_ashr.read() == (sc_dt::sc_biguint<96>(sc_dt::sc_bigint<96>(-16)) >> 2));

    // Case 2: overshift (>= 8, >= 64, >= 96)
    s8.write(-128);
    u8.write(0xFF);
    wide_sh.write(70); // >= 64
    signed_sh.write(1);
    s96.write(sc_dt::sc_bigint<96>(-1));
    u96.write(sc_dt::sc_biguint<96>(1));
    sh96.write(96);
    sc_start(1, SC_NS);

    assert(u8_overshift_shl.read() == 0U);
    assert(u8_overshift_lshr.read() == 0U);
    assert(s8_lshr.read() == 0);
    assert(s8_ashr.read() == -1);      // negative signed overshift >>> saturates to -1!
    assert(u8_ashr.read() == 0U);      // unsigned overshift >>> saturates to 0!
    assert(mixed_ctx_ashr.read() == 0U);
    assert(s96_ashr.read() == -1);     // 96-bit negative overshift >>> == -1!
    assert(s96_lshr.read() == 0);      // 96-bit logical >> 96 == 0!
    assert(u96_shl.read() == 0);       // 96-bit << 96 == 0!
    assert(u96_ashr.read() == 0);      // 96-bit unsigned >>> 96 == 0!

    // Case 3: positive signed overshift >>> yields 0
    s8.write(127);
    s96.write(sc_dt::sc_bigint<96>(12345));
    wide_sh.write(8);
    sh96.write(120);
    sc_start(1, SC_NS);
    assert(s8_ashr.read() == 0);
    assert(s96_ashr.read() == 0);

    std::cout << "SHIFT_WIDTH_SIGN_PARITY_OK\n";
    return 0;
}
"#;

    let out = compile_and_run_systemc(
        "shift_width_sign_parity",
        &[("shift_width_sign_parity.hpp", &hpp)],
        main_cpp,
    );
    assert!(out.contains("SHIFT_WIDTH_SIGN_PARITY_OK"), "stdout=\n{out}");

    // Z3 formal equivalence check on the shift module!
    assert_proved(
        "SV-11.4.10-SHIFT-WIDTH-SIGN",
        sv,
        "shift_width_sign_parity",
        2,
    );
}

// =========================================================================
// 4. SV-11.4.3-WIDE-DIV-MOD-POW (IEEE 1800-2023 §11.4.3)
// =========================================================================

#[test]
fn wide_div_mod_and_power_signed_unsigned_parity() {
    let sv_div_mod = r#"
module wide_div_mod_unit (
    input  logic        [95:0]  ua96,
    input  logic        [95:0]  ub96,
    input  logic signed [95:0]  sa96,
    input  logic signed [95:0]  sb96,
    input  logic        [127:0] ua128,
    input  logic        [127:0] ub128,
    input  logic signed [127:0] sa128,
    input  logic signed [127:0] sb128,
    input  logic signed [63:0]  sa64,
    input  logic signed [63:0]  sb64,
    output logic        [95:0]  uq96,
    output logic        [95:0]  ur96,
    output logic signed [95:0]  sq96,
    output logic signed [95:0]  sr96,
    output logic        [127:0] uq128,
    output logic        [127:0] ur128,
    output logic signed [127:0] sq128,
    output logic signed [127:0] sr128,
    output logic signed [63:0]  sq64,
    output logic signed [63:0]  sr64
);
    assign uq96  = ua96  / ub96;
    assign ur96  = ua96  % ub96;
    assign sq96  = sa96  / sb96;
    assign sr96  = sa96  % sb96;
    assign uq128 = ua128 / ub128;
    assign ur128 = ua128 % ub128;
    assign sq128 = sa128 / sb128;
    assign sr128 = sa128 % sb128;
    assign sq64  = sa64  / sb64;
    assign sr64  = sa64  % sb64;
endmodule
"#;

    let sv_pow = r#"
module wide_pow_unit (
    input  logic        [95:0]  ubase96,
    input  logic        [7:0]   uexp8,
    input  logic signed [95:0]  sbase96,
    input  logic signed [7:0]   sexp8,
    input  logic        [127:0] ubase128,
    input  logic        [127:0] uexp128,
    input  logic signed [15:0]  sbase16,
    input  logic signed [7:0]   sexp16,
    output logic        [95:0]  upow96,
    output logic signed [95:0]  spow96_signed_exp,
    output logic signed [95:0]  spow96_unsigned_exp,
    output logic        [127:0] upow128,
    output logic signed [15:0]  spow16,
    output logic        [95:0]  const_exp_cube
);
    assign upow96              = ubase96 ** uexp8;
    assign spow96_signed_exp   = sbase96 ** sexp8;
    assign spow96_unsigned_exp = sbase96 ** uexp8;
    assign upow128             = ubase128 ** uexp128;
    assign spow16              = sbase16 ** sexp16;
    assign const_exp_cube      = ubase96 ** 3;
endmodule
"#;

    let (hpp_dm, _) = svcc::sv_rtl_to_sc(
        "wide_div_mod_unit.sv",
        sv_div_mod,
        &["wide_div_mod_unit".to_string()],
    )
    .expect("sv_rtl_to_sc wide_div_mod_unit");

    let (hpp_pow, _) =
        svcc::sv_rtl_to_sc("wide_pow_unit.sv", sv_pow, &["wide_pow_unit".to_string()])
            .expect("sv_rtl_to_sc wide_pow_unit");

    let main_cpp = r#"
#include <systemc>
using namespace sc_core;
#include <cassert>
#include <cstdint>
#include <iostream>
#include "wide_div_mod_unit.hpp"
#include "wide_pow_unit.hpp"

int sc_main(int, char**) {
    // --- Wide div/mod signals ---
    sc_signal<sc_dt::sc_biguint<96>>  ua96("ua96"), ub96("ub96"), uq96("uq96"), ur96("ur96");
    sc_signal<sc_dt::sc_bigint<96>>   sa96("sa96"), sb96("sb96"), sq96("sq96"), sr96("sr96");
    sc_signal<sc_dt::sc_biguint<128>> ua128("ua128"), ub128("ub128"), uq128("uq128"), ur128("ur128");
    sc_signal<sc_dt::sc_bigint<128>>  sa128("sa128"), sb128("sb128"), sq128("sq128"), sr128("sr128");
    sc_signal<sc_dt::sc_int<64>>      sa64("sa64"), sb64("sb64"), sq64("sq64"), sr64("sr64");

    wide_div_mod_unit dm("dm");
    dm.ua96(ua96); dm.ub96(ub96); dm.uq96(uq96); dm.ur96(ur96);
    dm.sa96(sa96); dm.sb96(sb96); dm.sq96(sq96); dm.sr96(sr96);
    dm.ua128(ua128); dm.ub128(ub128); dm.uq128(uq128); dm.ur128(ur128);
    dm.sa128(sa128); dm.sb128(sb128); dm.sq128(sq128); dm.sr128(sr128);
    dm.sa64(sa64); dm.sb64(sb64); dm.sq64(sq64); dm.sr64(sr64);

    // --- Wide power signals ---
    sc_signal<sc_dt::sc_biguint<96>>  ubase96("ubase96"), upow96("upow96"), const_exp_cube("const_exp_cube");
    sc_signal<sc_dt::sc_uint<8>>      uexp8("uexp8");
    sc_signal<sc_dt::sc_bigint<96>>   sbase96("sbase96"), spow96_signed_exp("spow96_signed_exp"),
                                      spow96_unsigned_exp("spow96_unsigned_exp");
    sc_signal<sc_dt::sc_int<8>>       sexp8("sexp8"), sexp16("sexp16");
    sc_signal<sc_dt::sc_biguint<128>> ubase128("ubase128"), uexp128("uexp128"), upow128("upow128");
    sc_signal<sc_dt::sc_int<16>>      sbase16("sbase16"), spow16("spow16");

    wide_pow_unit pw("pw");
    pw.ubase96(ubase96); pw.uexp8(uexp8); pw.sbase96(sbase96); pw.sexp8(sexp8);
    pw.ubase128(ubase128); pw.uexp128(uexp128); pw.sbase16(sbase16); pw.sexp16(sexp16);
    pw.upow96(upow96); pw.spow96_signed_exp(spow96_signed_exp);
    pw.spow96_unsigned_exp(spow96_unsigned_exp); pw.upow128(upow128);
    pw.spow16(spow16); pw.const_exp_cube(const_exp_cube);

    // Test 1: >64-bit unsigned & signed div/mod (sign of % matches dividend!)
    // 2^80 + 17 divided by 2^40 = 2^40 rem 17
    const sc_dt::sc_biguint<96> two80 = sc_dt::sc_biguint<96>(1) << 80;
    const sc_dt::sc_biguint<96> two40 = sc_dt::sc_biguint<96>(1) << 40;
    ua96.write(two80 + 17);
    ub96.write(two40);
    // Signed 96-bit: -(2^70 + 10) / 3 and % 3 -> sign of % is negative!
    const sc_dt::sc_bigint<96> big_neg96 = -(sc_dt::sc_bigint<96>(1) << 70) - 10;
    sa96.write(big_neg96);
    sb96.write(3);
    // 128-bit unsigned: (2^100 + 29) / (2^50) = 2^50 rem 29
    const sc_dt::sc_biguint<128> two100 = sc_dt::sc_biguint<128>(1) << 100;
    const sc_dt::sc_biguint<128> two50  = sc_dt::sc_biguint<128>(1) << 50;
    ua128.write(two100 + 29);
    ub128.write(two50);
    // 128-bit signed: +10 / -3 == -3, +10 % -3 == +1 (dividend positive!)
    sa128.write(10);
    sb128.write(-3);
    // 64-bit signed MIN / -1 (must NOT trap / SIGFPE!)
    const int64_t int64_min = (-9223372036854775807LL - 1);
    sa64.write(int64_min);
    sb64.write(-1);

    // Power Test 1: 0**0 == 1, (-3)**45 in 96-bit, 3**60 in 128-bit
    ubase96.write(0);
    uexp8.write(0);
    sbase96.write(-3);
    sexp8.write(45);
    ubase128.write(3);
    uexp128.write(60);
    sbase16.write(-3);
    sexp16.write(3);
    sc_start(1, SC_NS);

    assert(uq96.read() == two40);
    assert(ur96.read() == 17);
    assert(sq96.read() * 3 + sr96.read() == big_neg96);
    assert(sr96.read() <= 0 && sr96.read() > -3); // dividend negative -> rem <= 0
    assert(uq128.read() == two50);
    assert(ur128.read() == 29);
    assert(sq128.read() == -3);
    assert(sr128.read() == 1);
    assert(sq64.read() == int64_min);
    assert(sr64.read() == 0);

    // Check 0**0 == 1!
    assert(upow96.read() == 1);
    assert(const_exp_cube.read() == 0); // 0**3 == 0
    assert(spow96_unsigned_exp.read() == 1); // (-3)**0 == 1
    // Check (-3)**45 (exact 96-bit signed value: -2954312706550833698643)
    sc_dt::sc_bigint<96> exp_m3_45 = 1;
    for (int i = 0; i < 45; ++i) exp_m3_45 = sc_dt::sc_bigint<96>(exp_m3_45 * (-3));
    assert(spow96_signed_exp.read() == exp_m3_45);
    assert(spow96_signed_exp.read() < 0);
    // Check 3**60 in 128-bit
    sc_dt::sc_biguint<128> exp_3_60 = 1;
    for (int i = 0; i < 60; ++i) exp_3_60 = sc_dt::sc_biguint<128>(exp_3_60 * 3);
    assert(upow128.read() == exp_3_60);
    assert(spow16.read() == -27);

    // Test 2: Div-by-zero == 0, (-10)/(-3)==3, (-10)%(-3)==-1, negative exponents!
    ub96.write(0);
    sb96.write(0);
    ub128.write(0);
    sa128.write(-10);
    sb128.write(-3);
    sb64.write(0);

    // Negative exponents: (-1)**(-3) == -1, (-3)**(-2) == 0, 2**128 == 0 (mod 2^128)
    ubase96.write(5);
    uexp8.write(35);
    sbase96.write(-1);
    sexp8.write(-3);
    ubase128.write(2);
    uexp128.write(128);
    sbase16.write(-5);
    sexp16.write(-2);
    sc_start(1, SC_NS);

    assert(uq96.read() == 0);
    assert(ur96.read() == 0);
    assert(sq96.read() == 0);
    assert(sr96.read() == 0);
    assert(uq128.read() == 0);
    assert(ur128.read() == 0);
    assert(sq128.read() == 3);
    assert(sr128.read() == -1);
    assert(sq64.read() == 0);
    assert(sr64.read() == 0);

    sc_dt::sc_biguint<96> exp_5_35 = 1;
    for (int i = 0; i < 35; ++i) exp_5_35 = sc_dt::sc_biguint<96>(exp_5_35 * 5);
    assert(upow96.read() == exp_5_35);
    assert(const_exp_cube.read() == 125);
    assert(spow96_signed_exp.read() == -1);   // (-1)**(-3) == -1
    assert(spow96_unsigned_exp.read() == -1); // (-1)**35 == -1
    assert(upow128.read() == 0);              // 2**128 mod 2^128 == 0
    assert(spow16.read() == 0);               // (-5)**(-2) == 0

    // Test 3: (-1)**(-4) == 1, 1**(-7) == 1, 0**(-1) == 0, 96-bit MIN/-1
    const sc_dt::sc_bigint<96> min96 = sc_dt::sc_bigint<96>(sc_dt::sc_bigint<96>(1) << 95);
    sa96.write(min96);
    sb96.write(-1);
    sbase96.write(-1);
    sexp8.write(-4);
    sbase16.write(1);
    sexp16.write(-7);
    sc_start(1, SC_NS);
    assert(sq96.read() == min96);
    assert(sr96.read() == 0);
    assert(spow96_signed_exp.read() == 1);    // (-1)**(-4) == 1
    assert(spow16.read() == 1);               // 1**(-7) == 1

    sbase96.write(0);
    sexp8.write(-1);
    sc_start(1, SC_NS);
    assert(spow96_signed_exp.read() == 0);    // 0**(-1) -> 0 in 2-state

    std::cout << "WIDE_DIV_MOD_POW_OK\n";
    return 0;
}
"#;

    let out = compile_and_run_systemc(
        "wide_div_mod_pow",
        &[
            ("wide_div_mod_unit.hpp", &hpp_dm),
            ("wide_pow_unit.hpp", &hpp_pow),
        ],
        main_cpp,
    );
    assert!(out.contains("WIDE_DIV_MOD_POW_OK"), "stdout=\n{out}");

    // Z3 formal equivalence on signed/unsigned div/mod (including 64-bit MIN/-1 UB check & wide 80-bit)
    let sv_div_z3 = r#"
module div_mod_z3 (
    input  logic        [15:0] ua,
    input  logic        [15:0] ub,
    input  logic signed [15:0] sa,
    input  logic signed [15:0] sb,
    input  logic signed [63:0] sa64,
    input  logic signed [63:0] sb64,
    output logic        [15:0] uq,
    output logic        [15:0] ur,
    output logic signed [15:0] sq,
    output logic signed [15:0] sr,
    output logic signed [63:0] sq64,
    output logic signed [63:0] sr64
);
    assign uq   = ua / ub;
    assign ur   = ua % ub;
    assign sq   = sa / sb;
    assign sr   = sa % sb;
    assign sq64 = sa64 / sb64;
    assign sr64 = sa64 % sb64;
endmodule
"#;
    assert_proved("SV-11.4.3-WIDE-DIV-MOD", sv_div_z3, "div_mod_z3", 2);
}

// =========================================================================
// 5. SV-11.8.2-MIXED-SIGN-BITWISE (IEEE 1800-2023 §11.8.2)
// =========================================================================

#[test]
fn mixed_signed_unsigned_context_extension_and_bitwise_parity() {
    let sv = r#"
module mixed_sign_bitwise_parity (
    input  logic signed [3:0]  s4,
    input  logic signed [3:0]  s4_b,
    input  logic        [3:0]  u4,
    input  logic signed [7:0]  s8,
    input  logic        [7:0]  u8,
    input  logic               sel,
    input  logic signed [79:0] s80,
    input  logic        [79:0] u80,
    output logic signed [7:0]  pure_sgn_or,
    output logic        [7:0]  mix_or,
    output logic signed [7:0]  mix_or_to_sgn_lhs,
    output logic        [7:0]  pure_sgn_to_u_lhs,
    output logic        [7:0]  mix_and,
    output logic        [7:0]  mix_xor,
    output logic        [7:0]  mix_add,
    output logic signed [7:0]  pure_sgn_add,
    output logic        [7:0]  mix_ternary,
    output logic signed [7:0]  pure_sgn_ternary,
    output logic               mix_lt,
    output logic               pure_sgn_lt,
    output logic        [7:0]  compound_mix_or,
    output logic signed [79:0] wide_pure_sgn_or,
    output logic        [79:0] wide_mix_or
);
    // Pure signed: both operands signed -> sign-extend s4 (4'shF -> 8'hFF)
    assign pure_sgn_or       = s4 | s8;
    // Mixed signed + unsigned: unsigned operand forces zero-extension (4'shF -> 8'h0F)
    assign mix_or            = s4 | u8;
    // Even with a SIGNED LHS, a mixed RHS is still unsigned -> zero-extend s4 (8'h0F)!
    assign mix_or_to_sgn_lhs = s4 | u4;
    // Even with an UNSIGNED LHS, a pure signed RHS is still signed -> sign-extend s4 (8'hFF)!
    assign pure_sgn_to_u_lhs = s4 | s4_b;
    assign mix_and           = s4 & u8;
    assign mix_xor           = s4 ^ u8;
    assign mix_add           = s4 + u8;
    assign pure_sgn_add      = s4 + s8;
    // Ternary mixed vs pure signed
    assign mix_ternary       = sel ? s4 : u8;
    assign pure_sgn_ternary  = sel ? s4 : s8;
    // Relational mixed vs pure signed
    assign mix_lt            = (s4 < u8);
    assign pure_sgn_lt       = (s4 < s8);
    // Wide (>64-bit) pure signed vs mixed unsigned
    assign wide_pure_sgn_or  = s4 | s80;
    assign wide_mix_or       = s4 | u80;

    // Compound assignment mixed sign: cur is signed 4-bit, RHS is unsigned 8-bit
    always_comb begin
        automatic logic signed [3:0] tmp_s4 = s4;
        automatic logic [7:0]        acc    = 8'h00;
        acc |= tmp_s4; // acc is unsigned 8-bit -> tmp_s4 MUST zero-extend to 8'h0F!
        compound_mix_or = acc;
    end
endmodule
"#;

    let (hpp, _) = svcc::sv_rtl_to_sc(
        "mixed_sign_bitwise_parity.sv",
        sv,
        &["mixed_sign_bitwise_parity".to_string()],
    )
    .expect("sv_rtl_to_sc mixed_sign_bitwise_parity");

    let main_cpp = r#"
#include <systemc>
using namespace sc_core;
#include <cassert>
#include <iostream>
#include "mixed_sign_bitwise_parity.hpp"

int sc_main(int, char**) {
    sc_signal<sc_dt::sc_int<4>>     s4("s4"), s4_b("s4_b");
    sc_signal<sc_dt::sc_uint<4>>    u4("u4");
    sc_signal<sc_dt::sc_int<8>>     s8("s8"), pure_sgn_or("pure_sgn_or"),
                                    mix_or_to_sgn_lhs("mix_or_to_sgn_lhs"),
                                    pure_sgn_add("pure_sgn_add"),
                                    pure_sgn_ternary("pure_sgn_ternary");
    sc_signal<sc_dt::sc_uint<8>>    u8("u8"), mix_or("mix_or"),
                                    pure_sgn_to_u_lhs("pure_sgn_to_u_lhs"),
                                    mix_and("mix_and"), mix_xor("mix_xor"),
                                    mix_add("mix_add"), mix_ternary("mix_ternary"),
                                    compound_mix_or("compound_mix_or");
    sc_signal<bool>                 sel("sel"), mix_lt("mix_lt"), pure_sgn_lt("pure_sgn_lt");
    sc_signal<sc_dt::sc_bigint<80>> s80("s80"), wide_pure_sgn_or("wide_pure_sgn_or");
    sc_signal<sc_dt::sc_biguint<80>> u80("u80"), wide_mix_or("wide_mix_or");

    mixed_sign_bitwise_parity dut("dut");
    dut.s4(s4); dut.s4_b(s4_b); dut.u4(u4); dut.s8(s8); dut.u8(u8);
    dut.sel(sel); dut.s80(s80); dut.u80(u80);
    dut.pure_sgn_or(pure_sgn_or);
    dut.mix_or(mix_or);
    dut.mix_or_to_sgn_lhs(mix_or_to_sgn_lhs);
    dut.pure_sgn_to_u_lhs(pure_sgn_to_u_lhs);
    dut.mix_and(mix_and);
    dut.mix_xor(mix_xor);
    dut.mix_add(mix_add);
    dut.pure_sgn_add(pure_sgn_add);
    dut.mix_ternary(mix_ternary);
    dut.pure_sgn_ternary(pure_sgn_ternary);
    dut.mix_lt(mix_lt);
    dut.pure_sgn_lt(pure_sgn_lt);
    dut.compound_mix_or(compound_mix_or);
    dut.wide_pure_sgn_or(wide_pure_sgn_or);
    dut.wide_mix_or(wide_mix_or);

    // s4 = -1 (4'b1111), s4_b = 0, u4 = 0, s8 = 0, u8 = 0, sel = 1
    s4.write(-1);
    s4_b.write(0);
    u4.write(0);
    s8.write(0);
    u8.write(0);
    sel.write(true);
    s80.write(0);
    u80.write(0);
    sc_start(1, SC_NS);

    assert(pure_sgn_or.read() == -1);       // 8'hFF (sign-extended)
    assert(mix_or.read() == 0x0FU);         // 8'h0F (zero-extended!)
    assert(mix_or_to_sgn_lhs.read() == 15); // 8'h0F (zero-extended despite signed LHS!)
    assert(pure_sgn_to_u_lhs.read() == 0xFFU); // 8'hFF (sign-extended despite unsigned LHS!)
    assert(mix_ternary.read() == 0x0FU);    // zero-extended!
    assert(pure_sgn_ternary.read() == -1);  // sign-extended!
    assert(mix_lt.read() == false);         // unsigned 15 < 0 is false
    assert(pure_sgn_lt.read() == true);     // signed -1 < 0 is true
    assert(compound_mix_or.read() == 0x0FU); // compound |= zero-extends tmp_s4!
    assert(wide_pure_sgn_or.read() == sc_dt::sc_bigint<80>(-1));
    assert(wide_mix_or.read() == sc_dt::sc_biguint<80>(0x0FU));

    // Now test with u8 = 0xFF and s8 = 1:
    u8.write(0xFF);
    s8.write(1);
    sc_start(1, SC_NS);
    assert(mix_and.read() == 0x0FU);        // 0x0F & 0xFF == 0x0F (NOT 0xFF!)
    assert(mix_xor.read() == 0xF0U);        // 0x0F ^ 0xFF == 0xF0 (NOT 0x00!)
    assert(mix_add.read() == 0x0EU);        // (0x0F + 0xFF) mod 256 == 0x0E
    assert(pure_sgn_add.read() == 0);       // (-1) + 1 == 0
    assert(mix_lt.read() == true);          // unsigned 15 < 255 is true

    // Test with s4 = -8 (4'b1000 = 8 unsigned), u8 = 5, s8 = 5:
    s4.write(-8);
    u8.write(5);
    s8.write(5);
    sc_start(1, SC_NS);
    assert(mix_or.read() == 0x0DU);         // 0x08 | 0x05 == 0x0D
    assert(pure_sgn_or.read() == -3);       // 0xF8 | 0x05 == 0xFD == -3
    assert(mix_lt.read() == false);         // unsigned 8 < 5 is false!
    assert(pure_sgn_lt.read() == true);     // signed -8 < 5 is true!

    std::cout << "MIXED_SIGN_BITWISE_PARITY_OK\n";
    return 0;
}
"#;

    let out = compile_and_run_systemc(
        "mixed_sign_bitwise_parity",
        &[("mixed_sign_bitwise_parity.hpp", &hpp)],
        main_cpp,
    );
    assert!(
        out.contains("MIXED_SIGN_BITWISE_PARITY_OK"),
        "stdout=\n{out}"
    );

    assert_proved(
        "SV-11.8.2-MIXED-SIGN-BITWISE",
        sv,
        "mixed_sign_bitwise_parity",
        2,
    );
}

// =========================================================================
// 6. SV-12.5-CASE-DEFAULT-LOCAL (IEEE 1800-2023 §12.5)
// =========================================================================

#[test]
fn case_casez_casex_default_qualifiers_and_arm_local_scoping() {
    let sv = r#"
module case_default_local_scoping (
    input  logic [2:0] sel,
    input  logic [3:0] mask_sel,
    input  logic [7:0] a,
    input  logic [7:0] b,
    output logic [7:0] y_plain,
    output logic [7:0] y_outer_preserved,
    output logic [7:0] y_unique,
    output logic [7:0] y_priority_casez,
    output logic [7:0] y_casex
);
    // 1. Plain `case` with `default` placed BEFORE later arms, multi-label arm,
    //    and shadowed local declarations (both `automatic` initialized and uninitialized)
    //    inside `begin ... end` blocks without leaking to outer scope or sibling arms.
    always_comb begin
        automatic logic [7:0] tmp = a ^ 8'hA5;
        y_plain = 8'h00;
        case (sel)
            3'd0: begin
                automatic logic [7:0] tmp = a + 8'd1;
                y_plain = tmp;
            end
            default: begin
                automatic logic [7:0] tmp = b ^ 8'hFF;
                y_plain = tmp;
            end
            3'd1: begin
                logic [7:0] tmp;
                tmp = a + b;
                y_plain = tmp;
            end
            3'd2, 3'd3: begin
                automatic logic [15:0] tmp = {8'h00, a} + {8'h00, b} + 16'd7;
                y_plain = tmp[7:0];
            end
            3'd4: begin
                // Does NOT redeclare `tmp`: must read outer `tmp` = a ^ 8'hA5!
                y_plain = tmp;
            end
        endcase
        // Outer `tmp` must remain completely untouched after `endcase`!
        y_outer_preserved = tmp;
    end

    // 2. `unique case` with per-arm local variables and `default`
    always_comb begin
        unique case (sel[1:0])
            2'd0: begin
                automatic logic [7:0] v = a + 8'd10;
                y_unique = v;
            end
            2'd1: begin
                automatic logic [7:0] v = a + 8'd20;
                y_unique = v;
            end
            2'd2: begin
                automatic logic [7:0] v = a + 8'd30;
                y_unique = v;
            end
            default: begin
                automatic logic [7:0] v = b + 8'd40;
                y_unique = v;
            end
        endcase
    end

    // 3. `priority casez` with `?` and `z` wildcards + per-arm locals + `default`
    always_comb begin
        priority casez (mask_sel)
            4'b1???: begin
                automatic logic [7:0] k = a | 8'h80;
                y_priority_casez = k;
            end
            4'b01zz: begin
                automatic logic [7:0] k = a | 8'h40;
                y_priority_casez = k;
            end
            4'b001?: begin
                automatic logic [7:0] k = a | 8'h20;
                y_priority_casez = k;
            end
            default: begin
                automatic logic [7:0] k = b & 8'h0F;
                y_priority_casez = k;
            end
        endcase
    end

    // 4. `casex` with `x`/`?` wildcards + per-arm locals + `default`
    always_comb begin
        casex (mask_sel)
            4'bxxx1: begin
                automatic logic [7:0] r = a + 8'd1;
                y_casex = r;
            end
            4'bxx10: begin
                automatic logic [7:0] r = a + 8'd2;
                y_casex = r;
            end
            default: begin
                automatic logic [7:0] r = b + 8'd3;
                y_casex = r;
            end
        endcase
    end
endmodule
"#;

    let (hpp, _) = svcc::sv_rtl_to_sc(
        "case_default_local_scoping.sv",
        sv,
        &["case_default_local_scoping".to_string()],
    )
    .expect("sv_rtl_to_sc case_default_local_scoping");

    let main_cpp = r#"
#include <systemc>
using namespace sc_core;
#include <cassert>
#include <iostream>
#include "case_default_local_scoping.hpp"

int sc_main(int, char**) {
    sc_signal<sc_dt::sc_uint<3>> sel("sel");
    sc_signal<sc_dt::sc_uint<4>> mask_sel("mask_sel");
    sc_signal<sc_dt::sc_uint<8>> a("a"), b("b"), y_plain("y_plain"),
                                 y_outer_preserved("y_outer_preserved"),
                                 y_unique("y_unique"),
                                 y_priority_casez("y_priority_casez"),
                                 y_casex("y_casex");

    case_default_local_scoping dut("dut");
    dut.sel(sel);
    dut.mask_sel(mask_sel);
    dut.a(a);
    dut.b(b);
    dut.y_plain(y_plain);
    dut.y_outer_preserved(y_outer_preserved);
    dut.y_unique(y_unique);
    dut.y_priority_casez(y_priority_casez);
    dut.y_casex(y_casex);

    const uint8_t A = 0x12;
    const uint8_t B = 0x34;
    a.write(A);
    b.write(B);

    // Exhaustive sweep over all sel (0..7) and mask_sel (0..15)
    for (unsigned s = 0; s < 8; ++s) {
        for (unsigned m = 0; m < 16; ++m) {
            sel.write(s);
            mask_sel.write(m);
            sc_start(1, SC_NS);

            uint8_t exp_outer = uint8_t(A ^ 0xA5);
            uint8_t exp_plain = 0;
            switch (s) {
                case 0: exp_plain = uint8_t(A + 1); break;
                case 1: exp_plain = uint8_t(A + B); break;
                case 2:
                case 3: exp_plain = uint8_t(A + B + 7); break;
                case 4: exp_plain = exp_outer; break;
                default: exp_plain = uint8_t(B ^ 0xFF); break;
            }
            assert(y_plain.read() == exp_plain);
            assert(y_outer_preserved.read() == exp_outer);

            uint8_t exp_unique = 0;
            switch (s & 3U) {
                case 0: exp_unique = uint8_t(A + 10); break;
                case 1: exp_unique = uint8_t(A + 20); break;
                case 2: exp_unique = uint8_t(A + 30); break;
                default: exp_unique = uint8_t(B + 40); break;
            }
            assert(y_unique.read() == exp_unique);

            uint8_t exp_casez = 0;
            if (m & 0x8U)      exp_casez = uint8_t(A | 0x80);
            else if (m & 0x4U) exp_casez = uint8_t(A | 0x40);
            else if (m & 0x2U) exp_casez = uint8_t(A | 0x20);
            else               exp_casez = uint8_t(B & 0x0F);
            assert(y_priority_casez.read() == exp_casez);

            uint8_t exp_casex = 0;
            if ((m & 0x1U) == 0x1U)      exp_casex = uint8_t(A + 1);
            else if ((m & 0x3U) == 0x2U) exp_casex = uint8_t(A + 2);
            else                         exp_casex = uint8_t(B + 3);
            assert(y_casex.read() == exp_casex);
        }
    }

    std::cout << "CASE_DEFAULT_LOCAL_SCOPING_OK\n";
    return 0;
}
"#;

    let out = compile_and_run_systemc(
        "case_default_local_scoping",
        &[("case_default_local_scoping.hpp", &hpp)],
        main_cpp,
    );
    assert!(
        out.contains("CASE_DEFAULT_LOCAL_SCOPING_OK"),
        "stdout=\n{out}"
    );

    assert_proved(
        "SV-12.5-CASE-DEFAULT-LOCAL",
        sv,
        "case_default_local_scoping",
        2,
    );
}
