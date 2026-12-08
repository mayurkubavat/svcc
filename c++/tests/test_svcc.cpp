#include <array>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <string>
#include <string_view>
#include <vector>

#include "sv/base/diagnostic.hpp"
#include "sv/ir_rtl/lower.hpp"
#include "sv/query/filelist.hpp"
#include "sv/sema/elab.hpp"
#include "sv/syntax/parser.hpp"
#include "sv/syntax/preprocessor.hpp"
#include "sv/syntax/source.hpp"
#include "svcc/equiv/z3_equiv.hpp"
#include "svcc/sc/systemc.hpp"

namespace {

int g_failures = 0;

void Check(bool cond, const char* expr, int line) {
  if (!cond) {
    std::fprintf(stderr, "FAIL line %d: %s\n", line, expr);
    ++g_failures;
  }
}

#define SVCC_CHECK(x) Check(static_cast<bool>(x), #x, __LINE__)

sv::Result<sv::ir_rtl::Netlist> LowerSv(std::string_view src) {
  sv::syntax::SourceManager sm;
  const uint32_t fid = sm.AddBuffer("test.sv", std::string(src));
  sv::DiagnosticBag diags;
  sv::syntax::PreprocessOptions pp_opts;
  pp_opts.diagnostics = &diags;
  sv::syntax::Preprocessor pp(sm, pp_opts);
  SV_ASSIGN_OR_RETURN(auto toks, pp.PreprocessFiles({fid}));
  SV_ASSIGN_OR_RETURN(auto unit, sv::syntax::ParseTokens(toks, {}, &sm, &diags));
  sv::sema::ElaborateOptions eopts;
  eopts.sources = &sm;
  eopts.diagnostics = &diags;
  SV_ASSIGN_OR_RETURN(auto design, sv::sema::Elaborate(unit, eopts));
  return sv::ir_rtl::LowerToNetlist(design, {}, &diags);
}

void TestCombRoundTripAndZ3Equiv() {
  const std::string sv_src = R"(
module alu8 (
  input  logic [7:0] a,
  input  logic [7:0] b,
  input  logic       sub,
  output logic [7:0] y,
  output logic       zero
);
  assign y    = sub ? (a - b) : (a + b);
  assign zero = (y == 8'd0);
endmodule
)";
  auto nl_sv = LowerSv(sv_src);
  SVCC_CHECK(nl_sv.has_value());
  if (!nl_sv.has_value())
    return;

  // SV -> SystemC
  auto sc_src = svcc::sc::EmitSystemC(*nl_sv);
  SVCC_CHECK(sc_src.has_value());
  if (!sc_src.has_value())
    return;
  SVCC_CHECK(sc_src->find("SC_MODULE(alu8)") != std::string::npos);

  // SystemC -> Netlist (independent read-back)
  auto nl_sc = svcc::sc::ParseSystemCModule(*sc_src);
  SVCC_CHECK(nl_sc.has_value());
  if (!nl_sc.has_value())
    return;

  // Formal Z3 QF_BV proof: SV netlist == lifted SystemC netlist
  auto proof = svcc::equiv::ProveNetlistEquiv(*nl_sv, *nl_sc);
  SVCC_CHECK(proof.has_value());
  if (proof.has_value()) {
    SVCC_CHECK(proof->status == svcc::equiv::EquivStatus::kEquivalentUnsat);
    SVCC_CHECK(proof->proved_inductive);
  }

  // Reverse direction: SystemC -> SystemVerilog -> re-lower -> Z3 proof
  auto sv_back = svcc::sc::EmitSystemVerilog(*nl_sc);
  SVCC_CHECK(sv_back.has_value());
  if (sv_back.has_value()) {
    auto nl_back = LowerSv(*sv_back);
    SVCC_CHECK(nl_back.has_value());
    if (nl_back.has_value()) {
      auto rt_proof = svcc::equiv::ProveNetlistEquiv(*nl_sv, *nl_back);
      SVCC_CHECK(rt_proof.has_value());
      if (rt_proof.has_value()) {
        SVCC_CHECK(rt_proof->status == svcc::equiv::EquivStatus::kEquivalentUnsat);
      }
    }
  }
}

void TestSeqCounterInductiveProof() {
  const std::string sv_src = R"(
module counter8 (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       en,
  output logic [7:0] q
);
  always_ff @(posedge clk or negedge rst_n) begin
    if (!rst_n)
      q <= 8'd0;
    else if (en)
      q <= q + 8'd1;
  end
endmodule
)";
  auto nl_sv = LowerSv(sv_src);
  SVCC_CHECK(nl_sv.has_value());
  if (!nl_sv.has_value())
    return;

