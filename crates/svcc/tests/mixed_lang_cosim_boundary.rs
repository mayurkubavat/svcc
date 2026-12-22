//! Mixed-language SV / SystemC / RNM boundary type conversion & deterministic delta-cycle
//! synchronization differential test suite (`COSIM-MIXED-LANG-BOUNDARY`).
//!
//! Verifies end-to-end IEEE 1800-2023 SystemVerilog to IEEE 1666-2023 SystemC 3.0.3 lowering,
//! live Accellera SystemC compilation/execution, and Z3 formal equivalence across:
//! 1. 4-state `logic` <-> `sc_dt::sc_logic` / `sc_dt::sc_lv<W>` boundary marshaling (exact
//!    `0`, `1`, `Z`, `X` preservation across arbitrary widths without X/Z collapse).
//! 2. `real` / RNM (`wreal` & IEEE 1800-2023 §6.6.7 `nettype real ... with resolve_fn`) <->
//!    `double` boundary conversion (bit-exact IEEE 754 precision + deterministic multi-driver
//!    resolution across SystemC channels).
//! 3. Packed (including >64-bit, 4-state, and nested) and unpacked mixed-type struct boundary
//!    marshaling (exact IEEE 1800-2023 §7.2.1 field order + live `sc_signal<Struct>` transport).
//! 4. Deterministic delta-cycle synchronization across combinational/sequential boundary
//!    feedback loops (zero delta-cycle race, registration-order permutation invariance, and
//!    zero clock-vs-data delta skew).

use std::path::{Path, PathBuf};
use std::process::Command;
use svcc::prove::{prove_rtl, RtlProveOptions};
use svcc_emit_sc::hdl_emit::emit_four_state_cosim_bridge;
use svcc_equiv::four_state::{prove_four_state_equiv, FourStateExpr};
use svcc_equiv::pair::PairVerdict;
use svcc_equiv::SmtVerdict;

struct AccelleraPaths {
    systemc: PathBuf,
    uvm_sc: PathBuf,
    crave: PathBuf,
    fc4sc: PathBuf,
}

fn find_accellera_paths() -> AccelleraPaths {
    let base = std::env::var("ACCELLERA_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").expect("HOME env var");
            PathBuf::from(home).join(".local/opt/accellera")
        });
    let paths = AccelleraPaths {
        systemc: base.join("systemc"),
        uvm_sc: base.join("uvm-systemc"),
        crave: base.join("crave"),
        fc4sc: base.join("fc4sc"),
    };
    assert!(
        paths.systemc.join("include/systemc").exists(),
        "Accellera SystemC not found at {}",
        paths.systemc.display()
    );
    assert!(
        paths.uvm_sc.join("include/uvm").exists(),
        "Accellera UVM-SystemC not found at {}",
        paths.uvm_sc.display()
    );
    paths
}

