//! IEEE 1800-2023 memory file I/O (`$readmemh`/`$readmemb`/`$writememh`/`$writememb`,
//! §21.4), formatting/plusargs/math (`$sformatf`/`%p`, `$timeformat`/`%t`, `$test$plusargs`,
//! `$value$plusargs`, §20.8 math), and streaming slice packing/unpacking (`{<< slice {...}}` /
//! `{>> slice {...}}`, §11.4.14) end-to-end SV-to-SystemC verification tests.

use std::path::{Path, PathBuf};
use std::process::Command;
use svcc::prove::{prove_rtl, RtlProveOptions};
use svcc_equiv::pair::PairVerdict;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("svcc-iostream-{tag}-{}", std::process::id()));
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
    let run = Command::new(&bin)
        .current_dir(&dir)
        .output()
        .expect("run binary");
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "binary failed for {tag}:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    stdout
}

/// IEEE 1800-2023 §21.4: `$readmemh`/`$readmemb` and `$writememh`/`$writememb`
/// with `@addr` directives, comments, underscores, start/finish bounds, and both
/// ascending `[0:7]` and descending `[7:0]` memory index ranges.
#[test]
fn readmem_writemem_addr_bounds_and_range_directions() {
    let sv = r#"
class mem_io_bench;
  logic [7:0] mem_asc  [0:7];
  logic [7:0] mem_desc [7:0];
  logic [7:0] mem_part [0:7];
  logic [7:0] mem_rt   [0:7];

  function void load_all(input string hex_file, input string bin_file);
    $readmemh(hex_file, mem_asc);
    $readmemb(bin_file, mem_desc);
    $readmemh(hex_file, mem_part, 2, 5);
  endfunction

  function void dump_and_reload(input string out_hex, input string out_bin);
    $writememh(out_hex, mem_asc, 1, 5);
    $writememb(out_bin, mem_desc, 7, 4);
    $readmemh(out_hex, mem_rt, 1, 5);
  endfunction
endclass
"#;

    let hpp = svcc::sv_to_sc("mem_io.sv", sv).expect("sv_to_sc mem_io");
    assert!(hpp.contains("svcc_readmemh"), "hpp=\n{hpp}");
    assert!(hpp.contains("svcc_readmemb"), "hpp=\n{hpp}");
    assert!(hpp.contains("svcc_writememh"), "hpp=\n{hpp}");
    assert!(hpp.contains("svcc_writememb"), "hpp=\n{hpp}");

    let main_cpp = r#"
#include "mem_io.hpp"
#include <cassert>
#include <cstdio>
#include <fstream>
#include <string>
#include <vector>

static std::vector<std::string> read_lines(const std::string& p) {
  std::ifstream ifs(p);
  std::vector<std::string> lines;
  std::string line;
  while (std::getline(ifs, line)) {
    if (!line.empty()) lines.push_back(line);
  }
  return lines;
}

int main() {
  const std::string hex_in  = "mem_in.hex";
  const std::string bin_in  = "mem_in.bin";
  const std::string hex_out = "mem_out.hex";
  const std::string bin_out = "mem_out.bin";

  {
    std::ofstream f(hex_in);
    f << "// Hex fixture with comments, underscores, and @addr jump\n";
    f << "1_A 2B /* inline comment */ 3C\n";
    f << "@05\n";
    f << "5E 6F\n";
  }
  {
    std::ofstream f(bin_in);
    f << "// Binary fixture for descending [7:0] array\n";
    f << "1010_0001 0101_0010\n";
    f << "@04\n";
    f << "1111_0000 0000_1111\n";
  }

  mem_io_bench b;
  b.load_all(hex_in, bin_in);

  // Ascending [0:7]: 0->0x1A, 1->0x2B, 2->0x3C, 3->0, 4->0, 5->0x5E, 6->0x6F, 7->0
  assert(static_cast<uint64_t>(b.mem_asc[0]) == 0x1AULL);
  assert(static_cast<uint64_t>(b.mem_asc[1]) == 0x2BULL);
  assert(static_cast<uint64_t>(b.mem_asc[2]) == 0x3CULL);
  assert(static_cast<uint64_t>(b.mem_asc[3]) == 0x00ULL);
  assert(static_cast<uint64_t>(b.mem_asc[4]) == 0x00ULL);
  assert(static_cast<uint64_t>(b.mem_asc[5]) == 0x5EULL);
  assert(static_cast<uint64_t>(b.mem_asc[6]) == 0x6FULL);
  assert(static_cast<uint64_t>(b.mem_asc[7]) == 0x00ULL);

  // Descending [7:0]: starts at 7 and decrements -> 7->0xA1, 6->0x52, @04->4->0xF0, 3->0x0F
  assert(static_cast<uint64_t>(b.mem_desc[7]) == 0xA1ULL);
  assert(static_cast<uint64_t>(b.mem_desc[6]) == 0x52ULL);
  assert(static_cast<uint64_t>(b.mem_desc[5]) == 0x00ULL);
  assert(static_cast<uint64_t>(b.mem_desc[4]) == 0xF0ULL);
  assert(static_cast<uint64_t>(b.mem_desc[3]) == 0x0FULL);

  // Bounded read [2..5]: starts at 2 -> 2->0x1A, 3->0x2B, 4->0x3C, @05->5->0x5E; 6 ignored
  assert(static_cast<uint64_t>(b.mem_part[0]) == 0x00ULL);
  assert(static_cast<uint64_t>(b.mem_part[1]) == 0x00ULL);
  assert(static_cast<uint64_t>(b.mem_part[2]) == 0x1AULL);
  assert(static_cast<uint64_t>(b.mem_part[3]) == 0x2BULL);
  assert(static_cast<uint64_t>(b.mem_part[4]) == 0x3CULL);
  assert(static_cast<uint64_t>(b.mem_part[5]) == 0x5EULL);
  assert(static_cast<uint64_t>(b.mem_part[6]) == 0x00ULL);

  // Write bounded ranges and verify file output + round-trip reload.
  b.dump_and_reload(hex_out, bin_out);
  auto hlines = read_lines(hex_out);
  assert(hlines.size() == 5);
  assert(hlines[0] == "2b");
  assert(hlines[1] == "3c");
  assert(hlines[2] == "00");
  assert(hlines[3] == "00");
  assert(hlines[4] == "5e");

  auto blines = read_lines(bin_out);
  assert(blines.size() == 4);
  assert(blines[0] == "10100001");
  assert(blines[1] == "01010010");
  assert(blines[2] == "00000000");
  assert(blines[3] == "11110000");

  // Reloaded round-trip memory matches indices 1..5 of mem_asc.
  for (int64_t i = 1; i <= 5; ++i) {
    assert(static_cast<uint64_t>(b.mem_rt[i]) == static_cast<uint64_t>(b.mem_asc[i]));
  }
  assert(static_cast<uint64_t>(b.mem_rt[0]) == 0ULL);
  assert(static_cast<uint64_t>(b.mem_rt[6]) == 0ULL);

  std::puts("SVCC_READMEM_WRITEMEM_OK");
  return 0;
}
"#;

    let out = compile_and_run_cpp(
        "readmem_writemem",
        &[("mem_io.hpp", &hpp), ("main.cpp", main_cpp)],
        &["-Werror"],
    );
    assert!(out.contains("SVCC_READMEM_WRITEMEM_OK"), "out={out}");
}