  auto sc_src = svcc::sc::EmitSystemC(*nl_sv);
  SVCC_CHECK(sc_src.has_value());
  if (!sc_src.has_value())
    return;
  SVCC_CHECK(sc_src->find("void eval_seq()") != std::string::npos);

  auto nl_sc = svcc::sc::ParseSystemCModule(*sc_src);
  SVCC_CHECK(nl_sc.has_value());
  if (!nl_sc.has_value())
    return;

  auto proof =
      svcc::equiv::ProveNetlistEquiv(*nl_sv, *nl_sc, {.bmc_depth = 6, .check_induction = true});
  SVCC_CHECK(proof.has_value());
  if (proof.has_value()) {
    SVCC_CHECK(proof->status == svcc::equiv::EquivStatus::kEquivalentUnsat);
    SVCC_CHECK(proof->proved_inductive);
  }
}

void TestBugInjectionCatchesCounterexample() {
  const std::string good_sv = R"(
module add8 (
  input  logic [7:0] a,
  input  logic [7:0] b,
  output logic [7:0] y
);
  assign y = a + b;
endmodule
)";
  const std::string buggy_sv = R"(
module add8 (
  input  logic [7:0] a,
  input  logic [7:0] b,
  output logic [7:0] y
);
  assign y = a ^ b;
endmodule
)";
  auto nl_good = LowerSv(good_sv);
  auto nl_bug = LowerSv(buggy_sv);
  SVCC_CHECK(nl_good.has_value() && nl_bug.has_value());
  if (!nl_good.has_value() || !nl_bug.has_value())
    return;

  auto proof = svcc::equiv::ProveNetlistEquiv(*nl_good, *nl_bug);
  SVCC_CHECK(proof.has_value());
  if (proof.has_value()) {
    SVCC_CHECK(proof->status == svcc::equiv::EquivStatus::kCounterexampleSat);
    SVCC_CHECK(proof->diverging_port == "y");
    SVCC_CHECK(!proof->witness.empty());
  }
}

void TestUvmCraveFc4scEmission() {
  const std::string sv_src = R"(
typedef enum bit [1:0] {
  AXI_FIXED = 2'd0,
  AXI_INCR  = 2'd1,
  AXI_WRAP  = 2'd2
} axi_burst_e;

class apb_item extends uvm_sequence_item;
  rand bit [31:0] paddr;
  randc bit [2:0] id;
  rand bit        pwrite;

  constraint c_apb {
    (paddr & 32'h3) == 32'h0;
    paddr inside {[32'h4000_0000 : 32'h4000_0FFF]};
    soft pwrite == 1'b1;
  }

  covergroup cg_apb;
    cp_dir: coverpoint pwrite {
      bins rd = {0};
      bins wr = {1};
    }
    cp_id: coverpoint id {
      bins low = {[0:3]};
    }
    cx_dir_id: cross cp_dir, cp_id;
  endgroup
endclass
)";
  sv::syntax::SourceManager sm;
  const uint32_t fid = sm.AddBuffer("uvm_test.sv", sv_src);
  sv::DiagnosticBag diags;
  sv::syntax::PreprocessOptions pp_opts;
  pp_opts.diagnostics = &diags;
  sv::syntax::Preprocessor pp(sm, pp_opts);
  auto toks = pp.PreprocessFiles({fid});
  SVCC_CHECK(toks.has_value());
  if (!toks.has_value())
    return;
  const sv::syntax::FeatureFlags feats{.enable_crv = true, .enable_coverage = true};
  auto unit = sv::syntax::ParseTokens(*toks, feats, &sm, &diags);
  SVCC_CHECK(unit.has_value());
  if (!unit.has_value())
    return;
  auto hdr = svcc::sc::EmitUvmTestbench(*unit);
  SVCC_CHECK(hdr.has_value());
  if (!hdr.has_value())
    return;
  SVCC_CHECK(hdr->find("enum class axi_burst_e") != std::string::npos);
  SVCC_CHECK(hdr->find("class apb_item : public uvm::uvm_sequence_item, public crave::rand_obj") !=
             std::string::npos);
  SVCC_CHECK(hdr->find("crave::randv<uint32_t> paddr") != std::string::npos);
  SVCC_CHECK(hdr->find("crave::soft_constraint") != std::string::npos);
  SVCC_CHECK(hdr->find("class cg_apb : public fc4sc::covergroup") != std::string::npos);
  SVCC_CHECK(hdr->find("fc4sc::cross<uint64_t> cx_dir_id") != std::string::npos);
}

