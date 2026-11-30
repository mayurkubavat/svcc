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

namespace svcc::sc {

struct EmitSystemCOptions {
  bool include_systemc_header = true;
  bool emit_svcc_metadata = true;  ///< Embed deterministic port/state comments for read-back.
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

}  // namespace svcc::sc