/// IEEE 1800-2023 §21.2, §21.6, §20.8: `$test$plusargs`, `$value$plusargs`,
/// `$sformatf`/`%p`, `$timeformat`/`%t`, real/integer math functions in SystemC,
/// plus Z3 equivalence proof for dynamic RTL `$clog2`.
#[test]
fn format_plusargs_timeformat_and_math_functions() {
    let sv = r#"
package fmt_pkg;
  typedef struct packed {
    bit [7:0]  opcode;
    bit [15:0] addr;
  } hdr_t;
endpackage

class io_math_bench;
  import fmt_pkg::*;

  int         flag_hit;
  int         miss_hit;
  int         cfg_count;
  int unsigned cfg_hex;
  string      cfg_name;
  int         unmatched_ret;
  string      fmt_summary;
  string      fmt_pat_str;
  string      fmt_time_str;
  int         log2_val;
  real        math_hypot;
  real        math_pow;
  real        math_log10;
  real        math_trig;
  real        math_floor_ceil;
  hdr_t       hdr;
  bit [7:0]   lanes [0:2];

  function void run_plusargs();
    flag_hit = $test$plusargs("VERBOSE");
    miss_hit = $test$plusargs("NO_SUCH_FLAG");
    if ($value$plusargs("COUNT=%d", cfg_count)) begin
      cfg_count = cfg_count + 1;
    end
    void'($value$plusargs("ADDR=%h", cfg_hex));
    void'($value$plusargs("NAME=%s", cfg_name));
    unmatched_ret = $value$plusargs("ABSENT=%d", miss_hit);
  endfunction

  function void run_format(input real sim_ns);
    hdr.opcode = 8'h2A;
    hdr.addr   = 16'h1234;
    lanes[0]   = 8'd10;
    lanes[1]   = 8'd20;
    lanes[2]   = 8'd30;
    $timeformat(-9, 2, " ns", 10);
    fmt_summary  = $sformatf("cnt=%0d hex=%0h name=%s pct=%%", cfg_count, cfg_hex, cfg_name);
    fmt_pat_str  = $sformatf("hdr=%p lanes=%p", hdr, lanes);
    fmt_time_str = $sformatf("t=%t t0=%0t", sim_ns, sim_ns);
  endfunction

  function void run_math(input int unsigned n, input real x, input real y);
    log2_val        = $clog2(n);
    math_hypot      = $hypot(x, y);
    math_pow        = $pow(2.0, 5.0) + $sqrt(81.0);
    math_log10      = $log10(1000.0) + $ln($exp(2.0));
    math_trig       = $sin(0.0) + $cos(0.0);
    math_floor_ceil = $floor(3.7) + $ceil(3.2);
  endfunction
endclass
"#;

    let hpp = svcc::sv_to_sc("fmt_plusargs_math.sv", sv).expect("sv_to_sc fmt_plusargs_math");
    let main_cpp = r#"
#include "fmt_plusargs_math.hpp"
#include <cassert>
#include <cmath>
#include <cstdio>

static bool near(double a, double b) {
  return std::fabs(a - b) < 1e-9;
}

int main() {
  svcc_plusargs::set_args({"+VERBOSE", "+COUNT=41", "+ADDR=BEEF", "+NAME=axi_smoke"});

  io_math_bench b;
  b.run_plusargs();
  assert(b.flag_hit == 1);
  assert(b.miss_hit == 0);
  assert(b.cfg_count == 42);
  assert(b.cfg_hex == 0xBEEFU);
  assert(b.cfg_name == "axi_smoke");
  assert(b.unmatched_ret == 0);

  b.run_format(12.5);
  assert(b.fmt_summary == "cnt=42 hex=beef name=axi_smoke pct=%");
  assert(b.fmt_pat_str == "hdr='{opcode:42, addr:4660} lanes='{10, 20, 30}");
  assert(b.fmt_time_str == "t=  12.50 ns t0=12.50 ns");

  b.run_math(17U, 3.0, 4.0);
  assert(b.log2_val == 5);
  assert(near(b.math_hypot, 5.0));
  assert(near(b.math_pow, 41.0));
  assert(near(b.math_log10, 5.0));
  assert(near(b.math_trig, 1.0));
  assert(near(b.math_floor_ceil, 7.0));

  std::puts("SVCC_FORMAT_PLUSARGS_MATH_OK");
  return 0;
}
"#;

    let out = compile_and_run_cpp(
        "format_plusargs_math",
        &[("fmt_plusargs_math.hpp", &hpp), ("main.cpp", main_cpp)],
        &["-Werror"],
    );
    assert!(out.contains("SVCC_FORMAT_PLUSARGS_MATH_OK"), "out={out}");

    // Also prove dynamic RTL `$clog2` lowering equivalence with Z3.
    let sv_rtl = r#"
module dyn_clog2_rtl (
  input  logic [7:0] din,
  output logic [3:0] log_dyn,
  output logic [3:0] log_const
);
  localparam int C = $clog2(17);
  always_comb begin
    log_dyn   = 4'($clog2(din));
    log_const = 4'(C);
  end
endmodule
"#;
    let rep = prove_rtl("dyn_clog2_rtl.sv", sv_rtl, &RtlProveOptions::default())
        .expect("prove_rtl on dynamic $clog2");
    assert_eq!(
        rep.generated_cpp.as_ref().map(|r| r.verdict),
        Some(PairVerdict::ProvedInductive),
        "report: {rep:?}"
    );
}