void WriteTextFile(const std::filesystem::path& p, std::string_view content) {
  std::filesystem::create_directories(p.parent_path());
  std::ofstream ofs(p, std::ios::binary | std::ios::trunc);
  ofs.write(content.data(), static_cast<std::streamsize>(content.size()));
}

void TestFilelistArgsMacroCallSiteAndZ3Equiv() {
  const std::filesystem::path tmp =
      std::filesystem::temp_directory_path() / "svcc_cpp_filelist_macro_test";
  std::error_code ec;
  std::filesystem::remove_all(tmp, ec);

  const std::filesystem::path inc_dir = tmp / "sub" / "inc";
  const std::filesystem::path extra_inc = tmp / "extra_inc";
  const std::filesystem::path rtl_dir = tmp / "sub" / "rtl";
  WriteTextFile(inc_dir / "defs.svh",
                "`define ADD_BIAS(Y, A, B) assign Y = (A) + (B) + 8'(`BIAS);\n");
  WriteTextFile(extra_inc / "extra.svh", "`define EXTRA_OK 1\n");
  WriteTextFile(rtl_dir / "leaf.sv",
                "`include \"defs.svh\"\n"
                "`include \"extra.svh\"\n"
                "module leaf #(parameter int K = 1) (\n"
                "  input  logic [7:0] a,\n"
                "  output logic [7:0] y\n"
                ");\n"
                "  `ifdef USE_MACRO\n"
                "    `ADD_BIAS(y, a, K[7:0])\n"
                "  `else\n"
                "    assign y = a;\n"
                "  `endif\n"
                "endmodule\n");
  WriteTextFile(rtl_dir / "top.sv",
                "module top #(parameter int P = 2) (\n"
                "  input  logic       clk,\n"
                "  input  logic [7:0] a,\n"
                "  output logic [7:0] q\n"
                ");\n"
                "  logic [7:0] w;\n"
                "  leaf #(.K(P)) u_leaf (.a(a), .y(w));\n"
                "  always_ff @(posedge clk) q <= w;\n"
                "endmodule\n");
  const std::filesystem::path fl_path = tmp / "sub" / "design.f";
  WriteTextFile(fl_path,
                "-timescale 1ns/1ps\n"
                "+incdir+inc\n"
                "+define+USE_MACRO\n"
                "-C rtl\n"
                "leaf.sv\n"
                "top.sv\n");

  const std::string inc_env = extra_inc.string();
  sv::query::FilelistParseOptions fl_opts;
  fl_opts.env_lookup = [&](std::string_view key) -> std::optional<std::string> {
    if (key == "SVCC_TEST_EXTRA_INC") {
      return inc_env;
    }
    return std::nullopt;
  };
  const std::string fl_str = fl_path.string();
  const std::array<std::string_view, 9> cli_args = {
      "-F", fl_str, "-I", "$SVCC_TEST_EXTRA_INC", "-D", "BIAS=3", "-G", "P=5", "-top=top",
  };
  auto fl = sv::query::ParseFilelistArgs(cli_args, fl_opts);
  SVCC_CHECK(fl.has_value());
  if (!fl.has_value()) {
    std::filesystem::remove_all(tmp, ec);
    return;
  }
  SVCC_CHECK(fl->diagnostics.empty());
  SVCC_CHECK(fl->timescale == "1ns/1ps");
  SVCC_CHECK(fl->files.size() == 2u);
  SVCC_CHECK(fl->top_modules.size() == 1u && fl->top_modules[0] == "top");
  SVCC_CHECK(fl->defines.contains("USE_MACRO"));
  SVCC_CHECK(fl->defines.contains("BIAS") && fl->defines.at("BIAS") == "3");

  sv::syntax::SourceManager sm;
  for (const std::string& inc : fl->include_dirs) {
    sm.AddIncludeDir(inc);
  }
  std::vector<uint32_t> fids;
  for (const std::string& f : fl->files) {
    auto fid = sm.LoadFile(f);
    SVCC_CHECK(fid.has_value());
    if (!fid.has_value()) {
      std::filesystem::remove_all(tmp, ec);
      return;
    }
    fids.push_back(*fid);
  }
  sv::DiagnosticBag diags;
  sv::syntax::PreprocessOptions pp_opts;
  pp_opts.diagnostics = &diags;
  pp_opts.initial_defines = fl->defines;
  pp_opts.max_include_depth = 256u;
  pp_opts.max_macro_depth = 256u;
  pp_opts.max_macro_expansions = 10'000'000ULL;
  pp_opts.max_expanded_bytes = size_t{512} * size_t{1024} * size_t{1024};
  pp_opts.record_metadata = true;
  sv::syntax::Preprocessor pp(sm, pp_opts);
  auto pp_out = pp.PreprocessFiles(fids);
  SVCC_CHECK(pp_out.has_value());
  if (!pp_out.has_value()) {
    std::filesystem::remove_all(tmp, ec);
    return;
  }
  SVCC_CHECK(!pp_out->macro_defs.empty());
  SVCC_CHECK(!pp_out->macro_refs.empty());

  auto unit = sv::syntax::ParseTokens(*pp_out, {}, &sm, &diags);
  SVCC_CHECK(unit.has_value());
  if (!unit.has_value()) {
    std::filesystem::remove_all(tmp, ec);
    return;
  }
  sv::sema::ElaborateOptions eopts;
  eopts.top_module = fl->top_modules.back();
  for (const auto& [k, v] : fl->param_overrides) {
    eopts.param_overrides.insert_or_assign(k, v);
  }
  eopts.sources = &sm;
  eopts.diagnostics = &diags;
  auto design = sv::sema::Elaborate(*unit, eopts);
  SVCC_CHECK(design.has_value());
  if (!design.has_value()) {
    std::filesystem::remove_all(tmp, ec);
    return;
  }
  auto nl_sv = sv::ir_rtl::LowerToNetlist(*design, {}, &diags);
  SVCC_CHECK(nl_sv.has_value());
  if (!nl_sv.has_value()) {
    std::filesystem::remove_all(tmp, ec);
    return;
  }

  auto sc_src = svcc::sc::EmitSystemC(*nl_sv, {.sources = &sm});
  SVCC_CHECK(sc_src.has_value());
  if (!sc_src.has_value()) {
    std::filesystem::remove_all(tmp, ec);
    return;
  }
  // Verify SV file:line:col and macro call-site attribution comments are emitted.
  SVCC_CHECK(sc_src->find("// svcc:src ") != std::string::npos);
  SVCC_CHECK(sc_src->find("leaf.sv:8:") != std::string::npos);
  SVCC_CHECK(sc_src->find("(macro ") != std::string::npos);
  SVCC_CHECK(sc_src->find("defs.svh:1:") != std::string::npos);

  // Verify SystemC comments do not disturb read-back or Z3 equivalence proof.
  auto nl_sc = svcc::sc::ParseSystemCModule(*sc_src);
  SVCC_CHECK(nl_sc.has_value());
  if (nl_sc.has_value()) {
    auto proof = svcc::equiv::ProveNetlistEquiv(*nl_sv, *nl_sc);
    SVCC_CHECK(proof.has_value());
    if (proof.has_value()) {
      SVCC_CHECK(proof->status == svcc::equiv::EquivStatus::kEquivalentUnsat);
      SVCC_CHECK(proof->proved_inductive);
    }
  }
  std::filesystem::remove_all(tmp, ec);
}

