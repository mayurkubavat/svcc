#include "svcc/equiv/z3_equiv.hpp"

#include <z3.h>

#include <algorithm>
#include <cstdint>
#include <string>
#include <unordered_map>
#include <utility>
#include <vector>

#include "sv/base/format.hpp"

namespace svcc::equiv {

namespace {

using sv::Error;
using sv::ErrorCode;
using sv::Logic4;
using sv::Result;
using sv::ir_rtl::Netlist;
using sv::ir_rtl::NetOp;
using sv::ir_rtl::State;
using sv::ir_rtl::TopPort;
using sv::ir_rtl::ValueId;
using sv::ir_rtl::ValueKind;
using sv::ir_rtl::ValueNode;

// Pure-C Z3 RAII wrappers (-fno-exceptions, -fno-rtti safe).
struct Z3Env {
  Z3_config cfg = nullptr;
  Z3_context ctx = nullptr;
  Z3_solver solver = nullptr;

  explicit Z3Env(uint32_t timeout_ms) {
    cfg = Z3_mk_config();
    const std::string tmo = sv::Format("{}", timeout_ms);
    Z3_set_param_value(cfg, "timeout", tmo.c_str());
    ctx = Z3_mk_context(cfg);
    solver = Z3_mk_solver_for_logic(ctx, Z3_mk_string_symbol(ctx, "QF_ABV"));
    Z3_solver_inc_ref(ctx, solver);
  }
  ~Z3Env() {
    if (solver != nullptr) {
      Z3_solver_dec_ref(ctx, solver);
    }
    if (ctx != nullptr) {
      Z3_del_context(ctx);
    }
    if (cfg != nullptr) {
      Z3_del_config(cfg);
    }
  }
  Z3Env(const Z3Env&) = delete;
  Z3Env& operator=(const Z3Env&) = delete;
};

template <typename BitT>
Z3_ast CallMkBvNumeral(Z3_ast (*fn)(Z3_context, unsigned, BitT const*), Z3_context ctx,
                       const Logic4& v) {
  const uint32_t w = v.Width() == 0 ? 1u : v.Width();
  auto* arr = new BitT[w];
  for (uint32_t i = 0; i < w; ++i) {
    arr[i] = static_cast<BitT>(v.Bit(i) == sv::Bit4::kOne ? 1 : 0);
  }
  Z3_ast res = fn(ctx, w, arr);
  delete[] arr;
  return res;
}

Z3_ast MkBvConst(Z3_context ctx, const Logic4& v) {
  return CallMkBvNumeral(&Z3_mk_bv_numeral, ctx, v);
}

Z3_ast ResizeBv(Z3_context ctx, Z3_ast v, uint32_t target_w, bool is_signed) {
  const uint32_t w = Z3_get_bv_sort_size(ctx, Z3_get_sort(ctx, v));
  if (w == target_w) {
    return v;
  }
  if (target_w < w) {
    return Z3_mk_extract(ctx, target_w - 1u, 0u, v);
  }
  const uint32_t ext = target_w - w;
  return is_signed ? Z3_mk_sign_ext(ctx, ext, v) : Z3_mk_zero_ext(ctx, ext, v);
}

Z3_ast ToBoolAst(Z3_context ctx, Z3_ast v) {
  const uint32_t w = Z3_get_bv_sort_size(ctx, Z3_get_sort(ctx, v));
  Z3_ast zero = Z3_mk_unsigned_int64(ctx, 0u, Z3_mk_bv_sort(ctx, w));
  return Z3_mk_not(ctx, Z3_mk_eq(ctx, v, zero));
}

Z3_ast BoolToBv1(Z3_context ctx, Z3_ast b) {
  Z3_sort bv1 = Z3_mk_bv_sort(ctx, 1u);
  return Z3_mk_ite(ctx, b, Z3_mk_unsigned_int(ctx, 1u, bv1), Z3_mk_unsigned_int(ctx, 0u, bv1));
}

Z3_ast MkFreshBv(Z3_context ctx, const std::string& name, uint32_t w) {
  return Z3_mk_const(ctx, Z3_mk_string_symbol(ctx, name.c_str()),
                     Z3_mk_bv_sort(ctx, w == 0 ? 1u : w));
}

struct CycleFrame {
  std::vector<Z3_ast> values;
  std::vector<Z3_ast> next_states;
  std::vector<Z3_ast> next_mems;
};

CycleFrame EncodeNetlistCycle(Z3_context ctx, const Netlist& nl, uint32_t cycle,
                              const std::unordered_map<std::string, Z3_ast>& shared_inputs,
                              const std::unordered_map<size_t, Z3_ast>& any_consts,
                              const std::vector<Z3_ast>& cur_states,
                              const std::vector<Z3_ast>& cur_mems, std::string_view side_tag) {
  CycleFrame frame;
  frame.values.resize(nl.values.size(), nullptr);

  for (size_t vi = 0; vi < nl.values.size(); ++vi) {
    const ValueNode& n = nl.values[vi];
    const uint32_t w = n.width == 0 ? 1u : n.width;
    switch (n.kind) {
      case ValueKind::kConst:
        frame.values[vi] = ResizeBv(ctx, MkBvConst(ctx, n.const_val), w, n.is_signed);
        break;
      case ValueKind::kInput: {
        if (auto it = shared_inputs.find(n.name); it != shared_inputs.end()) {
          frame.values[vi] = ResizeBv(ctx, it->second, w, n.is_signed);
        } else {
          frame.values[vi] = MkFreshBv(ctx, sv::Format("{}_{}_c{}", side_tag, n.name, cycle), w);
        }
        break;
      }
      case ValueKind::kAnySeq:
        frame.values[vi] =
            MkFreshBv(ctx, sv::Format("{}_any{}_c{}", side_tag, vi, cycle), w);
        break;
      case ValueKind::kAnyConst:
        if (auto it = any_consts.find(vi); it != any_consts.end()) {
          frame.values[vi] = it->second;
        } else {
          frame.values[vi] = MkFreshBv(ctx, sv::Format("{}_anyconst{}", side_tag, vi), w);
        }
        break;
      case ValueKind::kState:
        frame.values[vi] = cur_states[n.state_id.Index()];
        break;
      case ValueKind::kMemRead: {
        const size_t mi = n.mem_id.Index();
        const uint32_t aw = nl.memories[mi].addr_width;
        Z3_ast addr = ResizeBv(ctx, frame.values[n.args[0].Index()], aw, false);
        frame.values[vi] = ResizeBv(ctx, Z3_mk_select(ctx, cur_mems[mi], addr), w, n.is_signed);
        break;
      }
      case ValueKind::kOp: {
        auto a = [&](size_t idx) -> Z3_ast { return frame.values[n.args[idx].Index()]; };
        auto align_bin = [&](Z3_ast& x, Z3_ast& y, bool is_s) {
          const uint32_t xw = Z3_get_bv_sort_size(ctx, Z3_get_sort(ctx, x));
          const uint32_t yw = Z3_get_bv_sort_size(ctx, Z3_get_sort(ctx, y));
          const uint32_t bw = std::max(xw, yw);
          x = ResizeBv(ctx, x, bw, is_s);
          y = ResizeBv(ctx, y, bw, is_s);
        };
        Z3_ast res = nullptr;
        switch (n.op) {
          case NetOp::kAdd: {
            Z3_ast x = ResizeBv(ctx, a(0), w, n.is_signed);
            Z3_ast y = ResizeBv(ctx, a(1), w, n.is_signed);
            res = Z3_mk_bvadd(ctx, x, y);
            break;
          }
          case NetOp::kSub: {
            Z3_ast x = ResizeBv(ctx, a(0), w, n.is_signed);
            Z3_ast y = ResizeBv(ctx, a(1), w, n.is_signed);
            res = Z3_mk_bvsub(ctx, x, y);
            break;
          }
          case NetOp::kMul: {
            Z3_ast x = ResizeBv(ctx, a(0), w, n.is_signed);
            Z3_ast y = ResizeBv(ctx, a(1), w, n.is_signed);
            res = Z3_mk_bvmul(ctx, x, y);
            break;
          }
          case NetOp::kUDiv:
          case NetOp::kSDiv: {
            Z3_ast x = ResizeBv(ctx, a(0), w, n.is_signed);
            Z3_ast y = ResizeBv(ctx, a(1), w, n.is_signed);
            Z3_ast zero = Z3_mk_unsigned_int64(ctx, 0u, Z3_mk_bv_sort(ctx, w));
            Z3_ast div = (n.op == NetOp::kSDiv) ? Z3_mk_bvsdiv(ctx, x, y) : Z3_mk_bvudiv(ctx, x, y);
            res = Z3_mk_ite(ctx, Z3_mk_eq(ctx, y, zero), zero, div);
            break;
          }
          case NetOp::kUMod:
          case NetOp::kSMod: {
            Z3_ast x = ResizeBv(ctx, a(0), w, n.is_signed);
            Z3_ast y = ResizeBv(ctx, a(1), w, n.is_signed);
            Z3_ast zero = Z3_mk_unsigned_int64(ctx, 0u, Z3_mk_bv_sort(ctx, w));
            Z3_ast rem = (n.op == NetOp::kSMod) ? Z3_mk_bvsrem(ctx, x, y) : Z3_mk_bvurem(ctx, x, y);
            res = Z3_mk_ite(ctx, Z3_mk_eq(ctx, y, zero), zero, rem);
            break;
          }
          case NetOp::kBitAnd:
            res = Z3_mk_bvand(ctx, ResizeBv(ctx, a(0), w, n.is_signed),
                              ResizeBv(ctx, a(1), w, n.is_signed));
            break;
          case NetOp::kBitOr:
            res = Z3_mk_bvor(ctx, ResizeBv(ctx, a(0), w, n.is_signed),
                             ResizeBv(ctx, a(1), w, n.is_signed));
            break;
          case NetOp::kBitXor:
            res = Z3_mk_bvxor(ctx, ResizeBv(ctx, a(0), w, n.is_signed),
                              ResizeBv(ctx, a(1), w, n.is_signed));
            break;
          case NetOp::kBitNot:
            res = Z3_mk_bvnot(ctx, ResizeBv(ctx, a(0), w, n.is_signed));
            break;
          case NetOp::kShl:
          case NetOp::kLShr:
          case NetOp::kAShr: {
            const bool is_ashr = (n.op == NetOp::kAShr);
            const bool x_signed = is_ashr ? true : (n.op == NetOp::kShl ? n.is_signed : false);
            Z3_ast x = ResizeBv(ctx, a(0), w, x_signed);
            Z3_ast sh_raw = a(1);
            const uint32_t bw = Z3_get_bv_sort_size(ctx, Z3_get_sort(ctx, sh_raw));
            auto apply_shift = [&](Z3_ast sh) -> Z3_ast {
              if (n.op == NetOp::kShl) {
                return Z3_mk_bvshl(ctx, x, sh);
              }
              if (n.op == NetOp::kLShr) {
                return Z3_mk_bvlshr(ctx, x, sh);
              }
              return Z3_mk_bvashr(ctx, x, sh);
            };
            if (bw > w) {
              Z3_ast max_sh = Z3_mk_unsigned_int64(ctx, static_cast<uint64_t>(w - 1u),
                                                   Z3_mk_bv_sort(ctx, bw));
              Z3_ast ovf = Z3_mk_bvugt(ctx, sh_raw, max_sh);
              Z3_ast sh_low = Z3_mk_extract(ctx, w - 1u, 0u, sh_raw);
              Z3_ast ovf_val =
                  is_ashr
                      ? Z3_mk_bvashr(ctx, x,
                                     Z3_mk_unsigned_int64(ctx, static_cast<uint64_t>(w - 1u),
                                                          Z3_mk_bv_sort(ctx, w)))
                      : Z3_mk_unsigned_int64(ctx, 0u, Z3_mk_bv_sort(ctx, w));
              res = Z3_mk_ite(ctx, ovf, ovf_val, apply_shift(sh_low));
            } else {
              res = apply_shift(ResizeBv(ctx, sh_raw, w, false));
            }
            break;
          }
          case NetOp::kEq:
          case NetOp::kCaseEq: {
            Z3_ast x = a(0);
            Z3_ast y = a(1);
            const bool both_signed =
                nl.values[n.args[0].Index()].is_signed && nl.values[n.args[1].Index()].is_signed;
            align_bin(x, y, both_signed);
            res = BoolToBv1(ctx, Z3_mk_eq(ctx, x, y));
            break;
          }
          case NetOp::kNeq:
          case NetOp::kCaseNeq: {
            Z3_ast x = a(0);
            Z3_ast y = a(1);
            const bool both_signed =
                nl.values[n.args[0].Index()].is_signed && nl.values[n.args[1].Index()].is_signed;
            align_bin(x, y, both_signed);
            res = BoolToBv1(ctx, Z3_mk_not(ctx, Z3_mk_eq(ctx, x, y)));
            break;
          }
          case NetOp::kULt: {
            Z3_ast x = a(0), y = a(1);
            align_bin(x, y, false);
            res = BoolToBv1(ctx, Z3_mk_bvult(ctx, x, y));
            break;
          }
          case NetOp::kULe: {
            Z3_ast x = a(0), y = a(1);
            align_bin(x, y, false);
            res = BoolToBv1(ctx, Z3_mk_bvule(ctx, x, y));
            break;
          }
          case NetOp::kUGt: {
            Z3_ast x = a(0), y = a(1);
            align_bin(x, y, false);
            res = BoolToBv1(ctx, Z3_mk_bvugt(ctx, x, y));
            break;
          }
          case NetOp::kUGe: {
            Z3_ast x = a(0), y = a(1);
            align_bin(x, y, false);
            res = BoolToBv1(ctx, Z3_mk_bvuge(ctx, x, y));
            break;
          }
          case NetOp::kSLt: {
            Z3_ast x = a(0), y = a(1);
            align_bin(x, y, true);
            res = BoolToBv1(ctx, Z3_mk_bvslt(ctx, x, y));
            break;
          }
          case NetOp::kSLe: {
            Z3_ast x = a(0), y = a(1);
            align_bin(x, y, true);
            res = BoolToBv1(ctx, Z3_mk_bvsle(ctx, x, y));
            break;
          }
          case NetOp::kSGt: {
            Z3_ast x = a(0), y = a(1);
            align_bin(x, y, true);
            res = BoolToBv1(ctx, Z3_mk_bvsgt(ctx, x, y));
            break;
          }
          case NetOp::kSGe: {
            Z3_ast x = a(0), y = a(1);
            align_bin(x, y, true);
            res = BoolToBv1(ctx, Z3_mk_bvsge(ctx, x, y));
            break;
          }
          case NetOp::kMux:
            res = Z3_mk_ite(ctx, ToBoolAst(ctx, a(0)), ResizeBv(ctx, a(1), w, n.is_signed),
                            ResizeBv(ctx, a(2), w, n.is_signed));
            break;
          case NetOp::kConcat: {
            res = a(0);
            for (size_t i = 1; i < n.args.size(); ++i) {
              res = Z3_mk_concat(ctx, res, a(i));
            }
            break;
          }
          case NetOp::kSlice: {
            Z3_ast src = a(0);
            const uint32_t sw = Z3_get_bv_sort_size(ctx, Z3_get_sort(ctx, src));
            if (n.slice_hi >= sw) {
              src = ResizeBv(ctx, src, n.slice_hi + 1u, false);
            }
            res = Z3_mk_extract(ctx, n.slice_hi, n.slice_lo, src);
            break;
          }
          case NetOp::kZeroExt:
            res = ResizeBv(ctx, a(0), w, false);
            break;
          case NetOp::kSignExt:
            res = ResizeBv(ctx, a(0), w, true);
            break;
          case NetOp::kRedOr:
            res = Z3_mk_bvredor(ctx, a(0));
            break;
          case NetOp::kRedAnd:
            res = Z3_mk_bvredand(ctx, a(0));
            break;
          case NetOp::kRedXor: {
            Z3_ast src = a(0);
            const uint32_t sw = Z3_get_bv_sort_size(ctx, Z3_get_sort(ctx, src));
            Z3_ast acc = Z3_mk_extract(ctx, 0u, 0u, src);
            for (uint32_t b = 1; b < sw; ++b) {
              acc = Z3_mk_bvxor(ctx, acc, Z3_mk_extract(ctx, b, b, src));
            }
            res = acc;
            break;
          }
          case NetOp::kLogNot:
            res = BoolToBv1(ctx, Z3_mk_not(ctx, ToBoolAst(ctx, a(0))));
            break;
          case NetOp::kLogAnd: {
            Z3_ast pair[2] = {ToBoolAst(ctx, a(0)), ToBoolAst(ctx, a(1))};
            res = BoolToBv1(ctx, Z3_mk_and(ctx, 2, pair));
            break;
          }
          case NetOp::kLogOr: {
            Z3_ast pair[2] = {ToBoolAst(ctx, a(0)), ToBoolAst(ctx, a(1))};
            res = BoolToBv1(ctx, Z3_mk_or(ctx, 2, pair));
            break;
          }
          case NetOp::kIsUnknown:
            res = Z3_mk_unsigned_int(ctx, 0u, Z3_mk_bv_sort(ctx, 1u));
            break;
        }
        frame.values[vi] = ResizeBv(ctx, res, w, n.is_signed);
        break;
      }
    }
  }

  frame.next_states.resize(nl.states.size(), nullptr);
  for (size_t si = 0; si < nl.states.size(); ++si) {
    const State& st = nl.states[si];
    Z3_ast nxt = ResizeBv(ctx, frame.values[st.next.Index()], st.width, st.is_signed);
    if (st.async_reset.has_value()) {
      Z3_ast rsig = ToBoolAst(ctx, frame.values[st.async_reset->signal.Index()]);
      if (!st.async_reset->active_high) {
        rsig = Z3_mk_not(ctx, rsig);
      }
      Z3_ast rval = ResizeBv(ctx, frame.values[st.async_reset->value.Index()], st.width,
                             st.is_signed);
      nxt = Z3_mk_ite(ctx, rsig, rval, nxt);
    }
    frame.next_states[si] = nxt;
  }

  frame.next_mems = cur_mems;
  for (size_t mi = 0; mi < nl.memories.size(); ++mi) {
    for (const auto& wp : nl.memories[mi].writes) {
      Z3_ast en = ToBoolAst(ctx, frame.values[wp.enable.Index()]);
      Z3_ast addr = ResizeBv(ctx, frame.values[wp.addr.Index()], nl.memories[mi].addr_width, false);
      Z3_ast data = ResizeBv(ctx, frame.values[wp.data.Index()], nl.memories[mi].data_width, false);
      Z3_ast stored = Z3_mk_store(ctx, frame.next_mems[mi], addr, data);
      frame.next_mems[mi] = Z3_mk_ite(ctx, en, stored, frame.next_mems[mi]);
    }
  }

  return frame;
}

std::string EvalAstString(Z3_context ctx, Z3_model model, Z3_ast ast) {
  Z3_ast evaluated = nullptr;
  if (Z3_model_eval(ctx, model, ast, true, &evaluated) && evaluated != nullptr) {
    const char* s = Z3_ast_to_string(ctx, evaluated);
    return s != nullptr ? std::string(s) : "0";
  }
  return "0";
}

}  // namespace

Result<EquivResult> ProveNetlistEquiv(const Netlist& lhs, const Netlist& rhs,
                                      const ProveEquivOptions& options) {
  SV_RETURN_IF_ERROR(lhs.VerifyTopology());
  SV_RETURN_IF_ERROR(rhs.VerifyTopology());

  // Match output ports by name and verify widths match.
  std::unordered_map<std::string, const TopPort*> rhs_outs;
  for (const TopPort& p : rhs.ports) {
    if (p.dir == sv::syntax::PortDir::kOutput) {
      rhs_outs[p.name] = &p;
    }
  }
  std::vector<std::pair<const TopPort*, const TopPort*>> matched_outs;
  for (const TopPort& lp : lhs.ports) {
    if (lp.dir != sv::syntax::PortDir::kOutput) {
      continue;
    }
    auto it = rhs_outs.find(lp.name);
    if (it == rhs_outs.end()) {
      return std::unexpected(Error::Make(
          ErrorCode::kElaboration,
          sv::Format("output port '{}' present in lhs '{}' missing from rhs '{}'", lp.name,
                     lhs.top_name, rhs.top_name)));
    }
    if (lp.width != it->second->width) {
      EquivResult res;
      res.status = EquivStatus::kCounterexampleSat;
      res.diverging_port = lp.name;
      res.summary = sv::Format("output port '{}' width mismatch: lhs={} bits vs rhs={} bits",
                               lp.name, lp.width, it->second->width);
      return res;
    }
    matched_outs.emplace_back(&lp, it->second);
  }

  const bool has_state =
      !lhs.states.empty() || !rhs.states.empty() || !lhs.memories.empty() || !rhs.memories.empty();
  const uint32_t depth = has_state ? std::max<uint32_t>(1u, options.bmc_depth) : 1u;

  Z3Env env(options.timeout_ms);
  Z3_context ctx = env.ctx;

  // Initial states (zero or explicit `init`).
  auto mk_init_states = [&](const Netlist& nl, std::string_view tag) {
    std::vector<Z3_ast> st;
    st.reserve(nl.states.size());
    for (size_t i = 0; i < nl.states.size(); ++i) {
      if (nl.states[i].init.has_value()) {
        st.push_back(ResizeBv(ctx, MkBvConst(ctx, *nl.states[i].init), nl.states[i].width,
                              nl.states[i].is_signed));
      } else {
        st.push_back(Z3_mk_unsigned_int64(ctx, 0u, Z3_mk_bv_sort(ctx, nl.states[i].width)));
      }
      (void)tag;
    }
    return st;
  };
  auto mk_init_mems = [&](const Netlist& nl) {
    std::vector<Z3_ast> mems;
    mems.reserve(nl.memories.size());
    for (const auto& m : nl.memories) {
      Z3_sort as = Z3_mk_bv_sort(ctx, m.addr_width);
      Z3_sort ds = Z3_mk_bv_sort(ctx, m.data_width);
      mems.push_back(Z3_mk_const_array(ctx, as, Z3_mk_unsigned_int64(ctx, 0u, ds)));
    }
    return mems;
  };

  auto mk_any_consts = [](Z3_context c, const Netlist& nl, std::string_view tag) {
    std::unordered_map<size_t, Z3_ast> ac;
    for (size_t vi = 0; vi < nl.values.size(); ++vi) {
      if (nl.values[vi].kind == ValueKind::kAnyConst) {
        const uint32_t w = nl.values[vi].width == 0 ? 1u : nl.values[vi].width;
        ac[vi] = MkFreshBv(c, sv::Format("{}_anyconst_{}", tag, vi), w);
      }
    }
    return ac;
  };

  std::vector<Z3_ast> lhs_st = mk_init_states(lhs, "lhs");
  std::vector<Z3_ast> rhs_st = mk_init_states(rhs, "rhs");
  std::vector<Z3_ast> lhs_mem = mk_init_mems(lhs);
  std::vector<Z3_ast> rhs_mem = mk_init_mems(rhs);
  const std::unordered_map<size_t, Z3_ast> lhs_any_consts = mk_any_consts(ctx, lhs, "lhs");
  const std::unordered_map<size_t, Z3_ast> rhs_any_consts = mk_any_consts(ctx, rhs, "rhs");

  std::vector<std::unordered_map<std::string, Z3_ast>> cycle_inputs(depth);
  std::vector<CycleFrame> lhs_frames;
  std::vector<CycleFrame> rhs_frames;
  std::vector<Z3_ast> miter_disjuncts;

  for (uint32_t k = 0; k < depth; ++k) {
    for (const TopPort& p : lhs.ports) {
      if (p.dir == sv::syntax::PortDir::kInput) {
        cycle_inputs[k][p.name] = MkFreshBv(ctx, sv::Format("in_{}_c{}", p.name, k), p.width);
      }
    }
    CycleFrame lf =
        EncodeNetlistCycle(ctx, lhs, k, cycle_inputs[k], lhs_any_consts, lhs_st, lhs_mem, "lhs");
    CycleFrame rf =
        EncodeNetlistCycle(ctx, rhs, k, cycle_inputs[k], rhs_any_consts, rhs_st, rhs_mem, "rhs");
    for (const auto& [lp, rp] : matched_outs) {
      Z3_ast lv = lf.values[lp->value.Index()];
      Z3_ast rv = rf.values[rp->value.Index()];
      miter_disjuncts.push_back(Z3_mk_not(ctx, Z3_mk_eq(ctx, lv, rv)));
    }
    lhs_st = lf.next_states;
    rhs_st = rf.next_states;
    lhs_mem = lf.next_mems;
    rhs_mem = rf.next_mems;
    lhs_frames.push_back(std::move(lf));
    rhs_frames.push_back(std::move(rf));
  }

  EquivResult res;
  res.cycles_checked = depth;

  if (!miter_disjuncts.empty()) {
    Z3_ast any_diff =
        Z3_mk_or(ctx, static_cast<unsigned>(miter_disjuncts.size()), miter_disjuncts.data());
    Z3_solver_assert(ctx, env.solver, any_diff);
    const Z3_lbool sat = Z3_solver_check(ctx, env.solver);
    if (sat == Z3_L_TRUE) {
      res.status = EquivStatus::kCounterexampleSat;
      Z3_model model = Z3_solver_get_model(ctx, env.solver);
      Z3_model_inc_ref(ctx, model);
      for (uint32_t k = 0; k < depth; ++k) {
        CounterexampleStep step;
        step.cycle = k;
        for (const TopPort& p : lhs.ports) {
          if (p.dir == sv::syntax::PortDir::kInput) {
            step.inputs.emplace_back(p.name, EvalAstString(ctx, model, cycle_inputs[k].at(p.name)));
          }
        }
        for (const auto& [lp, rp] : matched_outs) {
          const std::string lval =
              EvalAstString(ctx, model, lhs_frames[k].values[lp->value.Index()]);
          const std::string rval =
              EvalAstString(ctx, model, rhs_frames[k].values[rp->value.Index()]);
          step.lhs_outputs.emplace_back(lp->name, lval);
          step.rhs_outputs.emplace_back(rp->name, rval);
          if (lval != rval && res.diverging_port.empty()) {
            res.diverging_port = lp->name;
          }
        }
        res.witness.push_back(std::move(step));
      }
      Z3_model_dec_ref(ctx, model);
      res.summary = sv::Format("COUNTEREXAMPLE (SAT) on output '{}' within {} cycles",
                               res.diverging_port, depth);
      return res;
    }
    if (sat == Z3_L_UNDEF) {
      res.status = EquivStatus::kUnknown;
      res.summary = "Z3 solver returned unknown/timeout";
      return res;
    }
  }

  // Optional 1-step inductive equivalence proof when state sets align 1:1.
  bool inductive_ok = !has_state;
  if (has_state && options.check_induction && lhs.states.size() == rhs.states.size() &&
      lhs.memories.empty() && rhs.memories.empty()) {
    bool widths_match = true;
    for (size_t i = 0; i < lhs.states.size(); ++i) {
      if (lhs.states[i].width != rhs.states[i].width) {
        widths_match = false;
        break;
      }
    }
    if (widths_match) {
      Z3Env ind_env(options.timeout_ms);
      Z3_context ictx = ind_env.ctx;
      std::unordered_map<std::string, Z3_ast> ind_inputs;
      for (const TopPort& p : lhs.ports) {
        if (p.dir == sv::syntax::PortDir::kInput) {
          ind_inputs[p.name] = MkFreshBv(ictx, sv::Format("ind_in_{}", p.name), p.width);
        }
      }
      std::vector<Z3_ast> shared_st;
      shared_st.reserve(lhs.states.size());
      for (size_t i = 0; i < lhs.states.size(); ++i) {
        shared_st.push_back(MkFreshBv(ictx, sv::Format("ind_s{}", i), lhs.states[i].width));
      }
      const std::unordered_map<size_t, Z3_ast> ind_lhs_ac = mk_any_consts(ictx, lhs, "lhs");
      const std::unordered_map<size_t, Z3_ast> ind_rhs_ac = mk_any_consts(ictx, rhs, "rhs");
      CycleFrame lf =
          EncodeNetlistCycle(ictx, lhs, 0, ind_inputs, ind_lhs_ac, shared_st, {}, "lhs");
      CycleFrame rf =
          EncodeNetlistCycle(ictx, rhs, 0, ind_inputs, ind_rhs_ac, shared_st, {}, "rhs");
      std::vector<Z3_ast> diffs;
      for (const auto& [lp, rp] : matched_outs) {
        diffs.push_back(
            Z3_mk_not(ictx, Z3_mk_eq(ictx, lf.values[lp->value.Index()], rf.values[rp->value.Index()])));
      }
      for (size_t i = 0; i < lhs.states.size(); ++i) {
        diffs.push_back(Z3_mk_not(ictx, Z3_mk_eq(ictx, lf.next_states[i], rf.next_states[i])));
      }
      if (!diffs.empty()) {
        Z3_solver_assert(ictx, ind_env.solver,
                         Z3_mk_or(ictx, static_cast<unsigned>(diffs.size()), diffs.data()));
        inductive_ok = (Z3_solver_check(ictx, ind_env.solver) == Z3_L_FALSE);
      } else {
        inductive_ok = true;
      }
    }
  }

  res.status = EquivStatus::kEquivalentUnsat;
  res.proved_inductive = inductive_ok;
  res.summary = inductive_ok
                    ? sv::Format("EQUIVALENT (UNSAT, proved by 1-induction + {}-cycle BMC)", depth)
                    : sv::Format("EQUIVALENT (UNSAT, proved for {}-cycle BMC)", depth);
  return res;
}

}  // namespace svcc::equiv