/// IEEE 1800-2023 §11.4.14: streaming operators `{<< slice {...}}` and `{>> slice {...}}`
/// covering explicit numeric/parameterized/type slice widths, non-divisible remainder slices,
/// bit/nibble/byte/halfword reversal, unpacked array & `with` slice packing/unpacking,
/// MSB-aligned wider-source unpack, and sequential NBA unpack — proved by Z3.
#[test]
fn streaming_explicit_slice_pack_unpack_proved_by_z3() {
    let sv = r#"
module stream_slice_rtl #(parameter int NIB = 4) (
  input  logic        clk,
  input  logic        rst_n,
  input  logic [7:0]  a,
  input  logic [7:0]  b,
  input  logic [1:0]  rem_hi,
  input  logic [7:0]  rem_lo,
  input  logic [15:0] word16,
  input  logic [31:0] word32,
  input  logic [7:0]  in_arr [0:3],
  output logic [15:0] rev_bit16,
  output logic [15:0] rev_nib16,
  output logic [15:0] rev_byte_type,
  output logic [31:0] rev_half32,
  output logic [9:0]  rem_pack10,
  output logic [1:0]  rem_unp_hi,
  output logic [7:0]  rem_unp_lo,
  output logic [15:0] arr_slice_pack,
  output logic [7:0]  out_arr [0:1],
  output logic [3:0]  msb_unp_hi,
  output logic [3:0]  msb_unp_lo,
  output logic [7:0]  seq_b0,
  output logic [7:0]  seq_b1
);
  always_comb begin
    // Explicit numeric, parameterized, and type slice widths.
    rev_bit16      = {<< 1 {a, b}};
    rev_nib16      = {<< NIB {a, b}};
    rev_byte_type  = {<< byte {a, b}};
    rev_half32     = {<< shortint {word32}};

    // Non-divisible 10-bit pack and inverse unpack with 4-bit slice width.
    rem_pack10 = {<< 4 {rem_hi, rem_lo}};
    { << 4 {rem_unp_hi, rem_unp_lo} } = rem_pack10;

    // Unpacked array `with [...]` pack and array target unpack.
    arr_slice_pack = {<< 8 {in_arr with [1 +: 2]}};
    out_arr        = {<< 8 {word16}};

    // Wider-source MSB-aligned unpack (`16`-bit word into `8`-bit streaming target).
    { << 4 {msb_unp_hi, msb_unp_lo} } = word16;
  end

  always_ff @(posedge clk or negedge rst_n) begin
    if (!rst_n) begin
      seq_b0 <= 8'd0;
      seq_b1 <= 8'd0;
    end else begin
      { << 8 {seq_b0, seq_b1} } <= word16;
    end
  end
endmodule
"#;

    let rep = prove_rtl("stream_slice_rtl.sv", sv, &RtlProveOptions::default())
        .expect("prove_rtl on streaming slice ops");
    assert_eq!(
        rep.generated_cpp.as_ref().map(|r| r.verdict),
        Some(PairVerdict::ProvedInductive),
        "report: {rep:?}"
    );
}
