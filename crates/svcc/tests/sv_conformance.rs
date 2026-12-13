//! IEEE 1800-2023 SystemVerilog positive & negative conformance tests for `svcc`.
//!
//! Covers all 18 IEEE 1800-2023 SV clauses:
//! - Positive (10): `SV-5.9-TRIPLE-QUOTE`, `SV-6.21-IMPLICIT-STATIC-INIT`,
//!   `SV-7.2.2-UNPACKED-STRUCT-DEFAULT`, `SV-7.8-AGGREGATE-ASSOC-QUEUE`,
//!   `SV-8.25-PARAM-CLASS-MIXIN`, `SV-8.26-INTERFACE-CLASS-IMPLEMENTS`,
//!   `SV-11.4.14-STREAMING-OPS`, `SV-12.7.3-FOREACH-MULTIDIM`,
//!   `SV-34-PROTECT-ENVELOPE`, `SV-35-DPI-VPI-API`.
//! - Negative (8): `SV-6.7.1-TWO-STATE-NET-NEG`, `SV-6.21-IMPLICIT-STATIC-INIT-NEG`,
//!   `SV-7.2.2-UNPACKED-STRUCT-DEFAULT-NEG`, `SV-8.7-CLASS-NEW-EXPR-NEG`,
//!   `SV-8.26-INTERFACE-CLASS-IMPLEMENTS-NEG`, `SV-9.2.2.4-ALWAYS-FF-MULTIDRIVER-NEG`,
//!   `SV-12.7.3-FOREACH-MULTIDIM-NEG`, `SV-14.12-DEFAULT-CLOCKING-NEG`.

use std::path::{Path, PathBuf};
use std::process::Command;
use svcc::cosim::{run_cosim, CosimOptions};
use svcc::prove::{prove_rtl, RtlProveOptions};
use svcc_emit_sc::ScEmitter;
use svcc_equiv::pair::PairVerdict;
use svcc_front_sv::hdl_lower::lower_hdl_design;
use svcc_front_sv::SvFrontend;
use svcc_ir::{BackendEmitter, Frontend};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("svcc-svconf-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("mkdir");
    d
}

