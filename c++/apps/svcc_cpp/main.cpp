#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <sstream>
#include <string>
#include <string_view>
#include <vector>

#include "sv/base/diagnostic.hpp"
#include "sv/base/format.hpp"
#include "sv/ir_rtl/lower.hpp"
#include "sv/sema/elab.hpp"
#include "sv/syntax/parser.hpp"
#include "sv/syntax/preprocessor.hpp"
#include "sv/syntax/source.hpp"
#include "svcc/equiv/z3_equiv.hpp"
#include "svcc/sc/systemc.hpp"

namespace {

void PrintUsage() {
  std::fputs(
      "svcc-cpp — Pure-C++23 SV <-> SystemC compiler & Z3 equivalence prover over svlang/c++\n"
      "Usage:\n"
      "  svcc-cpp sv2sc     <file.sv>  [-o out.hpp] [--top M] [-G K=V]\n"
      "  svcc-cpp sv2uvm    <file.sv>  [-o out.hpp]\n"
      "  svcc-cpp sc2sv     <file.hpp> [-o out.sv]\n"
      "  svcc-cpp rtl-prove <file.sv>  [--bmc K] [--top M] [-G K=V]\n"
      "  svcc-cpp equiv     <a.sv> <b.sv> [--bmc K] [--top M]\n",
      stderr);
}

sv::Result<sv::ir_rtl::Netlist> CompileSvFileToNetlist(
    const std::filesystem::path& path, const sv::sema::ElaborateOptions& elab_opts_in,
    const sv::ir_rtl::LowerOptions& lower_opts, sv::DiagnosticBag& diags) {
  sv::syntax::SourceManager sources;
  SV_ASSIGN_OR_RETURN(uint32_t fid, sources.LoadFile(path));
  sv::syntax::PreprocessOptions pp_opts;
  pp_opts.diagnostics = &diags;
  sv::syntax::Preprocessor pp(sources, pp_opts);
  SV_ASSIGN_OR_RETURN(auto toks, pp.PreprocessFiles({fid}));
  SV_ASSIGN_OR_RETURN(auto unit, sv::syntax::ParseTokens(toks, {}, &sources, &diags));
  sv::sema::ElaborateOptions elab_opts = elab_opts_in;
  elab_opts.sources = &sources;
  elab_opts.diagnostics = &diags;
  SV_ASSIGN_OR_RETURN(auto design, sv::sema::Elaborate(unit, elab_opts));
  return sv::ir_rtl::LowerToNetlist(design, lower_opts, &diags);
}

bool WriteOutput(const std::string& out_path, const std::string& content) {
  if (out_path.empty()) {
    std::fwrite(content.data(), 1, content.size(), stdout);
    return true;
  }
  std::ofstream ofs(out_path, std::ios::binary | std::ios::trunc);
  if (!ofs.is_open()) {
    std::fprintf(stderr, "svcc-cpp: failed to write '%s'\n", out_path.c_str());
    return false;
  }
  ofs.write(content.data(), static_cast<std::streamsize>(content.size()));
  return ofs.good();
}

}  // namespace