void TestVcsCompatOperatorsAndMacroDiagAttribution() {
  const std::string vcs_sv = R"(
module vcs_cmp (
  input  logic [3:0] a,
  input  logic [3:0] b,
  output logic       eq_w,
  output logic       neq_w
);
  assign eq_w  = (a =?= b);
  assign neq_w = (a !?= b);
endmodule
)";
  // Without vcs_compat_ops, =?= must fail cleanly.
  {
    sv::syntax::SourceManager sm;
    const uint32_t fid = sm.AddBuffer("vcs.sv", vcs_sv);
    sv::DiagnosticBag diags;
    sv::syntax::PreprocessOptions pp_opts;
    pp_opts.diagnostics = &diags;
    pp_opts.vcs_compat_ops = false;
    sv::syntax::Preprocessor pp(sm, pp_opts);
    auto pp_out = pp.PreprocessFiles({fid});
    SVCC_CHECK(!pp_out.has_value() ||
               !sv::syntax::ParseTokens(*pp_out, {}, &sm, &diags).has_value());
  }

  // With vcs_compat_ops = true + record_metadata = true, lowers and proves via Z3.
  {
    sv::syntax::SourceManager sm;
    const uint32_t fid = sm.AddBuffer("vcs.sv", vcs_sv);
    sv::DiagnosticBag diags;
    sv::syntax::PreprocessOptions pp_opts;
    pp_opts.diagnostics = &diags;
    pp_opts.vcs_compat_ops = true;
    pp_opts.record_metadata = true;
    sv::syntax::Preprocessor pp(sm, pp_opts);
    auto pp_out = pp.PreprocessFiles({fid});
    SVCC_CHECK(pp_out.has_value());
    if (!pp_out.has_value())
      return;
    auto unit = sv::syntax::ParseTokens(*pp_out, {}, &sm, &diags);
    SVCC_CHECK(unit.has_value());
    if (!unit.has_value())
      return;
    sv::sema::ElaborateOptions eopts;
    eopts.sources = &sm;
    eopts.diagnostics = &diags;
    auto design = sv::sema::Elaborate(*unit, eopts);
    SVCC_CHECK(design.has_value());
    if (!design.has_value())
      return;
    auto nl_sv = sv::ir_rtl::LowerToNetlist(*design, {}, &diags);
    SVCC_CHECK(nl_sv.has_value());
    if (!nl_sv.has_value())
      return;
    auto sc_src = svcc::sc::EmitSystemC(*nl_sv, {.sources = &sm});
    SVCC_CHECK(sc_src.has_value());
    if (!sc_src.has_value())
      return;
    auto nl_sc = svcc::sc::ParseSystemCModule(*sc_src);
    SVCC_CHECK(nl_sc.has_value());
    if (!nl_sc.has_value())
      return;
    auto proof = svcc::equiv::ProveNetlistEquiv(*nl_sv, *nl_sc);
    SVCC_CHECK(proof.has_value());
    if (proof.has_value()) {
      SVCC_CHECK(proof->status == svcc::equiv::EquivStatus::kEquivalentUnsat);
    }
  }

  // Macro call-site error attribution via ResolveCallSiteLoc + EnrichDiagnostic.
  {
    sv::VfsOverlay overlay;
    overlay.SetFile("macros.svh", "`define BAD_ASSIGN(DST, SRC) assign DST = SRC;\n");
    auto snap = overlay.Freeze(1);

    sv::syntax::SourceManager sm;
    const uint32_t top_fid = sm.AddBuffer("bad_top.sv",
                                          "`include \"macros.svh\"\n"
                                          "module bad_top(input logic a, output logic y);\n"
                                          "  `BAD_ASSIGN(missing_sig, a)\n"
                                          "endmodule\n");
    sv::DiagnosticBag diags;
    sv::syntax::PreprocessOptions pp_opts;
    pp_opts.diagnostics = &diags;
    pp_opts.record_metadata = true;
    pp_opts.vfs = snap;
    sv::syntax::Preprocessor pp(sm, pp_opts);
    auto pp_out = pp.PreprocessFiles({top_fid});
    SVCC_CHECK(pp_out.has_value() && !diags.HasErrors());
    if (!pp_out.has_value() || diags.HasErrors())
      return;
    auto unit = sv::syntax::ParseTokens(*pp_out, {}, &sm, &diags);
    SVCC_CHECK(unit.has_value());
    if (!unit.has_value())
      return;
    sv::sema::ElaborateOptions eopts;
    eopts.sources = &sm;
    eopts.diagnostics = &diags;
    auto design = sv::sema::Elaborate(*unit, eopts);
    SVCC_CHECK(design.has_value());
    if (!design.has_value())
      return;
    auto nl = sv::ir_rtl::LowerToNetlist(*design, {}, &diags);
    SVCC_CHECK(!nl.has_value());
    if (!nl.has_value()) {
      SVCC_CHECK(nl.error().loc.HasExpansion());
      const sv::SourceLoc call_loc = sm.ResolveCallSiteLoc(nl.error().loc);
      const sv::syntax::SourceFile* call_file = sm.GetFile(call_loc.file);
      SVCC_CHECK(call_file != nullptr && call_file->path == "bad_top.sv");
      SVCC_CHECK(call_loc.line == 3u);
      sv::Diagnostic d = sv::Diagnostic::FromError(nl.error());
      sm.EnrichDiagnostic(d, nl.error().loc);
      SVCC_CHECK(!d.notes.empty());
    }
  }
}

}  // namespace

int main() {
  TestCombRoundTripAndZ3Equiv();
  TestSeqCounterInductiveProof();
  TestBugInjectionCatchesCounterexample();
  TestUvmCraveFc4scEmission();
  TestFilelistArgsMacroCallSiteAndZ3Equiv();
  TestVcsCompatOperatorsAndMacroDiagAttribution();
  if (g_failures != 0) {
    std::fprintf(stderr, "svcc_cpp_test: %d failure(s)\n", g_failures);
    return 1;
  }
  std::puts("svcc_cpp_test: ALL PASSED");
  return 0;
}
