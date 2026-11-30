#include <cstdio>
#include <cstdlib>
#include <string>
#include <string_view>

#include "sv/base/diagnostic.hpp"
#include "sv/ir_rtl/lower.hpp"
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
  if (!nl_sv.has_value()) return;

  // SV -> SystemC
  auto sc_src = svcc::sc::EmitSystemC(*nl_sv);
  SVCC_CHECK(sc_src.has_value());
  if (!sc_src.has_value()) return;
  SVCC_CHECK(sc_src->find("SC_MODULE(alu8)") != std::string::npos);

  // SystemC -> Netlist (independent read-back)
  auto nl_sc = svcc::sc::ParseSystemCModule(*sc_src);
  SVCC_CHECK(nl_sc.has_value());
  if (!nl_sc.has_value()) return;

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
  if (!nl_sv.has_value()) return;

  auto sc_src = svcc::sc::EmitSystemC(*nl_sv);
  SVCC_CHECK(sc_src.has_value());
  if (!sc_src.has_value()) return;
  SVCC_CHECK(sc_src->find("void eval_seq()") != std::string::npos);

  auto nl_sc = svcc::sc::ParseSystemCModule(*sc_src);
  SVCC_CHECK(nl_sc.has_value());
  if (!nl_sc.has_value()) return;

  auto proof = svcc::equiv::ProveNetlistEquiv(*nl_sv, *nl_sc, {.bmc_depth = 6, .check_induction = true});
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
  if (!nl_good.has_value() || !nl_bug.has_value()) return;

  auto proof = svcc::equiv::ProveNetlistEquiv(*nl_good, *nl_bug);
  SVCC_CHECK(proof.has_value());
  if (proof.has_value()) {
    SVCC_CHECK(proof->status == svcc::equiv::EquivStatus::kCounterexampleSat);
    SVCC_CHECK(proof->diverging_port == "y");
    SVCC_CHECK(!proof->witness.empty());
  }
}

}  // namespace

int main() {
  TestCombRoundTripAndZ3Equiv();
  TestSeqCounterInductiveProof();
  TestBugInjectionCatchesCounterexample();
  if (g_failures != 0) {
    std::fprintf(stderr, "svcc_cpp_test: %d failure(s)\n", g_failures);
    return 1;
  }
  std::puts("svcc_cpp_test: ALL PASSED");
  return 0;
}
