// =============================================================================
// svcc/sc/systemc.hpp — Bidirectional SystemVerilog <-> SystemC 3.0 RTL Bridge
// =============================================================================
// Consumes `sv::ir_rtl::Netlist` from `svlang/c++` (`find_package(svlang 0.6 CONFIG)`)
// to:
//   1. Emit IEEE 1666-2023 SystemC `SC_MODULE` RTL headers (`EmitSystemC`).
//   2. Parse generated / RTL `SC_MODULE` SystemC headers back into a canonical
//      `sv::ir_rtl::Netlist` (`ParseSystemCModule`) for formal equivalence
//      (`svcc::equiv::ProveNetlistEquiv`) and reverse SystemVerilog emission
//      (`EmitSystemVerilog`).
// =============================================================================

#pragma once

#include <string>
#include <string_view>

#include "sv/base/error.hpp"
#include "sv/ir_rtl/netlist.hpp"
#include "sv/syntax/ast.hpp"
#include "sv/syntax/source.hpp"

namespace svcc::sc {

struct EmitSystemCOptions {
  bool include_systemc_header = true;
  bool emit_svcc_metadata = true;  ///< Embed deterministic port/state comments for read-back.
  const sv::syntax::SourceManager* sources =
      nullptr;  ///< Optional SourceManager for SV file:line:col & macro call-site comments.
};

struct EmitUvmOptions {
  bool include_uvm_headers = true;
  bool emit_crave = true;  ///< Map `rand`/`randc` + `constraint` to Accellera CRAVE.
  bool emit_fc4sc = true;  ///< Map `covergroup`/`coverpoint`/`cross` to FC4SC.
  const sv::syntax::SourceManager* sources =
      nullptr;  ///< Optional SourceManager for SV file:line:col & macro call-site comments.
};

/// Emits a deterministic, compilable IEEE 1666-2023 SystemC `SC_MODULE` header
/// from a verified `sv::ir_rtl::Netlist`.
[[nodiscard]] sv::Result<std::string> EmitSystemC(const sv::ir_rtl::Netlist& nl,
                                                  const EmitSystemCOptions& options = {});

/// Parses a SystemC `SC_MODULE` RTL header (`sc_in`/`sc_out`, `sc_signal`,
/// `SC_METHOD` combinational + clocked assignments) into a canonical `sv::ir_rtl::Netlist`.
[[nodiscard]] sv::Result<sv::ir_rtl::Netlist> ParseSystemCModule(std::string_view sc_source);

/// Emits deterministic IEEE 1800-2023 SystemVerilog RTL from a verified `sv::ir_rtl::Netlist`.
[[nodiscard]] sv::Result<std::string> EmitSystemVerilog(const sv::ir_rtl::Netlist& nl);

/// Emits a deterministic UVM-SystemC + CRAVE + FC4SC C++ testbench header from a parsed
/// SystemVerilog `CompilationUnit` (classes, `rand`/`randc`, `constraint`, `covergroup`, RAL).
[[nodiscard]] sv::Result<std::string> EmitUvmTestbench(const sv::syntax::CompilationUnit& unit,
                                                       const EmitUvmOptions& options = {});

}  // namespace svcc::sc