fn compile_and_run_cpp(tag: &str, cpp_sources: &[(&str, &str)], extra_flags: &[&str]) -> String {
    let dir = temp_dir(tag);
    let shims = workspace_root().join("testdata/cpp_shims");
    let mut paths = Vec::new();
    for (name, content) in cpp_sources {
        let p = dir.join(name);
        std::fs::write(&p, content).expect("write source");
        if name.ends_with(".cpp") || name.ends_with(".c") {
            paths.push(p);
        }
    }
    let bin = dir.join("runner");
    let mut cmd = Command::new("clang++");
    cmd.arg("-std=c++17")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-Wno-unused-parameter")
        .arg(format!("-I{}", dir.display()))
        .arg(format!("-I{}", shims.display()));
    for f in extra_flags {
        cmd.arg(f);
    }
    for p in &paths {
        cmd.arg(p);
    }
    cmd.arg("-o").arg(&bin);
    let out = cmd.output().expect("spawn clang++");
    assert!(
        out.status.success(),
        "clang++ failed for {tag}:\nSTDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(&bin).output().expect("run binary");
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "binary failed for {tag}:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    stdout
}

// =========================================================================
// Positive IEEE 1800-2023 SV Clauses (10)
// =========================================================================

#[test]
fn sv_5_9_triple_quote_multiline_string_literal() {
    let sv_class = r#"
module triple_quote_str_demo(
    input  logic [7:0] a,
    output logic [7:0] y
);
    localparam string BANNER = """
Hello "IEEE 1800-2023"
Triple-quoted literal!
""";
    always_comb begin
        y = a ^ 8'h5A;
    end
endmodule
"#;
    let (ir, _) = SvFrontend::new()
        .lower_str("triple_quote_str.sv", sv_class)
        .expect("SvFrontend accepts triple-quoted multiline string");
    assert!(ir.module_names.iter().any(|m| m == "triple_quote_str_demo"));

    // Synthesizable RTL module containing a triple-quoted multiline literal in a report task:
    let sv_rtl = r#"
module triple_quote_rtl(
    input  logic [7:0] a,
    output logic [7:0] y
);
    initial $display("""
RTL banner "line 1"
line 2
""");
    always_comb begin
        y = a ^ 8'h5A;
    end
endmodule
"#;
    let rep = prove_rtl("triple_quote_rtl.sv", sv_rtl, &RtlProveOptions::default())
        .expect("prove_rtl on triple-quoted RTL module");
    assert_eq!(
        rep.generated_cpp.as_ref().map(|r| r.verdict),
        Some(PairVerdict::ProvedInductive),
        "report: {rep:?}"
    );
}

#[test]
fn sv_6_21_explicit_static_local_persists_and_proves_z3_and_cosim() {
    let sv = r#"
module static_local_acc(
    input  logic       clk,
    input  logic       rst_n,
    input  logic [7:0] din,
    output logic [7:0] dout
);
    always_ff @(posedge clk or negedge rst_n) begin
        static logic [7:0] acc = 8'd0;
        if (!rst_n) begin
            acc  <= 8'd0;
            dout <= 8'd0;
        end else begin
            acc  <= acc + din;
            dout <= acc;
        end
    end
endmodule
"#;
    // Verify `svcc` lowers explicit `static` local to persistent module-level `sc_signal` state.
    let design =
        lower_hdl_design("static_local_acc.sv", sv, &[]).expect("lower explicit static local");
    let top = design.module("static_local_acc").expect("top module");
    assert!(
        top.signals
            .iter()
            .any(|s| s.name == "static_acc" && s.init.is_some()),
        "explicit static local must promote to initialized module signal: {:?}",
        top.signals
    );
    let sc_hdr = svcc_emit_sc::hdl_emit::emit_hdl_design(&design)
        .expect("emit SystemC for explicit static local");
    assert!(
        sc_hdr.contains("sc_signal<sc_dt::sc_uint<8>> static_acc"),
        "expected persistent sc_signal for static local:\n{sc_hdr}"
    );

    // Formal Z3 inductive equivalence proof against svlang netlist/Btor2.
    let rep = prove_rtl("static_local_acc.sv", sv, &RtlProveOptions::default())
        .expect("prove_rtl on explicit static local");
    assert_eq!(
        rep.generated_cpp.as_ref().map(|r| r.verdict),
        Some(PairVerdict::ProvedInductive),
        "report: {rep:?}"
    );

    // Differential Verilator 5.054 cosim proves cycle-accurate persistence across 128 steps.
    let dir = temp_dir("static_local");
    let sv_path = dir.join("static_local_acc.sv");
    std::fs::write(&sv_path, sv).expect("write sv");
    let cosim = run_cosim(
        &sv_path.to_string_lossy(),
        &CosimOptions {
            design_args: Vec::new(),
            top: None,
            steps: 128,
            seed: 0x6210,
            work_dir: None,
            header: None,
        },
    )
    .expect("run_cosim on explicit static local");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(cosim.comparisons > 0, "cosim had zero comparisons");
}

#[test]
fn sv_7_2_2_unpacked_struct_default_emits_and_executes_cpp() {
    let sv = r#"
typedef struct {
    int a = 42;
    bit [7:0] b = 8'hA5;
} cfg_t;
"#;
    let (ir, _) = SvFrontend::new()
        .lower_str("unpacked_struct_default.sv", sv)
        .expect("lower unpacked struct with defaults");
    assert_eq!(ir.structs.len(), 1);
    let emitted = ScEmitter::new().emit(&ir).expect("emit C++ struct");
    assert!(
        emitted.contains("struct cfg_t"),
        "missing struct cfg_t:\n{emitted}"
    );

    let main_cpp = format!(
        r#"
#include <cassert>
#include <iostream>
{emitted}
int main() {{
    cfg_t c{{}};
    assert(c.a == 42);
    assert(c.b == 0xA5);
    std::cout << "STRUCT_DEFAULT_OK:" << c.a << ":" << (int)c.b << "\n";
    return 0;
}}
"#
    );
    let stdout = compile_and_run_cpp("sv_7_2_2", &[("main.cpp", &main_cpp)], &[]);
    assert!(
        stdout.contains("STRUCT_DEFAULT_OK:42:165"),
        "stdout: {stdout}"
    );
}

#[test]
fn sv_7_8_aggregate_dynamic_queue_assoc_arrays_compile_and_execute() {
    let sv = r#"
class pkt_store;
    int da[];
    bit [7:0] q[$];
    int aa[string];
endclass
"#;
    let (ir, _) = SvFrontend::new()
        .lower_str("aggregates.sv", sv)
        .expect("lower dynamic/queue/assoc arrays");
    let emitted = ScEmitter::new().emit(&ir).expect("emit aggregates");
    assert!(
        emitted.contains("std::vector"),
        "missing std::vector:\n{emitted}"
    );
    assert!(
        emitted.contains("std::deque"),
        "missing std::deque:\n{emitted}"
    );
    assert!(emitted.contains("std::map"), "missing std::map:\n{emitted}");

    let main_cpp = format!(
        r#"
#include <cassert>
#include <iostream>
{emitted}
int main() {{
    pkt_store s;
    s.da.push_back(10);
    s.da.push_back(20);
    s.q.push_back(0xAB);
    s.q.push_front(0xCD);
    s.aa["alpha"] = 7;
    s.aa["beta"] = 99;
    assert(s.da.size() == 2 && s.da[1] == 20);
    assert(s.q.size() == 2 && s.q.front() == 0xCD && s.q.back() == 0xAB);
    assert(s.aa["alpha"] == 7 && s.aa["beta"] == 99);
    std::cout << "AGGREGATES_OK\n";
    return 0;
}}
"#
    );
    let stdout = compile_and_run_cpp("sv_7_8", &[("main.cpp", &main_cpp)], &[]);
    assert!(stdout.contains("AGGREGATES_OK"), "stdout: {stdout}");
}

#[test]
fn sv_8_25_parameterized_class_mixin_template_compiles_and_executes() {
    let sv = r#"
class base_a;
    int tag_a;
endclass

class base_b;
    int tag_b;
endclass

class mixin #(type T = base_a) extends T;
    int extra;
endclass
"#;
    let (ir, _) = SvFrontend::new()
        .lower_str("mixin.sv", sv)
        .expect("lower parameterized mixin");
    let emitted = ScEmitter::new().emit(&ir).expect("emit mixin template");
    assert!(
        emitted.contains("template <typename T = base_a>"),
        "missing template header:\n{emitted}"
    );
    assert!(
        emitted.contains("class mixin : public T"),
        "missing mixin inheritance:\n{emitted}"
    );

    let main_cpp = format!(
        r#"
#include <cassert>
#include <iostream>
{emitted}
int main() {{
    mixin<> ma;
    ma.tag_a = 11;
    ma.extra = 22;
    mixin<base_b> mb;
    mb.tag_b = 33;
    mb.extra = 44;
    assert(ma.tag_a == 11 && ma.extra == 22);
    assert(mb.tag_b == 33 && mb.extra == 44);
    std::cout << "MIXIN_OK\n";
    return 0;
}}
"#
    );
    let stdout = compile_and_run_cpp("sv_8_25", &[("main.cpp", &main_cpp)], &[]);
    assert!(stdout.contains("MIXIN_OK"), "stdout: {stdout}");
}

#[test]
fn sv_8_26_interface_class_multiple_implements_compiles_and_executes() {
    let sv = r#"
interface class IRead;
    pure virtual function int read_val();
endclass

interface class IWrite;
    pure virtual function void write_val(int v);
endclass

class RegDev implements IRead, IWrite;
    int storage;
    virtual function int read_val();
        return storage;
    endfunction
    virtual function void write_val(int v);
        storage = v;
    endfunction
endclass
"#;
    let (ir, _) = SvFrontend::new()
        .lower_str("iface_impl.sv", sv)
        .expect("lower interface classes and multiple implements");
    let emitted = ScEmitter::new().emit(&ir).expect("emit interface classes");
    assert!(
        emitted.contains("= 0;"),
        "missing pure virtual methods:\n{emitted}"
    );
    assert!(
        emitted.contains("public virtual IRead") && emitted.contains("public virtual IWrite"),
        "missing virtual multiple inheritance:\n{emitted}"
    );

    let main_cpp = format!(
        r#"
#include <cassert>
#include <iostream>
{emitted}
int main() {{
    RegDev dev;
    dev.storage = 0;
    IWrite* w = &dev;
    IRead* r = &dev;
    w->write_val(1234);
    assert(r->read_val() == 1234);
    std::cout << "IFACE_IMPL_OK:" << r->read_val() << "\n";
    return 0;
}}
"#
    );
    let stdout = compile_and_run_cpp("sv_8_26", &[("main.cpp", &main_cpp)], &[]);
    assert!(stdout.contains("IFACE_IMPL_OK:1234"), "stdout: {stdout}");
}

#[test]
fn sv_11_4_14_streaming_pack_and_unpack_proved_by_z3_and_cosim() {
    let sv = r#"
module stream_ops(
    input  logic [7:0]  a,
    input  logic [7:0]  b,
    input  logic [15:0] word,
    output logic [15:0] packed_lr,
    output logic [15:0] packed_rev_byte,
    output logic [7:0]  packed_rev_bit,
    output logic [7:0]  unp_hi,
    output logic [7:0]  unp_lo,
    output logic [7:0]  unp_b0,
    output logic [7:0]  unp_b1
);
    always_comb begin
        packed_lr       = {>>{a, b}};
        packed_rev_byte = {<<8{a, b}};
        packed_rev_bit  = {<<{a}};
        {>>{unp_hi, unp_lo}}  = word;
        {<<8{unp_b0, unp_b1}} = word;
    end
endmodule
"#;
    let rep = prove_rtl("stream_ops.sv", sv, &RtlProveOptions::default())
        .expect("prove_rtl on streaming ops");
    assert_eq!(
        rep.generated_cpp.as_ref().map(|r| r.verdict),
        Some(PairVerdict::ProvedInductive),
        "report: {rep:?}"
    );

    let dir = temp_dir("stream_ops");
    let sv_path = dir.join("stream_ops.sv");
    std::fs::write(&sv_path, sv).expect("write sv");
    let cosim = run_cosim(
        &sv_path.to_string_lossy(),
        &CosimOptions {
            design_args: Vec::new(),
            top: None,
            steps: 128,
            seed: 0x1141,
            work_dir: None,
            header: None,
        },
    )
    .expect("run_cosim on streaming ops");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(cosim.comparisons > 0, "cosim had zero comparisons");
}

#[test]
fn sv_12_7_3_foreach_multidim_proved_by_z3_and_cosim() {
    let sv = r#"
module foreach_2d(
    input  logic [7:0] mat [0:1][0:2],
    output logic [7:0] sum_all,
    output logic [7:0] diag_xor
);
    always_comb begin
        automatic logic [7:0] acc = 8'd0;
        automatic logic [7:0] dx  = 8'd0;
        foreach (mat[r, c]) begin
            acc = acc + mat[r][c];
            if (r == c)
                dx = dx ^ mat[r][c];
        end
        sum_all  = acc;
        diag_xor = dx;
    end
endmodule
"#;
    let rep = prove_rtl("foreach_2d.sv", sv, &RtlProveOptions::default())
        .expect("prove_rtl on 2D foreach");
    assert_eq!(
        rep.generated_cpp.as_ref().map(|r| r.verdict),
        Some(PairVerdict::ProvedInductive),
        "report: {rep:?}"
    );

    let dir = temp_dir("foreach_2d");
    let sv_path = dir.join("foreach_2d.sv");
    std::fs::write(&sv_path, sv).expect("write sv");
    let cosim = run_cosim(
        &sv_path.to_string_lossy(),
        &CosimOptions {
            design_args: Vec::new(),
            top: None,
            steps: 128,
            seed: 0x1273,
            work_dir: None,
            header: None,
        },
    )
    .expect("run_cosim on 2D foreach");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(cosim.comparisons > 0, "cosim had zero comparisons");
}

#[test]
fn sv_34_protect_pragma_envelope_handled_cleanly() {
    let sv = r#"
`pragma protect version = 1
`pragma protect author = "svcc-conformance"
`pragma protect begin_protected
`pragma protect encrypt_agent = "svcc-test"
`pragma protect data_method = "aes128-cbc"
`pragma protect data_block
AAECAwQFBgcICQoLDA0ODw==
`pragma protect end_protected

module post_protect_adder(
    input  logic [7:0] a,
    input  logic [7:0] b,
    output logic [7:0] s
);
    assign s = a + b;
endmodule
"#;
    let (ir, _) = SvFrontend::new()
        .lower_str("protect_env.sv", sv)
        .expect("SvFrontend accepts pragma protect envelope");
    assert!(ir.module_names.iter().any(|m| m == "post_protect_adder"));

    let rep = prove_rtl("protect_env.sv", sv, &RtlProveOptions::default())
        .expect("prove_rtl on module after pragma protect envelope");
    assert_eq!(
        rep.generated_cpp.as_ref().map(|r| r.verdict),
        Some(PairVerdict::ProvedInductive),
        "report: {rep:?}"
    );
}

#[test]
fn sv_35_dpi_c_import_export_emits_links_and_executes() {
    let sv = r#"
import "DPI-C" function int dpi_add(int a, int b);
function int sv_mul(int a, int b);
    return a * b;
endfunction
export "DPI-C" function sv_mul;
"#;
    let (ir, _) = SvFrontend::new()
        .lower_str("dpi_api.sv", sv)
        .expect("lower DPI-C import/export");
    assert_eq!(ir.dpi_decls.len(), 2);
    let emitted = ScEmitter::new().emit(&ir).expect("emit extern C DPI");
    assert!(
        emitted.contains("extern \"C\""),
        "missing extern \"C\":\n{emitted}"
    );
    assert!(
        emitted.contains("dpi_add"),
        "missing dpi_add declaration:\n{emitted}"
    );

    let c_impl = r#"
#include <stdint.h>
extern "C" int32_t dpi_add(int32_t a, int32_t b) { return a + b; }
extern "C" int32_t sv_mul(int32_t a, int32_t b) { return a * b; }
"#;
    let main_cpp = format!(
        r#"
#include <cassert>
#include <iostream>
{emitted}
int main() {{
    int32_t s = dpi_add(19, 23);
    assert(s == 42);
    std::cout << "DPI_C_OK:" << s << "\n";
    return 0;
}}
"#
    );
    let stdout = compile_and_run_cpp(
        "sv_35_dpi",
        &[("dpi_impl.cpp", c_impl), ("main.cpp", &main_cpp)],
        &[],
    );
    assert!(stdout.contains("DPI_C_OK:42"), "stdout: {stdout}");
}

// =========================================================================
// Negative IEEE 1800-2023 SV Clauses (8)
// =========================================================================

#[test]
fn sv_6_7_1_two_state_net_rejected() {
    let sv = r#"
module bad_net(output wire int w);
    assign w = 1;
endmodule
"#;
    let err_front = SvFrontend::strict_semantic_only()
        .lower_str("bad_net.sv", sv)
        .expect_err("wire int must be rejected by SvFrontend");
    let err_hdl = lower_hdl_design("bad_net.sv", sv, &[])
        .expect_err("wire int must be rejected by lower_hdl_design");
    assert!(
        err_front.message.to_lowercase().contains("net")
            || err_front.message.to_lowercase().contains("two-state")
            || err_front.message.to_lowercase().contains("2-state"),
        "unexpected SvFrontend error: {}",
        err_front.message
    );
    assert!(!err_hdl.message.is_empty());
}

#[test]
fn sv_6_21_implicit_static_local_init_rejected() {
    let sv = r#"
module bad_implicit_static(input logic [7:0] a, output logic [7:0] y);
    always_comb begin
        int x = 1;
        y = a + x[7:0];
    end
endmodule
"#;
    let err = lower_hdl_design("bad_implicit_static.sv", sv, &[])
        .expect_err("implicitly static local with inline initializer must be rejected");
    assert!(
        err.message.to_lowercase().contains("static")
            || err.message.to_lowercase().contains("lifetime"),
        "unexpected error: {}",
        err.message
    );
}

#[test]
fn sv_7_2_2_packed_struct_and_union_member_default_rejected() {
    let sv_packed = r#"
typedef struct packed {
    int a = 1;
} bad_packed_s;
"#;
    let err1 = SvFrontend::strict_semantic_only()
        .lower_str("bad_packed.sv", sv_packed)
        .expect_err("packed struct member default must be rejected");
    assert!(
        err1.message.to_lowercase().contains("default")
            || err1.message.to_lowercase().contains("packed"),
        "unexpected packed struct error: {}",
        err1.message
    );

    let sv_union = r#"
typedef union {
    int a = 1;
    bit [31:0] b;
} bad_union_u;
"#;
    let err2 = SvFrontend::strict_semantic_only()
        .lower_str("bad_union.sv", sv_union)
        .expect_err("union member default must be rejected");
    assert!(
        err2.message.to_lowercase().contains("union")
            || err2.message.to_lowercase().contains("default"),
        "unexpected union error: {}",
        err2.message
    );
}

#[test]
fn sv_8_7_abstract_and_interface_class_new_rejected() {
    let sv_abs = r#"
virtual class AbsBase;
    pure virtual function void run();
endclass
module m;
    initial begin
        AbsBase a = new();
    end
endmodule
"#;
    let err1 = SvFrontend::strict_semantic_only()
        .lower_str("bad_abs_new.sv", sv_abs)
        .expect_err("new() on virtual class must be rejected");
    assert!(
        err1.message.to_lowercase().contains("abstract")
            || err1.message.to_lowercase().contains("virtual")
            || err1.message.to_lowercase().contains("new"),
        "unexpected abstract new error: {}",
        err1.message
    );

    let sv_iface = r#"
interface class IOnly;
    pure virtual function void ping();
endclass
module m;
    initial begin
        IOnly i = new();
    end
endmodule
"#;
    let err2 = SvFrontend::strict_semantic_only()
        .lower_str("bad_iface_new.sv", sv_iface)
        .expect_err("new() on interface class must be rejected");
    assert!(
        err2.message.to_lowercase().contains("interface")
            || err2.message.to_lowercase().contains("new")
            || err2.message.to_lowercase().contains("abstract"),
        "unexpected interface class new error: {}",
        err2.message
    );
}

#[test]
fn sv_8_26_interface_class_illegal_member_and_unimplemented_rejected() {
    let sv_data = r#"
interface class BadIface;
    int forbidden_prop;
    pure virtual function void f();
endclass
"#;
    let err1 = SvFrontend::strict_semantic_only()
        .lower_str("bad_iface_prop.sv", sv_data)
        .expect_err("data member in interface class must be rejected");
    assert!(
        err1.message.to_lowercase().contains("interface class")
            || err1.message.to_lowercase().contains("property")
            || err1.message.to_lowercase().contains("pure"),
        "unexpected interface class member error: {}",
        err1.message
    );

    let sv_unimpl = r#"
interface class INeeded;
    pure virtual function void must_impl();
endclass
class Incomplete implements INeeded;
    int x;
endclass
"#;
    let err2 = SvFrontend::strict_semantic_only()
        .lower_str("bad_unimpl.sv", sv_unimpl)
        .expect_err("class failing to implement interface class pure virtual must be rejected");
    assert!(
        err2.message.to_lowercase().contains("implement")
            || err2.message.to_lowercase().contains("pure")
            || err2.message.to_lowercase().contains("must_impl"),
        "unexpected unimplemented interface error: {}",
        err2.message
    );
}

#[test]
fn sv_9_2_2_4_always_ff_multidriver_rejected() {
    let sv = r#"
module bad_ff_multi(input logic clk, input logic d0, input logic d1, output logic q);
    always_ff @(posedge clk) q <= d0;
    always_ff @(posedge clk) q <= d1;
endmodule
"#;
    let err = lower_hdl_design("bad_ff_multi.sv", sv, &[])
        .expect_err("always_ff multi-driver must be rejected");
    assert!(
        err.message.to_lowercase().contains("always_ff")
            || err.message.to_lowercase().contains("driven")
            || err.message.to_lowercase().contains("written"),
        "unexpected always_ff multidriver error: {}",
        err.message
    );
}

#[test]
fn sv_12_7_3_foreach_duplicate_excess_and_write_rejected() {
    let sv_dup = r#"
module bad_foreach_dup(input logic [7:0] a [0:1][0:1], output logic [7:0] y);
    always_comb begin
        y = 8'd0;
        foreach (a[i, i]) y = y + a[i][i];
    end
endmodule
"#;
    let err_dup = lower_hdl_design("bad_foreach_dup.sv", sv_dup, &[])
        .expect_err("duplicate foreach loop variable must be rejected");
    assert!(
        err_dup.message.to_lowercase().contains("duplicate"),
        "unexpected duplicate foreach error: {}",
        err_dup.message
    );

    let sv_excess = r#"
module bad_foreach_excess(input logic a [0:1], output logic y);
    always_comb begin
        y = 1'b0;
        foreach (a[i, j]) y = y ^ a[i];
    end
endmodule
"#;
    let err_excess = lower_hdl_design("bad_foreach_excess.sv", sv_excess, &[])
        .expect_err("excess foreach loop variables must be rejected");
    assert!(
        err_excess.message.to_lowercase().contains("dimension")
            || err_excess.message.to_lowercase().contains("foreach"),
        "unexpected excess foreach error: {}",
        err_excess.message
    );

    let sv_write = r#"
module bad_foreach_write(input logic [7:0] a [0:1], output logic [7:0] y);
    always_comb begin
        y = 8'd0;
        foreach (a[i]) begin
            i = 0;
            y = a[i];
        end
    end
endmodule
"#;
    let err_write = lower_hdl_design("bad_foreach_write.sv", sv_write, &[])
        .expect_err("write to foreach loop variable must be rejected");
    assert!(
        err_write.message.to_lowercase().contains("foreach")
            || err_write.message.to_lowercase().contains("read-only")
            || err_write.message.to_lowercase().contains("assign"),
        "unexpected foreach write error: {}",
        err_write.message
    );
}

#[test]
fn sv_14_12_duplicate_default_clocking_rejected() {
    let sv = r#"
module bad_dup_default_cb(input logic clk);
    default clocking cb1 @(posedge clk); endclocking
    default clocking cb2 @(posedge clk); endclocking
endmodule
"#;
    let err = SvFrontend::strict_semantic_only()
        .lower_str("bad_dup_cb.sv", sv)
        .expect_err("duplicate default clocking in same scope must be rejected");
    assert!(
        err.message.to_lowercase().contains("default clocking")
            || err.message.to_lowercase().contains("clocking"),
        "unexpected default clocking error: {}",
        err.message
    );
}

// =========================================================================
// Wave 3B & 3C HVL/Interface Clauses (7 compile-and-execute C++17 tests)
// =========================================================================

#[test]
fn sv_25_9_vif_packed_struct_emits_and_executes_cpp() {
    let sv = r#"
package vif_ps_pkg;
  typedef struct packed {
    logic [7:0]  tag;
    logic [31:0] data0;
  } pkt_t;
endpackage

interface vif_ps_if (input logic clk);
  import vif_ps_pkg::*;
  pkt_t        rx_pkt;
  logic [39:0] rx_bits;
endinterface

class vif_drv_c;
  import vif_ps_pkg::*;
  virtual vif_ps_if vif;

  task drive_pkt();
    vif.rx_pkt.tag   <= 8'h33;
    vif.rx_pkt.data0 <= 32'h7001_1ED7;
    vif.rx_bits      <= {8'h33, 32'h7001_1ED7};
  endtask
endclass
"#;
    let hpp = svcc::sv_to_sc("vif_ps.sv", sv).expect("sv_to_sc vif_ps");
    let main_cpp = r#"
#include "vif_ps.hpp"
#include <cassert>
#include <cstdio>
int main() {
  vif_ps_if bus{};
  vif_drv_c drv;
  drv.vif = &bus;
  drv.drive_pkt();
  assert(static_cast<uint64_t>(bus.rx_pkt.tag) == 0x33ULL);
  assert(static_cast<uint64_t>(bus.rx_pkt.data0) == 0x70011ED7ULL);
  assert(bus.rx_pkt.pack_bits() == 0x3370011ED7ULL);
  assert(static_cast<uint64_t>(bus.rx_bits) == 0x3370011ED7ULL);
  std::puts("SVCC_VIF_PSTRUCT_EXEC_OK");
  return 0;
}
"#;
    let out = compile_and_run_cpp(
        "sv_25_9_vif_pstruct",
        &[("vif_ps.hpp", &hpp), ("main.cpp", main_cpp)],
        &["-Werror"],
    );
    assert!(out.contains("SVCC_VIF_PSTRUCT_EXEC_OK"), "out={out}");
}

#[test]
fn sv_20_6_2_class_bits_width_emits_and_executes_cpp() {
    let sv = r#"
package bits_pkg;
  typedef struct packed {
    logic [7:0]  tag;
    logic [31:0] data0;
  } pkt_t;
endpackage

module top;
  import bits_pkg::*;
  class chk_c;
    function logic [63:0] pack_demo();
      pkt_t p0;
      logic [$bits(pkt_t)-1:0] flat;
      p0.tag   = 8'h33;
      p0.data0 = 32'h7001_1ED7;
      flat     = p0;
      return flat;
    endfunction
  endclass
endmodule
"#;
    let hpp = svcc::sv_to_sc("class_bits.sv", sv).expect("sv_to_sc class_bits");
    assert!(hpp.contains("sc_dt::sc_lv<40> flat"), "hpp=\n{hpp}");
    let main_cpp = r#"
#include "class_bits.hpp"
#include <cassert>
#include <cstdio>
int main() {
  static_assert(pkt_t::kBits == 40U, "$bits(pkt_t) must equal 40");
  chk_c c;
  uint64_t flat = c.pack_demo();
  assert(flat == 0x3370011ED7ULL);
  std::puts("SVCC_CLASS_BITS_WIDTH_EXEC_OK");
  return 0;
}
"#;
    let out = compile_and_run_cpp(
        "sv_20_6_2_bits",
        &[("class_bits.hpp", &hpp), ("main.cpp", main_cpp)],
        &["-Werror"],
    );
    assert!(out.contains("SVCC_CLASS_BITS_WIDTH_EXEC_OK"), "out={out}");
}

#[test]
fn sv_7_4_6_class_dyn_bitsel_emits_and_executes_cpp() {
    let sv = r#"
class bitset_c;
  bit [63:0] mask;
  function void set_bit(int idx);
    mask[idx] = 1'b1;
  endfunction
endclass
"#;
    let hpp = svcc::sv_to_sc("dyn_bitsel.sv", sv).expect("sv_to_sc dyn_bitsel");
    let main_cpp = r#"
#include "dyn_bitsel.hpp"
#include <cassert>
#include <cstdio>
int main() {
  bitset_c b;
  b.set_bit(0);
  b.set_bit(49);
  b.set_bit(61);
  assert(b.mask == 0x2002000000000001ULL);
  std::puts("SVCC_DYN_BITSEL_EXEC_OK");
  return 0;
}
"#;
    let out = compile_and_run_cpp(
        "sv_7_4_6_dyn_bitsel",
        &[("dyn_bitsel.hpp", &hpp), ("main.cpp", main_cpp)],
        &["-Werror"],
    );
    assert!(out.contains("SVCC_DYN_BITSEL_EXEC_OK"), "out={out}");
}

#[test]
fn sv_19_3_class_cg_ucis_emits_and_executes_cpp() {
    let sv = r#"
class cg_holder;
  bit [1:0] v;
  covergroup cg;
    cp_v : coverpoint v {
      bins b0 = {2'd0};
      bins b1 = {2'd1};
      bins b2 = {2'd2};
      bins b3 = {2'd3};
    }
  endgroup
  function void hit(bit [1:0] x);
    v = x;
    cg.sample();
  endfunction
endclass
"#;
    let hpp = svcc::sv_to_sc("class_cg.sv", sv).expect("sv_to_sc class_cg");
    assert!(hpp.contains("this->svcc_sample_cg();"), "hpp=\n{hpp}");
    let main_cpp = r#"
#include "class_cg.hpp"
#include <cassert>
#include <cstdio>
int main() {
  cg_holder h;
  h.hit(0); h.hit(1); h.hit(2); h.hit(3);
  assert(h.svcc_cg_cg_ != nullptr);
  assert(static_cast<uint64_t>(h.svcc_cg_cg_->sample_Point.v) == 3ULL);
  std::puts("SVCC_CLASS_CG_EXEC_OK");
  return 0;
}
"#;
    let out = compile_and_run_cpp(
        "sv_19_3_class_cg",
        &[("class_cg.hpp", &hpp), ("main.cpp", main_cpp)],
        &["-Werror"],
    );
    assert!(out.contains("SVCC_CLASS_CG_EXEC_OK"), "out={out}");
}

#[test]
fn sv_7_2_class_struct_partsel_emits_and_executes_cpp() {
    let sv = r#"
package sp_pkg;
  typedef struct packed { logic [15:0] hi; logic [15:0] lo; } s32_t;
  typedef struct { int a; bit [7:0] b; } ustruct_t;
endpackage

class sp_c;
  import sp_pkg::*;
  bit [63:0] vec64;
  s32_t      ps;
  ustruct_t  us;

  function void run_ops();
    vec64         = 64'h0;
    vec64[8 +: 8] = 8'hAB;
    vec64[49]     = 1'b1;
    ps            = 32'h0;
    ps.hi         = 16'hCAFE;
    ps.lo         = 16'hBEEF;
    us.a          = 42;
    us.b          = 8'h7F;
  endfunction
endclass
"#;
    let hpp = svcc::sv_to_sc("class_sp.sv", sv).expect("sv_to_sc class_sp");
    let main_cpp = r#"
#include "class_sp.hpp"
#include <cassert>
#include <cstdio>
int main() {
  sp_c c;
  c.run_ops();
  assert(c.vec64 == 0x000200000000AB00ULL);
  assert(c.ps.pack_bits() == 0xCAFEBEEFULL);
  assert(c.us.a == 42 && c.us.b == 0x7FU);
  std::puts("SVCC_CLASS_SP_EXEC_OK");
  return 0;
}
"#;
    let out = compile_and_run_cpp(
        "sv_7_2_class_sp",
        &[("class_sp.hpp", &hpp), ("main.cpp", main_cpp)],
        &["-Werror"],
    );
    assert!(out.contains("SVCC_CLASS_SP_EXEC_OK"), "out={out}");
}

#[test]
fn sv_26_3_pkg_import_class_fn_emits_and_executes_cpp() {
    let sv = r#"
package base_fn_pkg;
  typedef enum logic [2:0] {
    KIND_A = 3'd1,
    KIND_B = 3'd2
  } kind_e;

  function automatic logic [31:0] make_word(input logic [2:0] k, input logic [7:0] tag);
    return {21'h0, tag, k};
  endfunction

  function automatic logic [2:0] get_kind(input logic [31:0] w);
    return w[2:0];
  endfunction
endpackage

package user_cls_pkg;
  import base_fn_pkg::*;

  class helper_c;
    function logic [31:0] build(input logic [7:0] tag);
      return make_word(KIND_B, tag);
    endfunction

    function logic [2:0] extract(input logic [31:0] w);
      return get_kind(w);
    endfunction
  endclass
endpackage
"#;
    let hpp = svcc::sv_to_sc("pkg_fn.sv", sv).expect("sv_to_sc pkg_fn");
    let main_cpp = r#"
#include "pkg_fn.hpp"
#include <cassert>
#include <cstdio>
int main() {
  helper_c h;
  uint32_t w = h.build(0x5AU);
  uint32_t k = h.extract(w);
  assert(w == 0x000002D2U && k == 2U);
  std::puts("SVCC_PKG_IMPORT_CLASS_FN_EXEC_OK");
  return 0;
}
"#;
    let out = compile_and_run_cpp(
        "sv_26_3_pkg_fn",
        &[("pkg_fn.hpp", &hpp), ("main.cpp", main_cpp)],
        &["-Werror"],
    );
    assert!(
        out.contains("SVCC_PKG_IMPORT_CLASS_FN_EXEC_OK"),
        "out={out}"
    );
}

#[test]
fn sv_25_9_vif_task_timing_emits_and_executes_cpp() {
    let sv = r#"
interface tick_if (input logic clk);
  int unsigned ticks_seen = 0;

  task automatic wait_cycles(input int unsigned n);
    repeat (n) begin
      @(posedge clk);
      ticks_seen++;
    end
  endtask
endinterface

class waiter_c;
  virtual tick_if vif;

  task run(input int unsigned n);
    vif.wait_cycles(n);
  endtask
endclass
"#;
    let hpp = svcc::sv_to_sc("vif_task.sv", sv).expect("sv_to_sc vif_task");
    let main_cpp = r#"
#include "vif_task.hpp"
#include <cassert>
#include <cstdio>
int main() {
  tick_if bus{};
  waiter_c w;
  w.vif = &bus;
  w.run(6U);
  assert(bus.ticks_seen == 6U);
  std::puts("SVCC_VIF_TASK_TIMING_EXEC_OK");
  return 0;
}
"#;
    let out = compile_and_run_cpp(
        "sv_25_9_vif_task",
        &[("vif_task.hpp", &hpp), ("main.cpp", main_cpp)],
        &["-Werror"],
    );
    assert!(out.contains("SVCC_VIF_TASK_TIMING_EXEC_OK"), "out={out}");
}