fn compile_and_run_systemc(
    tag: &str,
    headers: &[(&str, &str)],
    main_cpp: &str,
    link_uvm_stack: bool,
) -> String {
    let acc = find_accellera_paths();
    let work = std::env::temp_dir().join(format!(
        "svcc_mixed_lang_boundary_{tag}_{}",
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

    let sc_lib = acc.systemc.join("lib");
    let uvm_lib = acc.uvm_sc.join("lib");
    let crave_lib = acc.crave.join("lib");

    let mut cmd = Command::new("clang++");
    cmd.args([
        "-std=c++17",
        "-O1",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-Wno-unused-parameter",
        "-Wno-bitwise-instead-of-logical",
    ])
    .arg(&main_path)
    .arg("-o")
    .arg(&bin_path)
    .arg("-I")
    .arg(&work)
    .arg("-isystem")
    .arg(acc.systemc.join("include"));

    if link_uvm_stack {
        cmd.arg("-isystem")
            .arg(acc.uvm_sc.join("include"))
            .arg("-isystem")
            .arg(acc.crave.join("include"))
            .arg("-isystem")
            .arg(acc.fc4sc.join("include"));
        if Path::new("/opt/homebrew/include").exists() {
            cmd.arg("-isystem").arg("/opt/homebrew/include");
        }
        cmd.arg("-L")
            .arg(&sc_lib)
            .arg("-L")
            .arg(&uvm_lib)
            .arg("-L")
            .arg(&crave_lib)
            .arg(format!("-Wl,-rpath,{}", sc_lib.display()))
            .arg(format!("-Wl,-rpath,{}", uvm_lib.display()))
            .arg(format!("-Wl,-rpath,{}", crave_lib.display()))
            .args(["-lcrave", "-luvm-systemc", "-lsystemc", "-lz3"]);
    } else {
        cmd.arg("-L")
            .arg(&sc_lib)
            .arg(format!("-Wl,-rpath,{}", sc_lib.display()))
            .arg("-lsystemc");
    }

    let build = cmd.output().expect("spawn clang++");
    assert!(
        build.status.success(),
        "clang++ failed for {tag}:\nSTDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    let lib_path = if link_uvm_stack {
        format!(
            "{}:{}:{}",
            crave_lib.display(),
            uvm_lib.display(),
            sc_lib.display()
        )
    } else {
        sc_lib.display().to_string()
    };
    let out = Command::new(&bin_path)
        .env("DYLD_LIBRARY_PATH", &lib_path)
        .env("LD_LIBRARY_PATH", &lib_path)
        .current_dir(&work)
        .output()
        .expect("run SystemC binary");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let _ = std::fs::remove_dir_all(&work);
    assert!(
        out.status.success(),
        "SystemC binary {tag} failed (rc={:?}):\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}",
        out.status.code()
    );
    stdout
}

/// 4-state `logic` <-> SystemC `sc_dt::sc_logic` / `sc_dt::sc_lv<W>` boundary marshaling:
/// verifies exact `0`, `1`, `Z`, `X` preservation across scalar, 8-bit, 64-bit, and 96-bit
/// port boundaries without collapsing `X`/`Z` to `0`, plus `<top>_cosim_boundary` unknown
/// detection and Z3 dual-rail formal proof.
#[test]
fn four_state_logic_sc_lv_boundary_marshaling_and_z3_proof() {
    let sv_types = r#"
class four_state_carrier;
  logic        bit_x;
  logic        bit_z;
  logic [7:0]  byte_xz;
  logic [95:0] wide_xz;

  function void load_patterns();
    bit_x   = 1'bx;
    bit_z   = 1'bz;
    byte_xz = 8'b10xz_01xz;
    wide_xz = 96'hA5XZ_0123_4567_89AB_CDEF_ZX5A;
  endfunction
endclass
"#;
    let carrier_hpp = svcc::sv_to_sc("four_state_carrier.sv", sv_types).expect("sv_to_sc 4-state");
    assert!(
        carrier_hpp.contains("svcc_sv_to_sc_lv"),
        "expected 4-state boundary marshaling helpers"
    );

    let sv_rtl = r#"
module four_state_probe_rtl (
  input  logic       clk,
  input  logic       rst_n,
  input  logic [7:0] din,
  output logic [7:0] dout,
  output logic       parity_o
);
  always_ff @(posedge clk or negedge rst_n) begin
    if (!rst_n) begin
      dout <= 8'h00;
    end else begin
      dout <= din ^ 8'hA5;
    end
  end
  always_comb begin
    parity_o = ^dout;
  end
endmodule
"#;
    let (mut rtl_hpp, design) =
        svcc::sv_rtl_to_sc("four_state_probe_rtl.sv", sv_rtl, &[]).expect("sv_rtl_to_sc");
    rtl_hpp.push_str(&emit_four_state_cosim_bridge(&design));
    assert!(
        rtl_hpp.contains("SC_MODULE(four_state_probe_rtl_cosim_boundary)"),
        "expected 4-state cosim boundary wrapper"
    );

    let main_cpp = r#"
#include <array>
#include <cassert>
#include <iostream>
#include "four_state_carrier.hpp"
#include "four_state_probe_rtl.hpp"

SC_MODULE(four_state_boundary_tb) {
  sc_core::sc_signal<sc_dt::sc_logic> s_in{"s_in"}, s_out{"s_out"};
  sc_core::sc_signal<bool> s_has_xz{"s_has_xz"};
  svcc_scalar_logic_boundary_port scalar_port{"scalar_port"};

  sc_core::sc_signal<sc_dt::sc_lv<8>> v8_in{"v8_in"}, v8_out{"v8_out"};
  sc_core::sc_signal<bool> v8_has_xz{"v8_has_xz"};
  svcc_logic_boundary_port<8> vec8_port{"vec8_port"};

  sc_core::sc_signal<sc_dt::sc_lv<96>> v96_in{"v96_in"}, v96_out{"v96_out"};
  sc_core::sc_signal<bool> v96_has_xz{"v96_has_xz"};
  svcc_logic_boundary_port<96> vec96_port{"vec96_port"};

  // Live 4-state bitwise gate across SystemC sc_lv<8> signals
  sc_core::sc_signal<sc_dt::sc_lv<8>> gate_a{"gate_a"}, gate_b{"gate_b"};
  sc_core::sc_signal<sc_dt::sc_lv<8>> gate_and{"gate_and"}, gate_or{"gate_or"}, gate_xor{"gate_xor"};

  // 4-state boundary wrapper around lowered SV RTL
  sc_core::sc_signal<sc_dt::sc_logic> rtl_clk{"rtl_clk"}, rtl_rst_n{"rtl_rst_n"}, rtl_parity{"rtl_parity"};
  sc_core::sc_signal<sc_dt::sc_lv<8>> rtl_din{"rtl_din"}, rtl_dout{"rtl_dout"};
  sc_core::sc_signal<bool> rtl_has_xz{"rtl_has_xz"};
  four_state_probe_rtl_cosim_boundary rtl_wrap{"rtl_wrap"};

  void eval_gates() {
    gate_and.write(gate_a.read() & gate_b.read());
    gate_or.write(gate_a.read() | gate_b.read());
    gate_xor.write(gate_a.read() ^ gate_b.read());
  }

  SC_CTOR(four_state_boundary_tb) {
    scalar_port.sv_in(s_in); scalar_port.sc_out(s_out); scalar_port.has_xz(s_has_xz);
    vec8_port.sv_in(v8_in); vec8_port.sc_out(v8_out); vec8_port.has_xz(v8_has_xz);
    vec96_port.sv_in(v96_in); vec96_port.sc_out(v96_out); vec96_port.has_xz(v96_has_xz);

    rtl_wrap.clk(rtl_clk);
    rtl_wrap.rst_n(rtl_rst_n);
    rtl_wrap.din(rtl_din);
    rtl_wrap.dout(rtl_dout);
    rtl_wrap.parity_o(rtl_parity);
    rtl_wrap.svcc_input_has_xz(rtl_has_xz);

    SC_METHOD(eval_gates);
    sensitive << gate_a << gate_b;
  }
};

int sc_main(int argc, char* argv[]) {
  (void)argc; (void)argv;
  sc_core::sc_report_handler::set_actions(sc_core::SC_WARNING, sc_core::SC_DO_NOTHING);

  // 1. Verify lowered SV 4-state literals preserve exact 0/1/X/Z values.
  four_state_carrier c;
  c.load_patterns();
  assert(svcc_lv1_to_sc_logic(c.bit_x) == sc_dt::SC_LOGIC_X);
  assert(svcc_lv1_to_sc_logic(c.bit_z) == sc_dt::SC_LOGIC_Z);
  assert(c.byte_xz == sc_dt::sc_lv<8>("10XZ01XZ"));
  assert(svcc_sc_lv_has_xz<8>(c.byte_xz));
  assert(svcc_sc_lv_xz_mask<8>(c.byte_xz) == 0x33ULL);

  // 2. Verify exact 1-bit svLogic <-> sc_dt::sc_logic bijection over all 4 states.
  const uint8_t all_states[4] = {SVCC_LOGIC_0, SVCC_LOGIC_1, SVCC_LOGIC_Z, SVCC_LOGIC_X};
  const sc_dt::sc_logic sc_states[4] = {
      sc_dt::SC_LOGIC_0, sc_dt::SC_LOGIC_1, sc_dt::SC_LOGIC_Z, sc_dt::SC_LOGIC_X};
  for (int i = 0; i < 4; ++i) {
    sc_dt::sc_logic sc_v = svcc_sv_to_sc_logic(all_states[i]);
    assert(sc_v == sc_states[i]);
    assert(svcc_sc_logic_to_sv(sc_v) == all_states[i]);
  }

  // 3. Verify 64-bit dual-rail round-trip and 96-bit multi-word svLogicVecVal bijection.
  {
    const uint64_t aval = 0xAAAA5555F0F00F0FULL;
    const uint64_t bval = 0x3333CCCC0F0FF0F0ULL;
    const sc_dt::sc_lv<64> lv64 = svcc_dual_rail_to_sc_lv<64>(aval, bval);
    uint64_t rt_a = 0ULL, rt_b = 0ULL;
    svcc_sc_lv_to_dual_rail<64>(lv64, rt_a, rt_b);
    assert(rt_a == aval && rt_b == bval);
    assert(svcc_sc_lv_has_xz<64>(lv64));
  }
  {
    std::array<svcc_logic_vec_word, 3> words{};
    svcc_sc_lv_to_sv<96>(c.wide_xz, words.data());
    const sc_dt::sc_lv<96> rt96 = svcc_sv_to_sc_lv<96>(words.data());
    assert(rt96 == c.wide_xz);
    assert(svcc_sc_lv_has_xz<96>(rt96));
    // Verify specific X/Z nibbles in high and low words survived intact (not collapsed to 0).
    assert(rt96.get_bit(87) == sc_dt::Log_X);
    assert(rt96.get_bit(83) == sc_dt::Log_Z);
    assert(rt96.get_bit(15) == sc_dt::Log_Z);
    assert(rt96.get_bit(11) == sc_dt::Log_X);
  }

  // 4. Live SystemC port marshaling across sc_signal<sc_logic> and sc_signal<sc_lv<W>>.
  four_state_boundary_tb tb("tb");
  tb.s_in.write(sc_dt::SC_LOGIC_Z);
  tb.v8_in.write(c.byte_xz);
  tb.v96_in.write(c.wide_xz);
  tb.gate_a.write(sc_dt::sc_lv<8>("10XZ10XZ"));
  tb.gate_b.write(sc_dt::sc_lv<8>("01011100"));
  tb.rtl_clk.write(sc_dt::SC_LOGIC_0);
  tb.rtl_rst_n.write(sc_dt::SC_LOGIC_0);
  tb.rtl_din.write(sc_dt::sc_lv<8>("00111100"));

  auto settle = svcc_settle_deltas();
  assert(settle.converged);
  assert(tb.s_out.read() == sc_dt::SC_LOGIC_Z);
  assert(tb.s_has_xz.read() == true);
  assert(tb.v8_out.read() == c.byte_xz);
  assert(tb.v8_has_xz.read() == true);
  assert(tb.v96_out.read() == c.wide_xz);
  assert(tb.v96_has_xz.read() == true);

  // Verify IEEE 1800 / IEEE 1666 4-state bitwise propagation across SystemC signals:
  // a = "10XZ10XZ", b = "01011100"
  // a & b = "000X1000", a | b = "11X111XX", a ^ b = "11XX01XX"
  assert(tb.gate_and.read() == sc_dt::sc_lv<8>("000X1000"));
  assert(tb.gate_or.read()  == sc_dt::sc_lv<8>("11X111XX"));
  assert(tb.gate_xor.read() == sc_dt::sc_lv<8>("11XX01XX"));

  // Drive known 2-state pattern through scalar/vector boundary ports -> has_xz drops to false.
  tb.s_in.write(sc_dt::SC_LOGIC_1);
  tb.v8_in.write(sc_dt::sc_lv<8>("10100101"));
  assert(svcc_settle_deltas().converged);
  assert(tb.s_out.read() == sc_dt::SC_LOGIC_1);
  assert(tb.s_has_xz.read() == false);
  assert(tb.v8_out.read() == sc_dt::sc_lv<8>("10100101"));
  assert(tb.v8_has_xz.read() == false);

  // Verify 4-state RTL wrapper: reset -> known clock edge -> X injection flagged cleanly.
  assert(tb.rtl_has_xz.read() == false);
  tb.rtl_rst_n.write(sc_dt::SC_LOGIC_1);
  assert(svcc_settle_deltas().converged);
  tb.rtl_clk.write(sc_dt::SC_LOGIC_1);
  assert(svcc_settle_deltas().converged);
  // 0x3C ^ 0xA5 = 0x99 = 10011001 (4 ones -> even parity = 0)
  assert(tb.rtl_dout.read() == sc_dt::sc_lv<8>("10011001"));
  assert(tb.rtl_parity.read() == sc_dt::SC_LOGIC_0);
  assert(tb.rtl_has_xz.read() == false);

  // Inject X/Z onto din -> svcc_input_has_xz immediately asserts true!
  tb.rtl_din.write(sc_dt::sc_lv<8>("10XZ0101"));
  assert(svcc_settle_deltas().converged);
  assert(tb.rtl_has_xz.read() == true);

  std::cout << "FOUR_STATE_BOUNDARY_PASS\n";
  return 0;
}
"#;

    let stdout = compile_and_run_systemc(
        "four_state_boundary",
        &[
            ("four_state_carrier.hpp", &carrier_hpp),
            ("four_state_probe_rtl.hpp", &rtl_hpp),
        ],
        main_cpp,
        true,
    );
    assert!(stdout.contains("FOUR_STATE_BOUNDARY_PASS"), "{stdout}");

    // Z3 formal proof: 4-state boundary preservation vs 2-state collapse counterexample.
    let a = Box::new(FourStateExpr::Var {
        name: "a".into(),
        width: 8,
    });
    let b = Box::new(FourStateExpr::Var {
        name: "b".into(),
        width: 8,
    });
    let sv_xor = FourStateExpr::BitXor(a.clone(), b.clone());
    let sc_xor = FourStateExpr::BitOr(
        Box::new(FourStateExpr::BitAnd(
            a.clone(),
            Box::new(FourStateExpr::BitNot(b.clone())),
        )),
        Box::new(FourStateExpr::BitAnd(
            Box::new(FourStateExpr::BitNot(a.clone())),
            b.clone(),
        )),
    );
    assert_eq!(
        prove_four_state_equiv(&sv_xor, &sc_xor)
            .expect("z3 4-state xor")
            .verdict,
        SmtVerdict::EquivalentUnsat
    );
    let collapsed = FourStateExpr::Collapse2State(Box::new(sv_xor.clone()));
    assert_eq!(
        prove_four_state_equiv(&sv_xor, &collapsed)
            .expect("z3 4-state vs collapse")
            .verdict,
        SmtVerdict::CounterexampleSat
    );

    // Z3 RTL inductive equivalence for the wrapped SV module.
    let rtl_rep = prove_rtl(
        "four_state_probe_rtl.sv",
        sv_rtl,
        &RtlProveOptions::default(),
    )
    .expect("prove_rtl four_state_probe_rtl");
    assert_eq!(
        rtl_rep.generated_cpp.as_ref().map(|r| r.verdict),
        Some(PairVerdict::ProvedInductive),
        "rtl_rep={rtl_rep:?}"
    );
}

/// Real / RNM (`real` / `wreal` nettype) <-> `double` boundary conversion:
/// lowers IEEE 1800-2023 §6.6.7 user-defined real nettypes with resolution functions and
/// verifies bit-exact IEEE 754 precision + deterministic multi-driver RNM resolution across
/// live Accellera SystemC `sc_core::sc_signal<double>` boundaries.
#[test]
fn real_and_wreal_rnm_nettype_double_boundary_conversion() {
    let sv = r#"
package rnm_boundary_pkg;
  function automatic real resolve_avg_real(input real drivers[]);
    real acc = 0.0;
    int cnt = 0;
    foreach (drivers[i]) begin
      acc = acc + drivers[i];
      cnt = cnt + 1;
    end
    if (cnt == 0) return 0.0;
    return acc / cnt;
  endfunction

  function automatic real resolve_sum_real(input real drivers[]);
    real acc = 0.0;
    foreach (drivers[i]) begin
      acc = acc + drivers[i];
    end
    return acc;
  endfunction

  nettype real wreal_avg_t with resolve_avg_real;
  nettype real wreal_sum_t with resolve_sum_real;
endpackage

interface rnm_bus_if;
  import rnm_boundary_pkg::*;
  wreal_avg_t vbus;
endinterface

class rnm_codec;
  import rnm_boundary_pkg::*;
  real              vin;
  longint unsigned  bits_out;
  real              roundtrip_v;
  int               quantized;

  function void encode_decode(input real x);
    vin         = x;
    bits_out    = $realtobits(vin);
    roundtrip_v = $bitstoreal(bits_out);
    quantized   = $rtoi($itor(42) + 0.75);
  endfunction
endclass
"#;
    let rnm_hpp = svcc::sv_to_sc("rnm_boundary.sv", sv).expect("sv_to_sc rnm_boundary");
    assert!(
        rnm_hpp
            .contains("using svcc_channel_wreal_avg_t = svcc_rnm_sc_channel<&resolve_avg_real>;"),
        "expected lowered nettype avg channel:\n{rnm_hpp}"
    );
    assert!(
        rnm_hpp
            .contains("using svcc_channel_wreal_sum_t = svcc_rnm_sc_channel<&resolve_sum_real>;"),
        "expected lowered nettype sum channel:\n{rnm_hpp}"
    );

    let main_cpp = r#"
#include <cassert>
#include <cmath>
#include <cstdint>
#include <iostream>
#include <limits>
#include <vector>
#include "rnm_boundary.hpp"

SC_MODULE(rnm_boundary_consumer) {
  sc_core::sc_in<double> v_in{"v_in"};
  sc_core::sc_out<uint64_t> bits_o{"bits_o"};

  void observe() {
    bits_o.write(svcc_realtobits(v_in.read()));
  }

  SC_CTOR(rnm_boundary_consumer) {
    SC_METHOD(observe);
    sensitive << v_in;
  }
};

int sc_main(int argc, char* argv[]) {
  (void)argc; (void)argv;

  // 1. Bit-exact IEEE 754 precision through lowered SV $realtobits / $bitstoreal and sc_signal<double>.
  rnm_codec codec;
  const std::vector<double> test_vals = {
      0.0,
      -0.0,
      3.141592653589793,
      -2.718281828459045e-42,
      1.7976931348623157e+308,
      std::numeric_limits<double>::denorm_min(),
      std::numeric_limits<double>::infinity(),
      -std::numeric_limits<double>::infinity(),
      std::numeric_limits<double>::quiet_NaN()
  };

  sc_core::sc_signal<double> sig_v{"sig_v"};
  sc_core::sc_signal<uint64_t> sig_bits{"sig_bits"};
  rnm_boundary_consumer cons("cons");
  cons.v_in(sig_v);
  cons.bits_o(sig_bits);

  // Lowered IEEE 1800-2023 §6.6.7 user-defined RNM channels bound to SystemC double consumers.
  svcc_channel_wreal_avg_t avg_ch("avg_ch");
  svcc_channel_wreal_sum_t sum_ch("sum_ch");
  svcc_channel_wreal_avg_t avg_ch_rev("avg_ch_rev");
  sc_core::sc_signal<uint64_t> avg_bits{"avg_bits"}, sum_bits{"sum_bits"}, avg_rev_bits{"avg_rev_bits"};
  rnm_boundary_consumer cons_avg("cons_avg"), cons_sum("cons_sum"), cons_avg_rev("cons_avg_rev");
  cons_avg.v_in(avg_ch.sig); cons_avg.bits_o(avg_bits);
  cons_sum.v_in(sum_ch.sig); cons_sum.bits_o(sum_bits);
  cons_avg_rev.v_in(avg_ch_rev.sig); cons_avg_rev.bits_o(avg_rev_bits);

  // Initial delta settle.
  assert(svcc_settle_deltas().converged);

  for (double tv : test_vals) {
    codec.encode_decode(tv);
    const uint64_t expected_bits = svcc_realtobits(tv);
    assert(codec.bits_out == expected_bits);
    assert(svcc_realtobits(codec.roundtrip_v) == expected_bits);
    assert(codec.quantized == 42);

    // Note: sc_signal<double> compares values with operator==, so force transition via a sentinel
    // when testing +0.0 -> -0.0 sign-bit preservation across the port boundary.
    sig_v.write(1.25);
    assert(svcc_settle_deltas().converged);
    sig_v.write(tv);
    assert(svcc_settle_deltas().converged);
    if (!std::isnan(tv)) {
      assert(sig_bits.read() == expected_bits);
    } else {
      assert(std::isnan(svcc_bitstoreal(sig_bits.read())));
    }
  }

  // 2. Multi-driver user-defined nettype resolution (`wreal_avg_t` & `wreal_sum_t`).
  avg_ch.drive(0U, 1.125);
  avg_ch.drive(1U, 1.250);
  avg_ch.drive(2U, 1.375);
  // Reverse driver insertion order on `avg_ch_rev` must produce bit-exact identical IEEE 754 bits!
  avg_ch_rev.drive(2U, 1.375);
  avg_ch_rev.drive(1U, 1.250);
  avg_ch_rev.drive(0U, 1.125);

  sum_ch.drive(0U, 0.25);
  sum_ch.drive(1U, 0.50);
  sum_ch.drive(2U, 1.125);
  assert(svcc_settle_deltas().converged);

  assert(std::fabs(avg_ch.read() - 1.250) < 1e-15);
  assert(avg_bits.read() == avg_rev_bits.read());
  assert(std::fabs(sum_ch.read() - 1.875) < 1e-15);
  assert(sum_bits.read() == svcc_realtobits(1.875));

  // Release driver 2 (high-Z) -> avg of {1.125, 1.250} = 1.1875, sum = 0.75.
  avg_ch.release(2U);
  sum_ch.drive(2U, svcc_wreal_z());
  assert(svcc_settle_deltas().converged);
  assert(std::fabs(avg_ch.read() - 1.1875) < 1e-15);
  assert(std::fabs(sum_ch.read() - 0.75) < 1e-15);

  // 3. Built-in RNM policies: min, max, single-driver conflict -> SVCC_WREAL_X, all-Z -> SVCC_WREAL_Z.
  svcc_rnm_net<&svcc_rnm_resolve_min> min_net;
  svcc_rnm_net<&svcc_rnm_resolve_max> max_net;
  svcc_rnm_net<&svcc_rnm_resolve_single> single_net;
  assert(svcc_is_wreal_z(min_net.resolve()));
  assert(svcc_is_wreal_z(single_net.resolve()));
  min_net.drive(0U, 1.8); min_net.drive(1U, 0.9); min_net.drive(2U, 1.2);
  max_net.drive(0U, 1.8); max_net.drive(1U, 0.9); max_net.drive(2U, 1.2);
  assert(svcc_realtobits(min_net.resolve()) == svcc_realtobits(0.9));
  assert(svcc_realtobits(max_net.resolve()) == svcc_realtobits(1.8));
  single_net.drive(0U, 1.05);
  assert(svcc_realtobits(single_net.resolve()) == svcc_realtobits(1.05));
  single_net.drive(1U, 1.05); // Identical drive value: no conflict
  assert(svcc_realtobits(single_net.resolve()) == svcc_realtobits(1.05));
  single_net.drive(1U, 1.10); // Conflicting drive values -> RNM X sentinel
  assert(svcc_is_wreal_x(single_net.resolve()));

  std::cout << "REAL_RNM_BOUNDARY_PASS\n";
  return 0;
}
"#;

    let stdout = compile_and_run_systemc(
        "real_rnm_boundary",
        &[("rnm_boundary.hpp", &rnm_hpp)],
        main_cpp,
        true,
    );
    assert!(stdout.contains("REAL_RNM_BOUNDARY_PASS"), "{stdout}");
}

/// Packed & unpacked struct boundary marshaling:
/// verifies bit-exact MSB-first field order, 4-state `X`/`Z` preservation on 32-bit, 96-bit
/// (>64-bit), and nested packed structs, mixed-type unpacked struct transport across live
/// Accellera SystemC `sc_core::sc_signal<Struct>` ports, and Z3 RTL proof for packed struct ports.
#[test]
fn packed_and_unpacked_struct_boundary_marshaling() {
    let sv_structs = r#"
package struct_boundary_pkg;
  typedef struct packed {
    logic [3:0]  tag;
    logic        valid;
    logic [10:0] addr;
    logic [15:0] data;
  } bus_pkt32_t;

  typedef struct packed {
    logic [15:0] hdr;
    bit   [31:0] addr;
    logic [47:0] payload;
  } wide_frame96_t;

  typedef struct packed {
    bus_pkt32_t pkt;
    bit [7:0]   crc;
  } nested_pkt40_t;

  typedef struct {
    bus_pkt32_t pkt;
    real        voltage;
    int         seq_id;
    logic [7:0] lanes [0:3];
  } mixed_frame_t;
endpackage
"#;
    let structs_hpp =
        svcc::sv_to_sc("struct_boundary_pkg.sv", sv_structs).expect("sv_to_sc struct_boundary_pkg");
    assert!(
        structs_hpp.contains("static constexpr uint32_t kBits = 96U;"),
        "expected 96-bit wide packed struct:\n{structs_hpp}"
    );
    assert!(
        structs_hpp.contains("static constexpr uint32_t kBits = 40U;"),
        "expected 40-bit nested packed struct:\n{structs_hpp}"
    );

    let main_cpp = r#"
#include <array>
#include <cassert>
#include <iostream>
#include "struct_boundary_pkg.hpp"

SC_MODULE(struct_boundary_echo) {
  sc_core::sc_in<bus_pkt32_t>    pkt_in{"pkt_in"};
  sc_core::sc_out<bus_pkt32_t>   pkt_out{"pkt_out"};
  sc_core::sc_in<wide_frame96_t> wide_in{"wide_in"};
  sc_core::sc_out<wide_frame96_t> wide_out{"wide_out"};
  sc_core::sc_in<nested_pkt40_t> nest_in{"nest_in"};
  sc_core::sc_out<nested_pkt40_t> nest_out{"nest_out"};
  sc_core::sc_in<mixed_frame_t>  mix_in{"mix_in"};
  sc_core::sc_out<mixed_frame_t> mix_out{"mix_out"};

  void forward() {
    // Round-trip packed structs through IEEE 1800 svLogicVecVal words to verify zero bit/state loss.
    bus_pkt32_t p = pkt_in.read();
    svcc_logic_vec_word p_words[1]{};
    p.to_sv_words(p_words);
    bus_pkt32_t p_rt{};
    p_rt.from_sv_words(p_words);
    pkt_out.write(p_rt);

    wide_frame96_t w = wide_in.read();
    svcc_logic_vec_word w_words[3]{};
    w.to_sv_words(w_words);
    wide_frame96_t w_rt{};
    w_rt.from_sv_words(w_words);
    wide_out.write(w_rt);

    nested_pkt40_t n = nest_in.read();
    svcc_logic_vec_word n_words[2]{};
    n.to_sv_words(n_words);
    nested_pkt40_t n_rt{};
    n_rt.from_sv_words(n_words);
    nest_out.write(n_rt);

    mix_out.write(mix_in.read());
  }

  SC_CTOR(struct_boundary_echo) {
    SC_METHOD(forward);
    sensitive << pkt_in << wide_in << nest_in << mix_in;
  }
};

int sc_main(int argc, char* argv[]) {
  (void)argc; (void)argv;
  sc_core::sc_report_handler::set_actions(sc_core::SC_WARNING, sc_core::SC_DO_NOTHING);

  // 1. Verify exact MSB-first IEEE 1800-2023 §7.2.1 layout for 2-state values:
  //    bus_pkt32_t = { tag[3:0] @ [31:28], valid[0] @ [27], addr[10:0] @ [26:16], data[15:0] @ [15:0] }
  bus_pkt32_t p2{};
  p2.tag   = sc_dt::sc_lv<4>("1010");        // 0xA -> bits [31:28]
  p2.valid = sc_dt::sc_lv<1>("1");           // 1   -> bit  [27]
  p2.addr  = sc_dt::sc_lv<11>("01010101010");// 0x2AA -> bits [26:16]
  p2.data  = sc_dt::sc_lv<16>("1100101011111110"); // 0xCAFE -> bits [15:0]
  const uint64_t expected_p2 = (0xAULL << 28) | (1ULL << 27) | (0x2AAULL << 16) | 0xCAFEULL;
  assert(p2.pack_bits() == expected_p2);
  assert(p2.pack_bv() == sc_dt::sc_bv<32>(expected_p2));
  bus_pkt32_t p2_unp{};
  p2_unp.unpack_bv(p2.pack_bv());
  assert(p2_unp == p2);

  // 2. Verify 4-state X/Z preservation in 32-bit, 96-bit (>64-bit), and nested 40-bit packed structs.
  bus_pkt32_t p4{};
  p4.tag   = sc_dt::sc_lv<4>("1XZ0");
  p4.valid = sc_dt::sc_lv<1>("Z");
  p4.addr  = sc_dt::sc_lv<11>("10101X0Z010");
  p4.data  = sc_dt::sc_lv<16>("1100XZ10111100ZZ");
  const sc_dt::sc_lv<32> p4_lv = p4.pack_lv();
  assert(p4_lv == sc_dt::sc_lv<32>("1XZ0Z10101X0Z0101100XZ10111100ZZ"));

  wide_frame96_t w4{};
  w4.hdr     = sc_dt::sc_lv<16>("10100101XXXXZZZZ");
  w4.addr    = 0xDEADBEEFU;
  w4.payload = sc_dt::sc_lv<48>("11110000XXXXZZZZ101001010011110011000011XZ01ZX10");
  const sc_dt::sc_lv<96> w4_lv = w4.pack_lv();
  wide_frame96_t w4_rt{};
  w4_rt.unpack_lv(w4_lv);
  assert(w4_rt == w4);
  assert(w4_rt.hdr.get_bit(7) == sc_dt::Log_X);
  assert(w4_rt.hdr.get_bit(0) == sc_dt::Log_Z);
  assert(w4_rt.payload.get_bit(7) == sc_dt::Log_X);
  assert(w4_rt.payload.get_bit(3) == sc_dt::Log_Z);

  nested_pkt40_t n4{};
  n4.pkt = p4;
  n4.crc = 0x5AU;
  const sc_dt::sc_lv<40> n4_lv = n4.pack_lv();
  assert(n4_lv == sc_dt::sc_lv<40>("1XZ0Z10101X0Z0101100XZ10111100ZZ01011010"));

  mixed_frame_t m4{};
  m4.pkt      = p4;
  m4.voltage  = -0.0; // negative zero must survive bit-exact!
  m4.seq_id   = -77;
  m4.lanes[0] = sc_dt::sc_lv<8>("1010XZ01");
  m4.lanes[1] = sc_dt::sc_lv<8>("0101ZX10");
  m4.lanes[2] = sc_dt::sc_lv<8>("11110000");
  m4.lanes[3] = sc_dt::sc_lv<8>("XXXXXXXX");

  // 3. Transport all 4 struct types across live SystemC sc_signal<Struct> ports.
  sc_core::sc_signal<bus_pkt32_t>    s_pkt_in{"s_pkt_in"}, s_pkt_out{"s_pkt_out"};
  sc_core::sc_signal<wide_frame96_t> s_wide_in{"s_wide_in"}, s_wide_out{"s_wide_out"};
  sc_core::sc_signal<nested_pkt40_t> s_nest_in{"s_nest_in"}, s_nest_out{"s_nest_out"};
  sc_core::sc_signal<mixed_frame_t>  s_mix_in{"s_mix_in"}, s_mix_out{"s_mix_out"};
  struct_boundary_echo echo("echo");
  echo.pkt_in(s_pkt_in);   echo.pkt_out(s_pkt_out);
  echo.wide_in(s_wide_in); echo.wide_out(s_wide_out);
  echo.nest_in(s_nest_in); echo.nest_out(s_nest_out);
  echo.mix_in(s_mix_in);   echo.mix_out(s_mix_out);

  s_pkt_in.write(p4);
  s_wide_in.write(w4);
  s_nest_in.write(n4);
  s_mix_in.write(m4);
  assert(svcc_settle_deltas().converged);

  assert(s_pkt_out.read() == p4);
  assert(s_wide_out.read() == w4);
  assert(s_nest_out.read() == n4);
  assert(s_mix_out.read() == m4);
  assert(svcc_realtobits(s_mix_out.read().voltage) == svcc_realtobits(-0.0));
  assert(s_mix_out.read().lanes[3] == sc_dt::sc_lv<8>("XXXXXXXX"));

  std::cout << "STRUCT_BOUNDARY_PASS\n";
  return 0;
}
"#;

    let stdout = compile_and_run_systemc(
        "struct_boundary",
        &[("struct_boundary_pkg.hpp", &structs_hpp)],
        main_cpp,
        true,
    );
    assert!(stdout.contains("STRUCT_BOUNDARY_PASS"), "{stdout}");

    // Also prove Z3 inductive equivalence for an SV RTL module with packed struct ports.
    let sv_struct_rtl = r#"
typedef struct packed {
  logic [3:0]  tag;
  logic        valid;
  logic [10:0] addr;
  logic [15:0] data;
} rtl_pkt32_t;

module packed_struct_pipe_rtl (
  input  logic       clk,
  input  logic       rst_n,
  input  rtl_pkt32_t in_pkt,
  output rtl_pkt32_t out_pkt
);
  always_ff @(posedge clk or negedge rst_n) begin
    if (!rst_n) begin
      out_pkt <= '0;
    end else begin
      out_pkt.tag   <= in_pkt.tag + 4'd1;
      out_pkt.valid <= in_pkt.valid;
      out_pkt.addr  <= in_pkt.addr ^ 11'h555;
      out_pkt.data  <= in_pkt.data + {12'd0, in_pkt.tag};
    end
  end
endmodule
"#;
    let rep = prove_rtl(
        "packed_struct_pipe_rtl.sv",
        sv_struct_rtl,
        &RtlProveOptions::default(),
    )
    .expect("prove_rtl packed_struct_pipe_rtl");
    assert_eq!(
        rep.generated_cpp.as_ref().map(|r| r.verdict),
        Some(PairVerdict::ProvedInductive),
        "rep={rep:?}"
    );
}

/// Deterministic delta-cycle synchronization across combinational/sequential boundary
/// feedback loops:
/// verifies multi-delta combinational loop convergence, registration-order permutation invariance
/// (`SC_METHOD` SV-first vs SC-first), zero clock-vs-data delta skew through the 4-state
/// `<top>_cosim_boundary` wrapper, bit-exact agreement with an IEEE 1800-2023 §4.4 stratified
/// event reference over 64 cycles, and Z3 inductive equivalence of the lowered RTL modules.
#[test]
fn deterministic_delta_cycle_sync_comb_seq_feedback_loop() {
    let tx_sv = r#"
module tx_handshake_rtl (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       en_i,
  input  logic [7:0] seed_i,
  input  logic       ready_i,
  output logic       valid_o,
  output logic [7:0] data_o,
  output logic       fire_o,
  output logic [7:0] seq_cnt_o,
  output logic [7:0] acc_o
);
  always_comb begin
    valid_o = en_i & rst_n;
    data_o  = seq_cnt_o ^ seed_i;
    fire_o  = valid_o & ready_i;
  end

  always_ff @(posedge clk or negedge rst_n) begin
    if (!rst_n) begin
      seq_cnt_o <= 8'h00;
      acc_o     <= 8'h00;
    end else if (fire_o) begin
      seq_cnt_o <= seq_cnt_o + 8'h01;
      acc_o     <= acc_o + data_o;
    end
  end
endmodule
"#;

    let echo_sv = r#"
module comb_echo_rtl (
  input  logic [7:0] a_i,
  input  logic [7:0] b_i,
  output logic [7:0] y_o
);
  always_comb begin
    y_o = (a_i + b_i) ^ 8'h3C;
  end
endmodule
"#;

    let (mut tx_hpp, tx_design) =
        svcc::sv_rtl_to_sc("tx_handshake_rtl.sv", tx_sv, &[]).expect("sv_rtl_to_sc tx");
    tx_hpp.push_str(&emit_four_state_cosim_bridge(&tx_design));
    let (echo_hpp, _) =
        svcc::sv_rtl_to_sc("comb_echo_rtl.sv", echo_sv, &[]).expect("sv_rtl_to_sc echo");

    let main_cpp = r#"
#include <cassert>
#include <cstdint>
#include <iostream>
#include "tx_handshake_rtl.hpp"
#include "comb_echo_rtl.hpp"

// SystemC Mealy + sequential consumer creating a genuine combinational feedback loop across
// the SV <-> SystemC boundary (`valid_o, data_o -> sc_consumer -> ready_o -> fire_o`).
SC_MODULE(sc_mealy_consumer) {
  sc_core::sc_in<bool>              clk{"clk"};
  sc_core::sc_in<bool>              rst_n{"rst_n"};
  sc_core::sc_in<bool>              backpressure_i{"backpressure_i"};
  sc_core::sc_in<bool>              valid_i{"valid_i"};
  sc_core::sc_in<sc_dt::sc_uint<8>> data_i{"data_i"};
  sc_core::sc_out<bool>             ready_o{"ready_o"};
  sc_core::sc_out<sc_dt::sc_uint<8>> rx_sum_o{"rx_sum_o"};
  sc_core::sc_out<sc_dt::sc_uint<8>> rx_cnt_o{"rx_cnt_o"};

  sc_core::sc_signal<sc_dt::sc_uint<8>> sum_q{"sum_q"};
  sc_core::sc_signal<sc_dt::sc_uint<8>> cnt_q{"cnt_q"};

  void comb_ready() {
    // True Mealy combinational feedback: ready depends combinationally on incoming valid & data[0].
    const bool accept_parity = ((data_i.read().to_uint() & 1U) == 0U) || !backpressure_i.read();
    ready_o.write(rst_n.read() && valid_i.read() && accept_parity);
  }

  void seq_capture() {
    if (!rst_n.read()) {
      sum_q.write(0U);
      cnt_q.write(0U);
    } else if (valid_i.read() && ready_o.read()) {
      sum_q.write(sc_dt::sc_uint<8>((sum_q.read().to_uint() + data_i.read().to_uint()) & 0xFFU));
      cnt_q.write(sc_dt::sc_uint<8>((cnt_q.read().to_uint() + 1U) & 0xFFU));
    }
  }

  void drive_outs() {
    rx_sum_o.write(sum_q.read());
    rx_cnt_o.write(cnt_q.read());
  }

  SC_CTOR(sc_mealy_consumer) {
    SC_METHOD(comb_ready);
    sensitive << rst_n << backpressure_i << valid_i << data_i;
    SC_METHOD(seq_capture);
    sensitive << clk.pos() << rst_n.neg();
    SC_METHOD(drive_outs);
    sensitive << sum_q << cnt_q;
  }
};

// Multi-hop combinational bridge (`sv_stage1 -> sc_bridge -> sv_stage2`) exercising >= 3 deltas.
SC_MODULE(sc_comb_hop_bridge) {
  sc_core::sc_in<sc_dt::sc_uint<8>>  in_v{"in_v"};
  sc_core::sc_out<sc_dt::sc_uint<8>> out_v{"out_v"};
  void comb() {
    out_v.write(sc_dt::sc_uint<8>((in_v.read().to_uint() + 0x11U) & 0xFFU));
  }
  SC_CTOR(sc_comb_hop_bridge) {
    SC_METHOD(comb);
    sensitive << in_v;
  }
};

// Gated combinational loop used to verify bounded oscillation detection in `svcc_settle_deltas`.
SC_MODULE(sc_gated_osc_probe) {
  sc_core::sc_in<bool>  en{"en"};
  sc_core::sc_signal<bool> ring{"ring"};
  void eval_ring() {
    ring.write(en.read() ? !ring.read() : false);
  }
  SC_CTOR(sc_gated_osc_probe) {
    SC_METHOD(eval_ring);
    sensitive << en << ring;
  }
};

// Coupled topology A: SV RTL instantiated BEFORE SystemC consumer (SV-first SC_METHOD registration).
SC_MODULE(coupled_sv_first) {
  sc_core::sc_in<bool> clk{"clk"}, rst_n{"rst_n"}, en_i{"en_i"}, bp_i{"bp_i"};
  sc_core::sc_in<sc_dt::sc_uint<8>> seed_i{"seed_i"};
  sc_core::sc_signal<bool> valid_s{"valid_s"}, ready_s{"ready_s"}, fire_s{"fire_s"};
  sc_core::sc_signal<sc_dt::sc_uint<8>> data_s{"data_s"}, seq_cnt_s{"seq_cnt_s"}, acc_s{"acc_s"};
  sc_core::sc_signal<sc_dt::sc_uint<8>> rx_sum_s{"rx_sum_s"}, rx_cnt_s{"rx_cnt_s"};

  tx_handshake_rtl  sv_tx{"sv_tx"};
  sc_mealy_consumer sc_rx{"sc_rx"};

  SC_CTOR(coupled_sv_first) {
    sv_tx.clk(clk); sv_tx.rst_n(rst_n); sv_tx.en_i(en_i); sv_tx.seed_i(seed_i);
    sv_tx.ready_i(ready_s); sv_tx.valid_o(valid_s); sv_tx.data_o(data_s);
    sv_tx.fire_o(fire_s); sv_tx.seq_cnt_o(seq_cnt_s); sv_tx.acc_o(acc_s);

    sc_rx.clk(clk); sc_rx.rst_n(rst_n); sc_rx.backpressure_i(bp_i);
    sc_rx.valid_i(valid_s); sc_rx.data_i(data_s); sc_rx.ready_o(ready_s);
    sc_rx.rx_sum_o(rx_sum_s); sc_rx.rx_cnt_o(rx_cnt_s);
  }
};

// Coupled topology B: SystemC consumer instantiated BEFORE SV RTL (reversed registration order).
SC_MODULE(coupled_sc_first) {
  sc_core::sc_in<bool> clk{"clk"}, rst_n{"rst_n"}, en_i{"en_i"}, bp_i{"bp_i"};
  sc_core::sc_in<sc_dt::sc_uint<8>> seed_i{"seed_i"};
  sc_core::sc_signal<bool> valid_s{"valid_s"}, ready_s{"ready_s"}, fire_s{"fire_s"};
  sc_core::sc_signal<sc_dt::sc_uint<8>> data_s{"data_s"}, seq_cnt_s{"seq_cnt_s"}, acc_s{"acc_s"};
  sc_core::sc_signal<sc_dt::sc_uint<8>> rx_sum_s{"rx_sum_s"}, rx_cnt_s{"rx_cnt_s"};

  sc_mealy_consumer sc_rx{"sc_rx"};
  tx_handshake_rtl  sv_tx{"sv_tx"};

  SC_CTOR(coupled_sc_first) {
    sc_rx.clk(clk); sc_rx.rst_n(rst_n); sc_rx.backpressure_i(bp_i);
    sc_rx.valid_i(valid_s); sc_rx.data_i(data_s); sc_rx.ready_o(ready_s);
    sc_rx.rx_sum_o(rx_sum_s); sc_rx.rx_cnt_o(rx_cnt_s);

    sv_tx.clk(clk); sv_tx.rst_n(rst_n); sv_tx.en_i(en_i); sv_tx.seed_i(seed_i);
    sv_tx.ready_i(ready_s); sv_tx.valid_o(valid_s); sv_tx.data_o(data_s);
    sv_tx.fire_o(fire_s); sv_tx.seq_cnt_o(seq_cnt_s); sv_tx.acc_o(acc_s);
  }
};

// Coupled topology C: SV RTL wrapped in 4-state `tx_handshake_rtl_cosim_boundary` verifying
// zero clock-vs-data delta skew through the balanced 4-state boundary adapter.
SC_MODULE(coupled_four_state_wrapped) {
  sc_core::sc_in<bool> clk{"clk"}, rst_n{"rst_n"}, en_i{"en_i"}, bp_i{"bp_i"};
  sc_core::sc_in<sc_dt::sc_uint<8>> seed_i{"seed_i"};

  sc_core::sc_signal<sc_dt::sc_logic> clk_4s{"clk_4s"}, rst_n_4s{"rst_n_4s"}, en_4s{"en_4s"};
  sc_core::sc_signal<sc_dt::sc_lv<8>> seed_4s{"seed_4s"};
  sc_core::sc_signal<sc_dt::sc_logic> ready_4s{"ready_4s"}, valid_4s{"valid_4s"}, fire_4s{"fire_4s"};
  sc_core::sc_signal<sc_dt::sc_lv<8>> data_4s{"data_4s"}, seq_cnt_4s{"seq_cnt_4s"}, acc_4s{"acc_4s"};
  sc_core::sc_signal<bool> has_xz{"has_xz"};

  sc_core::sc_signal<bool> valid_2s{"valid_2s"}, ready_2s{"ready_2s"};
  sc_core::sc_signal<sc_dt::sc_uint<8>> data_2s{"data_2s"}, rx_sum_s{"rx_sum_s"}, rx_cnt_s{"rx_cnt_s"};

  tx_handshake_rtl_cosim_boundary sv_tx_4s{"sv_tx_4s"};
  sc_mealy_consumer               sc_rx{"sc_rx"};

  void adapt_in() {
    clk_4s.write(clk.read() ? sc_dt::SC_LOGIC_1 : sc_dt::SC_LOGIC_0);
    rst_n_4s.write(rst_n.read() ? sc_dt::SC_LOGIC_1 : sc_dt::SC_LOGIC_0);
    en_4s.write(en_i.read() ? sc_dt::SC_LOGIC_1 : sc_dt::SC_LOGIC_0);
    seed_4s.write(svcc_dual_rail_to_sc_lv<8>(seed_i.read().to_uint64(), 0ULL));
    ready_4s.write(ready_2s.read() ? sc_dt::SC_LOGIC_1 : sc_dt::SC_LOGIC_0);
  }

  void adapt_out() {
    valid_2s.write(valid_4s.read() == sc_dt::SC_LOGIC_1);
    data_2s.write(sc_dt::sc_uint<8>(svcc_sc_lv_to_u64_safe<8>(data_4s.read())));
  }

  SC_CTOR(coupled_four_state_wrapped) {
    sv_tx_4s.clk(clk_4s); sv_tx_4s.rst_n(rst_n_4s); sv_tx_4s.en_i(en_4s);
    sv_tx_4s.seed_i(seed_4s); sv_tx_4s.ready_i(ready_4s);
    sv_tx_4s.valid_o(valid_4s); sv_tx_4s.data_o(data_4s); sv_tx_4s.fire_o(fire_4s);
    sv_tx_4s.seq_cnt_o(seq_cnt_4s); sv_tx_4s.acc_o(acc_4s);
    sv_tx_4s.svcc_input_has_xz(has_xz);

    sc_rx.clk(clk); sc_rx.rst_n(rst_n); sc_rx.backpressure_i(bp_i);
    sc_rx.valid_i(valid_2s); sc_rx.data_i(data_2s); sc_rx.ready_o(ready_2s);
    sc_rx.rx_sum_o(rx_sum_s); sc_rx.rx_cnt_o(rx_cnt_s);

    SC_METHOD(adapt_in);
    sensitive << clk << rst_n << en_i << seed_i << ready_2s;
    SC_METHOD(adapt_out);
    sensitive << valid_4s << data_4s;
  }
};

// Independent IEEE 1800-2023 §4.4 stratified-event golden reference.
struct sv_stratified_ref {
  uint8_t seq_cnt = 0;
  uint8_t acc     = 0;
  uint8_t rx_sum  = 0;
  uint8_t rx_cnt  = 0;
  bool    valid   = false;
  uint8_t data    = 0;
  bool    ready   = false;
  bool    fire    = false;

  void eval_comb(bool rst_n, bool en, uint8_t seed, bool bp) {
    valid = en && rst_n;
    data  = static_cast<uint8_t>(seq_cnt ^ seed);
    const bool accept_parity = ((data & 1U) == 0U) || !bp;
    ready = rst_n && valid && accept_parity;
    fire  = valid && ready;
  }

  void eval_async_reset(bool rst_n, bool en, uint8_t seed, bool bp) {
    if (!rst_n) {
      seq_cnt = 0;
      acc     = 0;
      rx_sum  = 0;
      rx_cnt  = 0;
    }
    eval_comb(rst_n, en, seed, bp);
  }

  void posedge_nba(bool rst_n, bool en, uint8_t seed, bool bp) {
    // Active/Comb already converged before clock edge; compute all NBA RHS from pre-edge state.
    eval_comb(rst_n, en, seed, bp);
    uint8_t next_seq = seq_cnt;
    uint8_t next_acc = acc;
    uint8_t next_rx_sum = rx_sum;
    uint8_t next_rx_cnt = rx_cnt;
    if (!rst_n) {
      next_seq = 0; next_acc = 0; next_rx_sum = 0; next_rx_cnt = 0;
    } else if (fire) {
      next_seq    = static_cast<uint8_t>((seq_cnt + 1U) & 0xFFU);
      next_acc    = static_cast<uint8_t>((acc + data) & 0xFFU);
      next_rx_sum = static_cast<uint8_t>((rx_sum + data) & 0xFFU);
      next_rx_cnt = static_cast<uint8_t>((rx_cnt + 1U) & 0xFFU);
    }
    // Simultaneous NBA commit.
    seq_cnt = next_seq;
    acc     = next_acc;
    rx_sum  = next_rx_sum;
    rx_cnt  = next_rx_cnt;
    // Post-NBA combinational settle.
    eval_comb(rst_n, en, seed, bp);
  }
};

int sc_main(int argc, char* argv[]) {
  (void)argc; (void)argv;

  // Part A: Multi-hop SV -> SystemC -> SV combinational loop settling in bounded delta cycles.
  sc_core::sc_signal<sc_dt::sc_uint<8>> hop_a{"hop_a"}, hop_b{"hop_b"};
  sc_core::sc_signal<sc_dt::sc_uint<8>> hop_mid1{"hop_mid1"}, hop_mid2{"hop_mid2"}, hop_out{"hop_out"};
  comb_echo_rtl      sv_stage1("sv_stage1");
  sc_comb_hop_bridge sc_bridge("sc_bridge");
  comb_echo_rtl      sv_stage2("sv_stage2");
  sv_stage1.a_i(hop_a);    sv_stage1.b_i(hop_b);    sv_stage1.y_o(hop_mid1);
  sc_bridge.in_v(hop_mid1); sc_bridge.out_v(hop_mid2);
  sv_stage2.a_i(hop_mid2); sv_stage2.b_i(hop_b);    sv_stage2.y_o(hop_out);

  // Part B: 3 coupled SV+SC feedback topologies (SV-first, SC-first, 4-state wrapped).
  sc_core::sc_signal<bool> clk{"clk"}, rst_n{"rst_n"}, en{"en"}, bp{"bp"}, osc_en{"osc_en"};
  sc_core::sc_signal<sc_dt::sc_uint<8>> seed{"seed"};

  sc_gated_osc_probe         osc_probe("osc_probe");
  osc_probe.en(osc_en);
  osc_en.write(false);

  coupled_sv_first           sys_a("sys_a");
  coupled_sc_first           sys_b("sys_b");
  coupled_four_state_wrapped sys_c("sys_c");
  sys_a.clk(clk); sys_a.rst_n(rst_n); sys_a.en_i(en); sys_a.bp_i(bp); sys_a.seed_i(seed);
  sys_b.clk(clk); sys_b.rst_n(rst_n); sys_b.en_i(en); sys_b.bp_i(bp); sys_b.seed_i(seed);
  sys_c.clk(clk); sys_c.rst_n(rst_n); sys_c.en_i(en); sys_c.bp_i(bp); sys_c.seed_i(seed);

  svcc_boundary_phase_controller ctrl{};
  sv_stratified_ref ref{};

  // Drive initial reset + multi-hop combinational check.
  hop_a.write(0x25U);
  hop_b.write(0x13U);
  clk.write(false);
  rst_n.write(false);
  en.write(false);
  bp.write(false);
  seed.write(0U);
  auto init_res = ctrl.settle_comb();
  assert(init_res.converged);
  assert(init_res.deltas_executed >= 2ULL);

  // Verify multi-hop combinational fixed point:
  // mid1 = (0x25 + 0x13) ^ 0x3C = 0x38 ^ 0x3C = 0x04
  // mid2 = 0x04 + 0x11 = 0x15
  // out  = (0x15 + 0x13) ^ 0x3C = 0x28 ^ 0x3C = 0x14
  assert(hop_mid1.read().to_uint() == 0x04U);
  assert(hop_mid2.read().to_uint() == 0x15U);
  assert(hop_out.read().to_uint()  == 0x14U);

  // Also test dynamic multi-hop update at runtime (must take >= 3 delta cycles to settle).
  hop_a.write(0x7AU);
  hop_b.write(0x41U);
  auto hop_res = ctrl.settle_comb();
  assert(hop_res.converged);
  assert(hop_res.deltas_executed >= 3ULL);
  const uint32_t exp_mid1 = ((0x7AU + 0x41U) & 0xFFU) ^ 0x3CU;
  const uint32_t exp_mid2 = (exp_mid1 + 0x11U) & 0xFFU;
  const uint32_t exp_out  = ((exp_mid2 + 0x41U) & 0xFFU) ^ 0x3CU;
  assert(hop_out.read().to_uint() == exp_out);

  // 64-cycle deterministic feedback loop differential verification.
  uint32_t lfsr = 0x1D5A9C37U;
  uint32_t total_fires = 0U;
  for (int cyc = 0; cyc < 64; ++cyc) {
    lfsr ^= lfsr << 13;
    lfsr ^= lfsr >> 17;
    lfsr ^= lfsr << 5;

    const bool cur_rst_n = (cyc >= 2) && (cyc != 31);
    const bool cur_en    = (lfsr & 0x3U) != 0U;
    const bool cur_bp    = ((lfsr >> 2) & 0x1U) != 0U;
    const uint8_t cur_sd = static_cast<uint8_t>((lfsr >> 8) & 0xFFU);

    rst_n.write(cur_rst_n);
    en.write(cur_en);
    bp.write(cur_bp);
    seed.write(cur_sd);
    auto pre = ctrl.settle_comb();
    assert(pre.converged);
    ref.eval_async_reset(cur_rst_n, cur_en, cur_sd, cur_bp);

    // Pre-edge combinational feedback check across all 3 topologies vs IEEE 1800 reference!
    assert(sys_a.valid_s.read() == ref.valid);
    assert(sys_a.ready_s.read() == ref.ready);
    assert(sys_a.fire_s.read()  == ref.fire);
    assert(sys_a.data_s.read().to_uint() == ref.data);

    assert(sys_b.valid_s.read() == ref.valid);
    assert(sys_b.ready_s.read() == ref.ready);
    assert(sys_b.fire_s.read()  == ref.fire);
    assert(sys_b.data_s.read().to_uint() == ref.data);

    assert(sys_c.valid_2s.read() == ref.valid);
    assert(sys_c.ready_2s.read() == ref.ready);
    assert((sys_c.fire_4s.read() == sc_dt::SC_LOGIC_1) == ref.fire);
    assert(sys_c.data_2s.read().to_uint() == ref.data);
    assert(sys_c.has_xz.read() == false);

    if (ref.fire) ++total_fires;

    // Synchronized clock cycle (posedge NBA commit + post-NBA comb settle + negedge).
    assert(ctrl.step_cycle(clk, 5ULL));
    ref.posedge_nba(cur_rst_n, cur_en, cur_sd, cur_bp);

    // Post-edge sequential & combinational check across all 3 topologies vs reference!
    assert(sys_a.seq_cnt_s.read().to_uint() == ref.seq_cnt);
    assert(sys_a.acc_s.read().to_uint()     == ref.acc);
    assert(sys_a.rx_sum_s.read().to_uint()  == ref.rx_sum);
    assert(sys_a.rx_cnt_s.read().to_uint()  == ref.rx_cnt);

    assert(sys_b.seq_cnt_s.read().to_uint() == ref.seq_cnt);
    assert(sys_b.acc_s.read().to_uint()     == ref.acc);
    assert(sys_b.rx_sum_s.read().to_uint()  == ref.rx_sum);
    assert(sys_b.rx_cnt_s.read().to_uint()  == ref.rx_cnt);

    assert(svcc_sc_lv_to_u64_safe<8>(sys_c.seq_cnt_4s.read()) == ref.seq_cnt);
    assert(svcc_sc_lv_to_u64_safe<8>(sys_c.acc_4s.read())     == ref.acc);
    assert(sys_c.rx_sum_s.read().to_uint()                    == ref.rx_sum);
    assert(sys_c.rx_cnt_s.read().to_uint()                    == ref.rx_cnt);
    assert(sys_c.has_xz.read() == false);
  }

  assert(ctrl.cycles == 64ULL);
  assert(total_fires > 15U);
  assert(ctrl.total_comb_deltas > 64ULL);
  assert(ctrl.total_edge_deltas > 64ULL);

  // Part C: Negative check — an enabled combinational oscillation hits the delta bound cleanly.
  osc_en.write(true);
  auto osc_res = svcc_settle_deltas(8ULL);
  assert(!osc_res.converged);
  assert(osc_res.deltas_executed >= 7ULL);
  osc_en.write(false);
  auto rec_res = svcc_settle_deltas(8ULL);
  assert(rec_res.converged);

  std::cout << "DELTA_CYCLE_SYNC_PASS cycles=" << ctrl.cycles
            << " fires=" << total_fires
            << " comb_deltas=" << ctrl.total_comb_deltas
            << " edge_deltas=" << ctrl.total_edge_deltas << "\n";
  return 0;
}
"#;

    let stdout = compile_and_run_systemc(
        "delta_cycle_sync",
        &[
            ("tx_handshake_rtl.hpp", &tx_hpp),
            ("comb_echo_rtl.hpp", &echo_hpp),
        ],
        main_cpp,
        false,
    );
    assert!(stdout.contains("DELTA_CYCLE_SYNC_PASS"), "{stdout}");

    // Z3 formal inductive equivalence on both RTL modules in the feedback loop.
    let tx_rep = prove_rtl("tx_handshake_rtl.sv", tx_sv, &RtlProveOptions::default())
        .expect("prove_rtl tx_handshake_rtl");
    assert_eq!(
        tx_rep.generated_cpp.as_ref().map(|r| r.verdict),
        Some(PairVerdict::ProvedInductive),
        "tx_rep={tx_rep:?}"
    );
    let echo_rep = prove_rtl("comb_echo_rtl.sv", echo_sv, &RtlProveOptions::default())
        .expect("prove_rtl comb_echo_rtl");
    assert_eq!(
        echo_rep.generated_cpp.as_ref().map(|r| r.verdict),
        Some(PairVerdict::ProvedInductive),
        "echo_rep={echo_rep:?}"
    );
}