int main(int argc, char** argv) {
  if (argc < 2) {
    PrintUsage();
    return 2;
  }
  const std::string_view cmd = argv[1];
  if (cmd == "-h" || cmd == "--help") {
    PrintUsage();
    return 0;
  }

  sv::sema::ElaborateOptions elab_opts;
  sv::ir_rtl::LowerOptions lower_opts;
  lower_opts.blast_memories = 64;  // Blast small register arrays into SystemC sc_signal FFs.
  svcc::equiv::ProveEquivOptions equiv_opts;
  std::string out_path;
  std::vector<std::filesystem::path> files;

  for (int i = 2; i < argc; ++i) {
    const std::string_view arg = argv[i];
    if (arg == "-o" && i + 1 < argc) {
      out_path = argv[++i];
    } else if (arg == "--top" && i + 1 < argc) {
      elab_opts.top_module = argv[++i];
    } else if (arg == "-G" && i + 1 < argc) {
      const std::string_view kv = argv[++i];
      if (const size_t eq = kv.find('='); eq != std::string_view::npos) {
        elab_opts.param_overrides.emplace(std::string(kv.substr(0, eq)),
                                          std::string(kv.substr(eq + 1)));
      }
    } else if (arg == "--bmc" && i + 1 < argc) {
      equiv_opts.bmc_depth = static_cast<uint32_t>(std::strtoul(argv[++i], nullptr, 10));
    } else if (arg == "--blast-memories" && i + 1 < argc) {
      lower_opts.blast_memories = static_cast<uint32_t>(std::strtoul(argv[++i], nullptr, 10));
    } else if (!arg.empty() && arg[0] == '-') {
      std::fprintf(stderr, "svcc-cpp: unknown option '%s'\n", argv[i]);
      return 2;
    } else {
      files.emplace_back(argv[i]);
    }
  }

  if (cmd == "sv2sc") {
    if (files.size() != 1) {
      std::fputs("svcc-cpp sv2sc: expected exactly one .sv file\n", stderr);
      return 2;
    }
    sv::DiagnosticBag diags;
    auto nl = CompileSvFileToNetlist(files[0], elab_opts, lower_opts, diags);
    if (!nl.has_value()) {
      std::fprintf(stderr, "%s\n", nl.error().Format().c_str());
      return 1;
    }
    auto sc = svcc::sc::EmitSystemC(*nl);
    if (!sc.has_value()) {
      std::fprintf(stderr, "%s\n", sc.error().Format().c_str());
      return 1;
    }
    return WriteOutput(out_path, *sc) ? 0 : 1;
  }

  if (cmd == "sv2uvm") {
    if (files.size() != 1) {
      std::fputs("svcc-cpp sv2uvm: expected exactly one .sv file\n", stderr);
      return 2;
    }
    sv::DiagnosticBag diags;
    sv::syntax::SourceManager sources;
    const uint32_t uvm_preamble_fid = sources.AddBuffer(
        "<uvm_macros_builtin.svh>",
        "`define uvm_object_utils(T)\n"
        "`define uvm_component_utils(T)\n"
        "`define uvm_object_utils_begin(T)\n"
        "`define uvm_object_utils_end\n"
        "`define uvm_component_utils_begin(T)\n"
        "`define uvm_component_utils_end\n"
        "`define uvm_field_int(A, F)\n"
        "`define uvm_field_enum(T, A, F)\n"
        "`define uvm_field_object(A, F)\n"
        "`define uvm_field_string(A, F)\n"
        "`define uvm_info(ID, MSG, VERB)\n"
        "`define uvm_error(ID, MSG)\n");
    auto fid = sources.LoadFile(files[0]);
    if (!fid.has_value()) {
      std::fprintf(stderr, "%s\n", fid.error().Format().c_str());
      return 1;
    }
    sv::syntax::PreprocessOptions pp_opts;
    pp_opts.diagnostics = &diags;
    sv::syntax::Preprocessor pp(sources, pp_opts);
    auto toks = pp.PreprocessFiles({uvm_preamble_fid, *fid});
    if (!toks.has_value()) {
      std::fprintf(stderr, "%s\n", toks.error().Format().c_str());
      return 1;
    }
    const sv::syntax::FeatureFlags feats{.enable_crv = true, .enable_coverage = true};
    auto unit = sv::syntax::ParseTokens(*toks, feats, &sources, &diags);
    if (!unit.has_value()) {
      std::fprintf(stderr, "%s\n", unit.error().Format().c_str());
      return 1;
    }
    auto hdr = svcc::sc::EmitUvmTestbench(*unit);
    if (!hdr.has_value()) {
      std::fprintf(stderr, "%s\n", hdr.error().Format().c_str());
      return 1;
    }
    return WriteOutput(out_path, *hdr) ? 0 : 1;
  }

  if (cmd == "sc2sv") {
    if (files.size() != 1) {
      std::fputs("svcc-cpp sc2sv: expected exactly one SystemC header file\n", stderr);
      return 2;
    }
    std::ifstream ifs(files[0]);
    if (!ifs.is_open()) {
      std::fprintf(stderr, "svcc-cpp: cannot open '%s'\n", files[0].c_str());
      return 1;
    }
    std::ostringstream ss;
    ss << ifs.rdbuf();
    auto nl = svcc::sc::ParseSystemCModule(ss.str());
    if (!nl.has_value()) {
      std::fprintf(stderr, "%s\n", nl.error().Format().c_str());
      return 1;
    }
    auto sv_out = svcc::sc::EmitSystemVerilog(*nl);
    if (!sv_out.has_value()) {
      std::fprintf(stderr, "%s\n", sv_out.error().Format().c_str());
      return 1;
    }
    return WriteOutput(out_path, *sv_out) ? 0 : 1;
  }

  if (cmd == "rtl-prove") {
    if (files.size() != 1) {
      std::fputs("svcc-cpp rtl-prove: expected exactly one .sv file\n", stderr);
      return 2;
    }
    sv::DiagnosticBag diags;
    auto sv_nl = CompileSvFileToNetlist(files[0], elab_opts, lower_opts, diags);
    if (!sv_nl.has_value()) {
      std::fprintf(stderr, "%s\n", sv_nl.error().Format().c_str());
      return 1;
    }
    auto sc_code = svcc::sc::EmitSystemC(*sv_nl);
    if (!sc_code.has_value()) {
      std::fprintf(stderr, "%s\n", sc_code.error().Format().c_str());
      return 1;
    }
    auto sc_nl = svcc::sc::ParseSystemCModule(*sc_code);
    if (!sc_nl.has_value()) {
      std::fprintf(stderr, "%s\n", sc_nl.error().Format().c_str());
      return 1;
    }
    auto proof = svcc::equiv::ProveNetlistEquiv(*sv_nl, *sc_nl, equiv_opts);
    if (!proof.has_value()) {
      std::fprintf(stderr, "%s\n", proof.error().Format().c_str());
      return 1;
    }
    std::fprintf(stdout, "%s: %s\n", sv_nl->top_name.c_str(), proof->summary.c_str());
    return (proof->status == svcc::equiv::EquivStatus::kEquivalentUnsat) ? 0 : 1;
  }

  if (cmd == "equiv") {
    if (files.size() != 2) {
      std::fputs("svcc-cpp equiv: expected two .sv files\n", stderr);
      return 2;
    }
    sv::DiagnosticBag diags;
    auto nl_a = CompileSvFileToNetlist(files[0], elab_opts, lower_opts, diags);
    if (!nl_a.has_value()) {
      std::fprintf(stderr, "%s\n", nl_a.error().Format().c_str());
      return 1;
    }
    auto nl_b = CompileSvFileToNetlist(files[1], elab_opts, lower_opts, diags);
    if (!nl_b.has_value()) {
      std::fprintf(stderr, "%s\n", nl_b.error().Format().c_str());
      return 1;
    }
    auto proof = svcc::equiv::ProveNetlistEquiv(*nl_a, *nl_b, equiv_opts);
    if (!proof.has_value()) {
      std::fprintf(stderr, "%s\n", proof.error().Format().c_str());
      return 1;
    }
    std::fprintf(stdout, "%s vs %s: %s\n", nl_a->top_name.c_str(), nl_b->top_name.c_str(),
                 proof->summary.c_str());
    return (proof->status == svcc::equiv::EquivStatus::kEquivalentUnsat) ? 0 : 1;
  }

  std::fprintf(stderr, "svcc-cpp: unknown subcommand '%s'\n", argv[1]);
  PrintUsage();
  return 2;
}
