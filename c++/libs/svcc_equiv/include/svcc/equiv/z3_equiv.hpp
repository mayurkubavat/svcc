// =============================================================================
// svcc/equiv/z3_equiv.hpp — Pure-C Z3 (`z3.h`) Bit-Vector Equivalence Prover
// =============================================================================
// Uses the pure-C Z3 API (`z3.h`, zero C++ exceptions / RTTI) to formally prove
// bit-exact equivalence between two `sv::ir_rtl::Netlist` instances (combinational
// miter, bounded model checking up to `bmc_depth`, and 1-induction check).
// =============================================================================

#pragma once

#include <cstdint>
#include <string>
#include <vector>

#include "sv/base/error.hpp"
#include "sv/ir_rtl/netlist.hpp"

namespace svcc::equiv {

enum class EquivStatus : uint8_t {
  kEquivalentUnsat = 0,     ///< Miter is UNSAT: designs are bit-exact equivalent.
  kCounterexampleSat = 1,   ///< Miter is SAT: concrete diverging input trace found.
  kUnknown = 2,             ///< Solver returned unknown or timeout.
};

struct CounterexampleStep {
  uint32_t cycle = 0;
  std::vector<std::pair<std::string, std::string>> inputs;
  std::vector<std::pair<std::string, std::string>> lhs_outputs;
  std::vector<std::pair<std::string, std::string>> rhs_outputs;
};

struct EquivResult {
  EquivStatus status = EquivStatus::kUnknown;
  bool proved_inductive = false;
  uint32_t cycles_checked = 0;
  std::string diverging_port;
  std::string summary;
  std::vector<CounterexampleStep> witness;
};

struct ProveEquivOptions {
  uint32_t bmc_depth = 4;        ///< Cycles to unroll for sequential designs (1 for comb).
  bool check_induction = true;   ///< Also run a 1-step inductive miter when states match 1:1.
  uint32_t timeout_ms = 10000;   ///< Per-query Z3 solver timeout in milliseconds.
};

/// Formally proves bit-exact output equivalence of `lhs` and `rhs` over all
/// possible input valuations using Z3 `QF_BV`.
[[nodiscard]] sv::Result<EquivResult> ProveNetlistEquiv(const sv::ir_rtl::Netlist& lhs,
                                                        const sv::ir_rtl::Netlist& rhs,
                                                        const ProveEquivOptions& options = {});

}  // namespace svcc::equiv
