#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <optional>
#include <span>
#include <sstream>
#include <string>
#include <string_view>
#include <vector>

#include "sv/base/diagnostic.hpp"
#include "sv/base/format.hpp"
#include "sv/ir_rtl/lower.hpp"
#include "sv/query/filelist.hpp"
#include "sv/sema/elab.hpp"
#include "sv/syntax/parser.hpp"
#include "sv/syntax/preprocessor.hpp"
#include "sv/syntax/source.hpp"
#include "svcc/equiv/z3_equiv.hpp"
#include "svcc/sc/systemc.hpp"

namespace {

constexpr uint32_t kRaisedIncludeDepth = 256u;
constexpr uint32_t kRaisedMacroDepth = 256u;
constexpr uint64_t kRaisedMacroExpansions = 10'000'000ULL;
constexpr size_t kRaisedExpandedBytes = size_t{512} * size_t{1024} * size_t{1024};

void PrintUsage() {
  std::fputs(
      "svcc-cpp — Pure-C++23 SV <-> SystemC compiler & Z3 equivalence prover over svlang/c++\n"
      "Usage:\n"
      "  svcc-cpp sv2sc     <files/filelist args...> [-o out.hpp] [--top M] [-G K=V] "
      "[-vcs-compat]\n"
      "  svcc-cpp sv2uvm    <files/filelist args...> [-o out.hpp] [-vcs-compat]\n"
      "  svcc-cpp sc2sv     <file.hpp> [-o out.sv]\n"
      "  svcc-cpp rtl-prove <files/filelist args...> [--bmc K] [--top M] [-G K=V] [-vcs-compat]\n"
      "  svcc-cpp equiv     <a.sv> <b.sv> [--bmc K] [--top M] [-G K=V] [-vcs-compat]\n"
      "Filelist & Simulator Flags (for sv2sc, sv2uvm, rtl-prove):\n"
      "  -f <list> | -F <list> | -C <dir> | +incdir+<dir> | -I <dir>\n"
      "  +define+<D> | -D <D> | -top <M> | -timescale <T> | -G <K=V> | $VAR | -vcs-compat\n",
      stderr);
}

struct CliOptions {
  std::string out_path;
  sv::sema::ElaborateOptions elab_opts;
  sv::ir_rtl::LowerOptions lower_opts;
  svcc::equiv::ProveEquivOptions equiv_opts;
  bool vcs_compat = false;
  std::vector<std::string_view> design_args;
};

sv::syntax::PreprocessOptions MakeRaisedPreprocessOptions(const sv::query::FilelistResult& fl,
                                                          bool vcs_compat,
                                                          sv::DiagnosticBag& diags) {
  sv::syntax::PreprocessOptions pp_opts;
  pp_opts.diagnostics = &diags;
  pp_opts.initial_defines = fl.defines;
  pp_opts.max_include_depth = kRaisedIncludeDepth;
  pp_opts.max_macro_depth = kRaisedMacroDepth;
  pp_opts.max_macro_expansions = kRaisedMacroExpansions;
  pp_opts.max_expanded_bytes = kRaisedExpandedBytes;
  pp_opts.vcs_compat_ops = vcs_compat;
  pp_opts.record_metadata = true;
  return pp_opts;
}

void PrintDiagnostics(sv::DiagnosticBag& diags, const sv::syntax::SourceManager& sources,
                      const sv::Error* fallback_err = nullptr) {
  for (sv::Diagnostic& d : diags.MutableDiagnostics()) {
    if (d.span.file_id != 0 && d.span.file_path.empty()) {
      if (const sv::syntax::SourceFile* sf = sources.GetFile(d.span.file_id); sf != nullptr) {
        d.span.file_path = sf->path;
      }
    }
    if (fallback_err != nullptr && fallback_err->loc.HasExpansion() && d.notes.empty()) {
      sources.EnrichDiagnostic(d, fallback_err->loc);
    }
  }
  if (diags.Empty() && fallback_err != nullptr) {
    sv::Diagnostic d = sv::Diagnostic::FromError(*fallback_err);
    if (fallback_err->loc.IsKnown()) {
      const sv::SourceLoc call_loc = sources.ResolveCallSiteLoc(fallback_err->loc);
      d.span = sources.MakeSpan(call_loc);
      sources.EnrichDiagnostic(d, fallback_err->loc);
    }
    diags.Emit(std::move(d));
  }
  if (!diags.Empty()) {
    const std::string rendered = sv::RenderHuman(diags, sources.MakeSourceLookup(), false);
    std::fwrite(rendered.data(), 1, rendered.size(), stderr);
    return;
  }
  if (fallback_err != nullptr) {
    if (fallback_err->loc.IsKnown()) {
      const sv::SourceLoc call_loc = sources.ResolveCallSiteLoc(fallback_err->loc);
      std::fprintf(stderr, "%s: %s\n", sources.FormatLoc(call_loc).c_str(),
                   fallback_err->message.c_str());
    } else {
      std::fprintf(stderr, "%s\n", fallback_err->Format().c_str());
    }
  }
}

bool ParseFilelistDesignArgs(std::span<const std::string_view> args,
                             sv::query::FilelistResult& out) {
  sv::query::FilelistParseOptions fl_opts;
  auto res = sv::query::ParseFilelistArgs(args, fl_opts);
  if (!res.has_value()) {
    std::fprintf(stderr, "%s\n", res.error().Format().c_str());
    return false;
  }
  out = std::move(*res);
  sv::DiagnosticBag fl_diags;
  bool bad_cli_flag = false;
  for (const sv::Diagnostic& d : out.diagnostics) {
    if (d.severity == sv::DiagnosticSeverity::kWarning && d.span.file_path == "<args>" &&
        d.message.starts_with("unrecognized filelist option")) {
      sv::Diagnostic promoted = d;
      promoted.severity = sv::DiagnosticSeverity::kError;
      fl_diags.Emit(std::move(promoted));
      bad_cli_flag = true;
    } else {
      fl_diags.Emit(d);
    }
  }
  if (!fl_diags.Empty()) {
    const std::string rendered = sv::RenderHuman(fl_diags, {}, false);
    std::fwrite(rendered.data(), 1, rendered.size(), stderr);
  }
  return !fl_diags.HasErrors() && !bad_cli_flag;
}

sv::Result<sv::ir_rtl::Netlist> CompileFilelistToNetlist(
    sv::syntax::SourceManager& sources, const sv::query::FilelistResult& fl,
    const sv::sema::ElaborateOptions& elab_opts_in, const sv::ir_rtl::LowerOptions& lower_opts,
    bool vcs_compat, sv::DiagnosticBag& diags) {
  for (const std::string& inc : fl.include_dirs) {
    sources.AddIncludeDir(inc);
  }
  std::vector<uint32_t> file_ids;
  file_ids.reserve(fl.files.size() + fl.lib_files.size());
  for (const std::string& f : fl.files) {
    SV_ASSIGN_OR_RETURN(uint32_t fid, sources.LoadFile(f));
    file_ids.push_back(fid);
  }
  for (const std::string& lf : fl.lib_files) {
    SV_ASSIGN_OR_RETURN(uint32_t fid, sources.LoadFile(lf));
    file_ids.push_back(fid);
  }

  sv::syntax::PreprocessOptions pp_opts = MakeRaisedPreprocessOptions(fl, vcs_compat, diags);
  sv::syntax::Preprocessor pp(sources, pp_opts);
  SV_ASSIGN_OR_RETURN(auto pp_out, pp.PreprocessFiles(file_ids));
  SV_ASSIGN_OR_RETURN(auto unit, sv::syntax::ParseTokens(pp_out, {}, &sources, &diags));

  sv::sema::ElaborateOptions elab_opts = elab_opts_in;
  if (!fl.top_modules.empty() && !elab_opts.top_module.has_value()) {
    elab_opts.top_module = fl.top_modules.back();
  }
  for (const auto& [k, v] : fl.param_overrides) {
    elab_opts.param_overrides.insert_or_assign(k, v);
  }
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

  CliOptions cli;
  cli.lower_opts.blast_memories = 64;  // Blast small register arrays into SystemC sc_signal FFs.

  for (int i = 2; i < argc; ++i) {
    const std::string_view arg = argv[i];
    if (arg == "-o" && i + 1 < argc) {
      cli.out_path = argv[++i];
    } else if (arg == "--bmc" && i + 1 < argc) {
      cli.equiv_opts.bmc_depth = static_cast<uint32_t>(std::strtoul(argv[++i], nullptr, 10));
    } else if (arg == "--blast-memories" && i + 1 < argc) {
      cli.lower_opts.blast_memories = static_cast<uint32_t>(std::strtoul(argv[++i], nullptr, 10));
    } else if (arg == "-vcs-compat" || arg == "--vcs-compat") {
      cli.vcs_compat = true;
    } else {
      cli.design_args.push_back(arg);
    }
  }

  if (cmd == "sv2sc") {
    sv::query::FilelistResult fl;
    if (!ParseFilelistDesignArgs(cli.design_args, fl) || fl.files.empty()) {
      if (fl.files.empty() && fl.diagnostics.empty()) {
        std::fputs("svcc-cpp sv2sc: expected at least one .sv file or -f/-F filelist\n", stderr);
      }
      return 2;
    }
    sv::DiagnosticBag diags;
    sv::syntax::SourceManager sources;
    auto nl =
        CompileFilelistToNetlist(sources, fl, cli.elab_opts, cli.lower_opts, cli.vcs_compat, diags);
    if (!nl.has_value()) {
      PrintDiagnostics(diags, sources, &nl.error());
      return 1;
    }
    const svcc::sc::EmitSystemCOptions emit_opts{
        .include_systemc_header = true,
        .emit_svcc_metadata = true,
        .sources = &sources,
    };
    auto sc = svcc::sc::EmitSystemC(*nl, emit_opts);
    if (!sc.has_value()) {
      PrintDiagnostics(diags, sources, &sc.error());
      return 1;
    }
    return WriteOutput(cli.out_path, *sc) ? 0 : 1;
  }

  if (cmd == "sv2uvm") {
    sv::query::FilelistResult fl;
    if (!ParseFilelistDesignArgs(cli.design_args, fl) || fl.files.empty()) {
      if (fl.files.empty() && fl.diagnostics.empty()) {
        std::fputs("svcc-cpp sv2uvm: expected at least one .sv file or -f/-F filelist\n", stderr);
      }
      return 2;
    }
    sv::DiagnosticBag diags;
    sv::syntax::SourceManager sources;
    for (const std::string& inc : fl.include_dirs) {
      sources.AddIncludeDir(inc);
    }
    const uint32_t uvm_preamble_fid = sources.AddBuffer("<uvm_macros_builtin.svh>",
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
    std::vector<uint32_t> file_ids{uvm_preamble_fid};
    for (const std::string& f : fl.files) {
      auto fid = sources.LoadFile(f);
      if (!fid.has_value()) {
        PrintDiagnostics(diags, sources, &fid.error());
        return 1;
      }
      file_ids.push_back(*fid);
    }
    for (const std::string& lf : fl.lib_files) {
      auto fid = sources.LoadFile(lf);
      if (!fid.has_value()) {
        PrintDiagnostics(diags, sources, &fid.error());
        return 1;
      }
      file_ids.push_back(*fid);
    }
    sv::syntax::PreprocessOptions pp_opts = MakeRaisedPreprocessOptions(fl, cli.vcs_compat, diags);
    sv::syntax::Preprocessor pp(sources, pp_opts);
    auto toks = pp.PreprocessFiles(file_ids);
    if (!toks.has_value()) {
      PrintDiagnostics(diags, sources, &toks.error());
      return 1;
    }
    const sv::syntax::FeatureFlags feats{.enable_crv = true, .enable_coverage = true};
    auto unit = sv::syntax::ParseTokens(*toks, feats, &sources, &diags);
    if (!unit.has_value()) {
      PrintDiagnostics(diags, sources, &unit.error());
      return 1;
    }
    const svcc::sc::EmitUvmOptions uvm_opts{.sources = &sources};
    auto hdr = svcc::sc::EmitUvmTestbench(*unit, uvm_opts);
    if (!hdr.has_value()) {
      PrintDiagnostics(diags, sources, &hdr.error());
      return 1;
    }
    return WriteOutput(cli.out_path, *hdr) ? 0 : 1;
  }

  if (cmd == "sc2sv") {
    if (cli.design_args.size() != 1 ||
        (!cli.design_args[0].empty() && cli.design_args[0][0] == '-')) {
      std::fputs("svcc-cpp sc2sv: expected exactly one SystemC header file\n", stderr);
      return 2;
    }
    const std::filesystem::path sc_path(cli.design_args[0]);
    std::ifstream ifs(sc_path);
    if (!ifs.is_open()) {
      std::fprintf(stderr, "svcc-cpp: cannot open '%s'\n", sc_path.c_str());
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
    return WriteOutput(cli.out_path, *sv_out) ? 0 : 1;
  }

  if (cmd == "rtl-prove") {
    sv::query::FilelistResult fl;
    if (!ParseFilelistDesignArgs(cli.design_args, fl) || fl.files.empty()) {
      if (fl.files.empty() && fl.diagnostics.empty()) {
        std::fputs("svcc-cpp rtl-prove: expected at least one .sv file or -f/-F filelist\n",
                   stderr);
      }
      return 2;
    }
    sv::DiagnosticBag diags;
    sv::syntax::SourceManager sources;
    auto sv_nl =
        CompileFilelistToNetlist(sources, fl, cli.elab_opts, cli.lower_opts, cli.vcs_compat, diags);
    if (!sv_nl.has_value()) {
      PrintDiagnostics(diags, sources, &sv_nl.error());
      return 1;
    }
    const svcc::sc::EmitSystemCOptions emit_opts{
        .include_systemc_header = true,
        .emit_svcc_metadata = true,
        .sources = &sources,
    };
    auto sc_code = svcc::sc::EmitSystemC(*sv_nl, emit_opts);
    if (!sc_code.has_value()) {
      PrintDiagnostics(diags, sources, &sc_code.error());
      return 1;
    }
    auto sc_nl = svcc::sc::ParseSystemCModule(*sc_code);
    if (!sc_nl.has_value()) {
      std::fprintf(stderr, "%s\n", sc_nl.error().Format().c_str());
      return 1;
    }
    auto proof = svcc::equiv::ProveNetlistEquiv(*sv_nl, *sc_nl, cli.equiv_opts);
    if (!proof.has_value()) {
      std::fprintf(stderr, "%s\n", proof.error().Format().c_str());
      return 1;
    }
    std::fprintf(stdout, "%s: %s\n", sv_nl->top_name.c_str(), proof->summary.c_str());
    return (proof->status == svcc::equiv::EquivStatus::kEquivalentUnsat) ? 0 : 1;
  }

  if (cmd == "equiv") {
    sv::query::FilelistResult fl;
    if (!ParseFilelistDesignArgs(cli.design_args, fl) || fl.files.size() != 2) {
      if (fl.files.size() != 2 && fl.diagnostics.empty()) {
        std::fputs("svcc-cpp equiv: expected two .sv files\n", stderr);
      }
      return 2;
    }
    auto compile_one = [&](const std::string& file) -> sv::Result<sv::ir_rtl::Netlist> {
      sv::query::FilelistResult single_fl = fl;
      single_fl.files = {file};
      sv::DiagnosticBag diags;
      sv::syntax::SourceManager sources;
      auto res = CompileFilelistToNetlist(sources, single_fl, cli.elab_opts, cli.lower_opts,
                                          cli.vcs_compat, diags);
      if (!res.has_value()) {
        PrintDiagnostics(diags, sources, &res.error());
      }
      return res;
    };
    auto nl_a = compile_one(fl.files[0]);
    if (!nl_a.has_value()) {
      return 1;
    }
    auto nl_b = compile_one(fl.files[1]);
    if (!nl_b.has_value()) {
      return 1;
    }
    auto proof = svcc::equiv::ProveNetlistEquiv(*nl_a, *nl_b, cli.equiv_opts);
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
