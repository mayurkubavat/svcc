#include "svcc/sc/systemc.hpp"

#include <algorithm>
#include <cctype>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <optional>
#include <string>
#include <string_view>
#include <unordered_map>
#include <utility>
#include <vector>

#include "sv/base/format.hpp"

namespace svcc::sc {

namespace {

using sv::Error;
using sv::ErrorCode;
using sv::Logic4;
using sv::Result;
using sv::ir_rtl::AsyncReset;
using sv::ir_rtl::ClockSpec;
using sv::ir_rtl::Edge;
using sv::ir_rtl::Netlist;
using sv::ir_rtl::NetOp;
using sv::ir_rtl::State;
using sv::ir_rtl::StateId;
using sv::ir_rtl::TopPort;
using sv::ir_rtl::ValueId;
using sv::ir_rtl::ValueKind;
using sv::ir_rtl::ValueNode;

std::string ScTypeFor(uint32_t width, bool is_signed) {
  const uint32_t w = width == 0 ? 1u : width;
  if (w == 1u && !is_signed) {
    return "bool";
  }
  if (w <= 64u) {
    return sv::Format("{}<{}>", is_signed ? "sc_int" : "sc_uint", w);
  }
  return sv::Format("{}<{}>", is_signed ? "sc_bigint" : "sc_biguint", w);
}

std::string SanitizeIdent(std::string_view s) {
  std::string out;
  out.reserve(s.size());
  for (char c : s) {
    if (std::isalnum(static_cast<unsigned char>(c)) != 0 || c == '_') {
      out.push_back(c);
    } else {
      out.push_back('_');
    }
  }
  if (out.empty() || std::isdigit(static_cast<unsigned char>(out[0])) != 0) {
    out.insert(out.begin(), '_');
  }
  return out;
}

std::string FormatSvSourceComment(const sv::syntax::SourceManager* sources, sv::SourceLoc loc) {
  if (sources == nullptr || !loc.IsKnown()) {
    return {};
  }
  const sv::SourceLoc call_loc = sources->ResolveCallSiteLoc(loc);
  const sv::syntax::SourceFile* call_file = sources->GetFile(call_loc.file);
  if (call_file == nullptr) {
    return {};
  }
  std::string out = sv::Format("  // svcc:src {}:{}:{}", call_file->path, call_loc.line,
                               call_loc.column > 0 ? call_loc.column : 1u);
  if (loc.HasExpansion()) {
    const sv::syntax::SourceFile* def_file = sources->GetFile(loc.file);
    const std::string_view def_path =
        (def_file != nullptr) ? std::string_view(def_file->path) : "<unknown>";
    out += sv::Format(" (macro {}:{}:{})", def_path, loc.line, loc.column > 0 ? loc.column : 1u);
  }
  return out;
}

std::string FormatConstHex(const Logic4& v) {
  if (v.Width() <= 64u) {
    if (auto u = v.ToU64(); u.has_value()) {
      char buf[32];
      std::snprintf(buf, sizeof(buf), "0x%llxULL", static_cast<unsigned long long>(*u));
      return std::string(buf);
    }
  }
  std::string bin = "0b";
  bin.reserve(2 + v.Width());
  for (uint32_t i = v.Width(); i > 0; --i) {
    bin.push_back(v.Bit(i - 1u) == sv::Bit4::kOne ? '1' : '0');
  }
  return sv::Format("\"{}\"", bin);
}

std::string EmitOpExprSc(const Netlist& nl, const ValueNode& n) {
  auto arg = [&](size_t i) -> std::string {
    return i < n.args.size() ? sv::Format("v{}", n.args[i].raw) : "0";
  };
  switch (n.op) {
    case NetOp::kAdd:
      return sv::Format("({} + {})", arg(0), arg(1));
    case NetOp::kSub:
      return sv::Format("({} - {})", arg(0), arg(1));
    case NetOp::kMul:
      return sv::Format("({} * {})", arg(0), arg(1));
    case NetOp::kUDiv:
    case NetOp::kSDiv:
      return sv::Format("({} != 0 ? ({} / {}) : 0)", arg(1), arg(0), arg(1));
    case NetOp::kUMod:
    case NetOp::kSMod:
      return sv::Format("({} != 0 ? ({} % {}) : 0)", arg(1), arg(0), arg(1));
    case NetOp::kBitAnd:
      return sv::Format("({} & {})", arg(0), arg(1));
    case NetOp::kBitOr:
      return sv::Format("({} | {})", arg(0), arg(1));
    case NetOp::kBitXor:
      return sv::Format("({} ^ {})", arg(0), arg(1));
    case NetOp::kBitNot:
      return sv::Format("(~{})", arg(0));
    case NetOp::kShl:
      return sv::Format("({} << {})", arg(0), arg(1));
    case NetOp::kLShr:
    case NetOp::kAShr:
      return sv::Format("({} >> {})", arg(0), arg(1));
    case NetOp::kEq:
    case NetOp::kCaseEq:
      return sv::Format("({} == {})", arg(0), arg(1));
    case NetOp::kNeq:
    case NetOp::kCaseNeq:
      return sv::Format("({} != {})", arg(0), arg(1));
    case NetOp::kULt:
    case NetOp::kSLt:
      return sv::Format("({} < {})", arg(0), arg(1));
    case NetOp::kULe:
    case NetOp::kSLe:
      return sv::Format("({} <= {})", arg(0), arg(1));
    case NetOp::kUGt:
    case NetOp::kSGt:
      return sv::Format("({} > {})", arg(0), arg(1));
    case NetOp::kUGe:
    case NetOp::kSGe:
      return sv::Format("({} >= {})", arg(0), arg(1));
    case NetOp::kMux:
      return sv::Format("({} ? {} : {})", arg(0), arg(1), arg(2));
    case NetOp::kSlice:
      return sv::Format("svcc_slice<{}, {}>({})", n.slice_hi, n.slice_lo, arg(0));
    case NetOp::kZeroExt:
      return sv::Format("svcc_zext<{}>({})", n.width, arg(0));
    case NetOp::kSignExt:
      return sv::Format("svcc_sext<{}>({})", n.width, arg(0));
    case NetOp::kConcat: {
      std::string out = "svcc_concat(";
      for (size_t i = 0; i < n.args.size(); ++i) {
        if (i > 0) {
          out += ", ";
        }
        out += arg(i);
      }
      out.push_back(')');
      return out;
    }
    case NetOp::kRedOr:
      return sv::Format("svcc_redor({})", arg(0));
    case NetOp::kRedAnd:
      return sv::Format("svcc_redand({})", arg(0));
    case NetOp::kRedXor:
      return sv::Format("svcc_redxor({})", arg(0));
    case NetOp::kLogNot:
      return sv::Format("(!{})", arg(0));
    case NetOp::kLogAnd:
      return sv::Format("({} && {})", arg(0), arg(1));
    case NetOp::kLogOr:
      return sv::Format("({} || {})", arg(0), arg(1));
    case NetOp::kIsUnknown:
      return sv::Format("svcc_isunknown({})", arg(0));
  }
  (void)nl;
  return "0";
}

// =============================================================================
// Lightweight SystemC `SC_MODULE` parser -> `sv::ir_rtl::Netlist`
// =============================================================================

std::string_view Trim(std::string_view s) {
  while (!s.empty() && std::isspace(static_cast<unsigned char>(s.front())) != 0) {
    s.remove_prefix(1);
  }
  while (!s.empty() && std::isspace(static_cast<unsigned char>(s.back())) != 0) {
    s.remove_suffix(1);
  }
  return s;
}

struct ParsedScType {
  uint32_t width = 1;
  bool is_signed = false;
};

std::optional<ParsedScType> ParseScType(std::string_view t) {
  t = Trim(t);
  if (t == "bool") {
    return ParsedScType{.width = 1u, .is_signed = false};
  }
  const auto parse_template = [&](std::string_view prefix,
                                  bool is_signed) -> std::optional<ParsedScType> {
    if (!t.starts_with(prefix)) {
      return std::nullopt;
    }
    const size_t lt = t.find('<');
    const size_t gt = t.find('>');
    if (lt == std::string_view::npos || gt == std::string_view::npos || gt <= lt + 1) {
      return std::nullopt;
    }
    const std::string num(Trim(t.substr(lt + 1, gt - lt - 1)));
    const uint32_t w = static_cast<uint32_t>(std::strtoul(num.c_str(), nullptr, 10));
    if (w == 0) {
      return std::nullopt;
    }
    return ParsedScType{.width = w, .is_signed = is_signed};
  };
  if (auto r = parse_template("sc_uint", false)) {
    return r;
  }
  if (auto r = parse_template("sc_biguint", false)) {
    return r;
  }
  if (auto r = parse_template("sc_bv", false)) {
    return r;
  }
  if (auto r = parse_template("sc_lv", false)) {
    return r;
  }
  if (auto r = parse_template("sc_int", true)) {
    return r;
  }
  if (auto r = parse_template("sc_bigint", true)) {
    return r;
  }
  return std::nullopt;
}

class ScParser {
 public:
  explicit ScParser(std::string_view src) : src_(src) {}

  Result<Netlist> Parse() {
    std::vector<std::string_view> lines;
    size_t pos = 0;
    while (pos < src_.size()) {
      const size_t nl = src_.find('\n', pos);
      if (nl == std::string_view::npos) {
        lines.push_back(src_.substr(pos));
        break;
      }
      lines.push_back(src_.substr(pos, nl - pos));
      pos = nl + 1;
    }

    enum class Section : uint8_t { kDecl, kComb, kSeq };
    Section sec = Section::kDecl;

    struct PortDeclSc {
      std::string name;
      sv::syntax::PortDir dir;
      uint32_t width;
      bool is_signed;
    };
    std::vector<PortDeclSc> ports;
    std::unordered_map<std::string, StateId> state_by_var;
    std::unordered_map<std::string, ValueId> val_by_var;
    std::unordered_map<std::string, ValueId> seq_val_by_var;
    std::unordered_map<std::string, ValueId> output_binding;
    std::optional<ClockSpec> default_clk;

    auto parse_const_ssa =
        [&](std::string_view stmt,
            std::unordered_map<std::string, ValueId>& env) -> Result<bool> {
      if (!stmt.starts_with("const ")) {
        return false;
      }
      const size_t eq = stmt.find('=');
      const size_t semi = stmt.rfind(';');
      if (eq == std::string_view::npos || semi == std::string_view::npos || semi <= eq) {
        return true;
      }
      const std::string_view lhs_part = Trim(stmt.substr(6, eq - 6));
      const size_t sp = lhs_part.rfind(' ');
      if (sp == std::string_view::npos) {
        return true;
      }
      const auto ty = ParseScType(lhs_part.substr(0, sp));
      const std::string var_name(Trim(lhs_part.substr(sp + 1)));
      const std::string_view rhs_str = Trim(stmt.substr(eq + 1, semi - eq - 1));
      if (!ty.has_value()) {
        return true;
      }
      SV_ASSIGN_OR_RETURN(ValueId vid, ParseSsaRhs(rhs_str, *ty, env));
      env[var_name] = vid;
      return true;
    };

    for (std::string_view raw_line : lines) {
      // Strip single-line comments.
      if (const size_t cpos = raw_line.find("//"); cpos != std::string_view::npos) {
        raw_line = raw_line.substr(0, cpos);
      }
      const std::string_view line = Trim(raw_line);
      if (line.empty()) {
        continue;
      }

      if (line.starts_with("SC_MODULE(")) {
        const size_t rp = line.find(')');
        if (rp != std::string_view::npos && rp > 10) {
          nl_.top_name = std::string(Trim(line.substr(10, rp - 10)));
        }
        continue;
      }
      if (line.find("void eval_comb()") != std::string_view::npos) {
        sec = Section::kComb;
        continue;
      }
      if (line.find("void eval_seq()") != std::string_view::npos) {
        sec = Section::kSeq;
        seq_val_by_var = val_by_var;
        continue;
      }
      if (line == "}" || line == "};") {
        sec = Section::kDecl;
        continue;
      }

      if (sec == Section::kDecl) {
        auto parse_channel = [&](std::string_view kind, sv::syntax::PortDir dir,
                                 bool is_state) -> bool {
          if (!line.starts_with(kind)) {
            return false;
          }
          const size_t lt = line.find('<');
          const size_t semi = line.find(';');
          if (lt == std::string_view::npos || semi == std::string_view::npos) {
            return false;
          }
          // Find matching '>' for outer template.
          int depth = 0;
          size_t gt = std::string_view::npos;
          for (size_t i = lt; i < semi; ++i) {
            if (line[i] == '<') {
              ++depth;
            } else if (line[i] == '>') {
              --depth;
              if (depth == 0) {
                gt = i;
                break;
              }
            }
          }
          if (gt == std::string_view::npos) {
            return false;
          }
          const auto ty = ParseScType(line.substr(lt + 1, gt - lt - 1));
          if (!ty.has_value()) {
            return false;
          }
          const std::string name(Trim(line.substr(gt + 1, semi - gt - 1)));
          if (name.empty()) {
            return false;
          }
          if (is_state) {
            const StateId sid = nl_.AddState(name, ty->width, ty->is_signed, true);
            state_by_var[name] = sid;
            val_by_var[name] = nl_.states[sid.Index()].value_id;
          } else {
            ports.push_back(PortDeclSc{
                .name = name,
                .dir = dir,
                .width = ty->width,
                .is_signed = ty->is_signed,
            });
            if (dir == sv::syntax::PortDir::kInput) {
              val_by_var[name] = nl_.AddInput(name, ty->width, ty->is_signed, true);
            }
          }
          return true;
        };

        if (parse_channel("sc_in<", sv::syntax::PortDir::kInput, false) ||
            parse_channel("sc_out<", sv::syntax::PortDir::kOutput, false) ||
            parse_channel("sc_signal<", sv::syntax::PortDir::kNone, true)) {
          continue;
        }
        // Parse `sensitive << clk.pos();` or `clk.neg();`.
        if (line.starts_with("sensitive <<")) {
          const size_t dot = line.find('.');
          if (dot != std::string_view::npos) {
            const std::string sig(Trim(line.substr(12, dot - 12)));
            if (auto it = val_by_var.find(sig);
                it != val_by_var.end() && !default_clk.has_value()) {
              const Edge edge =
                  (line.find(".neg()") != std::string_view::npos) ? Edge::kNegedge : Edge::kPosedge;
              default_clk = ClockSpec{.signal = nl_.ToBool(it->second), .edge = edge};
            }
          }
        }
        continue;
      }

      if (sec == Section::kComb) {
        // Output port write: `<port>.write(<var>);`
        if (const size_t wpos = line.find(".write("); wpos != std::string_view::npos) {
          const std::string pname(Trim(line.substr(0, wpos)));
          const size_t rp = line.find(')', wpos + 7);
          if (rp != std::string_view::npos) {
            const std::string rhs_var(Trim(line.substr(wpos + 7, rp - (wpos + 7))));
            if (auto vit = val_by_var.find(rhs_var); vit != val_by_var.end()) {
              output_binding[pname] = vit->second;
            }
          }
          continue;
        }
        // SSA value definition: `const <sc_type> v<id> = <rhs>;`
        SV_ASSIGN_OR_RETURN(bool parsed_ssa, parse_const_ssa(line, val_by_var));
        (void)parsed_ssa;
        continue;
      }

      if (sec == Section::kSeq) {
        // SSA value definition in `eval_seq()`: `const <sc_type> v<id> = <rhs>;`
        SV_ASSIGN_OR_RETURN(bool parsed_ssa, parse_const_ssa(line, seq_val_by_var));
        if (parsed_ssa) {
          continue;
        }
        // State next update: `if (<rst>) <svar>.write(<rval>); else <svar>.write(<nval>);`
        // or unconditional `<svar>.write(<nval>);`.
        if (line.starts_with("if (")) {
          const size_t rp = line.find(')');
          const size_t epos = line.find("else ");
          if (rp != std::string_view::npos && epos != std::string_view::npos) {
            std::string_view rst_cond = Trim(line.substr(4, rp - 4));
            bool active_high = true;
            if (!rst_cond.empty() && rst_cond[0] == '!') {
              active_high = false;
              rst_cond = Trim(rst_cond.substr(1));
            }
            const std::string_view then_part = Trim(line.substr(rp + 1, epos - (rp + 1)));
            const std::string_view else_part = Trim(line.substr(epos + 5));
            const auto parse_write =
                [](std::string_view s) -> std::optional<std::pair<std::string, std::string>> {
              const size_t wp = s.find(".write(");
              const size_t cl = s.find(')', wp == std::string_view::npos ? 0 : wp + 7);
              if (wp == std::string_view::npos || cl == std::string_view::npos) {
                return std::nullopt;
              }
              return std::make_pair(std::string(Trim(s.substr(0, wp))),
                                    std::string(Trim(s.substr(wp + 7, cl - (wp + 7)))));
            };
            const auto tw = parse_write(then_part);
            const auto ew = parse_write(else_part);
            if (tw.has_value() && ew.has_value()) {
              if (auto sit = state_by_var.find(tw->first); sit != state_by_var.end()) {
                State& st = nl_.states[sit->second.Index()];
                st.clock = default_clk;
                if (auto nit = seq_val_by_var.find(ew->second); nit != seq_val_by_var.end()) {
                  st.next = nl_.Resize(nit->second, st.width, st.is_signed);
                }
                if (auto rsig = seq_val_by_var.find(std::string(rst_cond));
                    rsig != seq_val_by_var.end()) {
                  if (auto rval = seq_val_by_var.find(tw->second); rval != seq_val_by_var.end()) {
                    st.async_reset = AsyncReset{
                        .signal = nl_.ToBool(rsig->second),
                        .active_high = active_high,
                        .value = nl_.Resize(rval->second, st.width, st.is_signed),
                    };
                  }
                }
              }
            }
          }
        } else if (const size_t wpos = line.find(".write("); wpos != std::string_view::npos) {
          const std::string svar(Trim(line.substr(0, wpos)));
          const size_t rp = line.find(')', wpos + 7);
          if (rp != std::string_view::npos) {
            const std::string nvar(Trim(line.substr(wpos + 7, rp - (wpos + 7))));
            if (auto sit = state_by_var.find(svar); sit != state_by_var.end()) {
              if (auto nit = seq_val_by_var.find(nvar); nit != seq_val_by_var.end()) {
                State& st = nl_.states[sit->second.Index()];
                st.clock = default_clk;
                st.next = nl_.Resize(nit->second, st.width, st.is_signed);
              }
            }
          }
        }
      }
    }

    if (nl_.top_name.empty()) {
      return std::unexpected(Error::Make(ErrorCode::kElaboration,
                                         "no SC_MODULE(...) declaration found in SystemC source"));
    }

    for (const PortDeclSc& p : ports) {
      ValueId vid = ValueId::Invalid();
      if (p.dir == sv::syntax::PortDir::kInput) {
        vid = val_by_var.at(p.name);
      } else if (auto oit = output_binding.find(p.name); oit != output_binding.end()) {
        vid = nl_.Resize(oit->second, p.width, p.is_signed);
      } else {
        vid = nl_.AddConstU64(p.width, 0, p.is_signed);
      }
      nl_.ports.push_back(TopPort{
          .name = p.name,
          .dir = p.dir,
          .width = p.width,
          .is_signed = p.is_signed,
          .four_state = true,
          .value = vid,
      });
    }

    SV_RETURN_IF_ERROR(nl_.VerifyTopology());
    return std::move(nl_);
  }

 private:
  Result<ValueId> ParseSsaRhs(std::string_view rhs, const ParsedScType& ty,
                              const std::unordered_map<std::string, ValueId>& env) {
    rhs = Trim(rhs);
    // Port or state read: `<name>.read()`
    if (rhs.ends_with(".read()")) {
      const std::string sym(Trim(rhs.substr(0, rhs.size() - 7)));
      if (auto it = env.find(sym); it != env.end()) {
        return it->second;
      }
      return std::unexpected(
          Error::Make(ErrorCode::kElaboration, sv::Format("unknown SystemC symbol '{}'", sym)));
    }
    // Literal: `0x...ULL` or `"0b..."`
    if (rhs.starts_with("0x")) {
      const uint64_t u = std::strtoull(std::string(rhs).c_str(), nullptr, 16);
      return nl_.AddConstU64(ty.width, u, ty.is_signed);
    }
    if (rhs.size() >= 4 && rhs.starts_with("\"0b") && rhs.ends_with("\"")) {
      const std::string_view bits = rhs.substr(3, rhs.size() - 4);
      Logic4 val = Logic4::Zero(ty.width, ty.is_signed);
      for (size_t i = 0; i < bits.size() && i < ty.width; ++i) {
        const char ch = bits[bits.size() - 1 - i];
        val.SetBit(static_cast<uint32_t>(i), ch == '1' ? sv::Bit4::kOne : sv::Bit4::kZero);
      }
      return nl_.AddConst(std::move(val));
    }
    // Helper calls: `svcc_slice<hi, lo>(v)` / `svcc_zext<w>(v)` / `svcc_sext<w>(v)` /
    // `svcc_concat(...)` / `svcc_redor/and/xor(v)` / `svcc_isunknown(v)`.
    if (rhs.starts_with("svcc_slice<")) {
      const size_t comma = rhs.find(',');
      const size_t gt = rhs.find('>');
      const size_t lp = rhs.find('(', gt);
      const size_t rp = rhs.rfind(')');
      if (comma != std::string_view::npos && gt != std::string_view::npos &&
          lp != std::string_view::npos && rp != std::string_view::npos) {
        const uint32_t hi = static_cast<uint32_t>(
            std::strtoul(std::string(rhs.substr(11, comma - 11)).c_str(), nullptr, 10));
        const uint32_t lo = static_cast<uint32_t>(
            std::strtoul(std::string(rhs.substr(comma + 1, gt - comma - 1)).c_str(), nullptr, 10));
        const std::string arg(Trim(rhs.substr(lp + 1, rp - lp - 1)));
        if (auto it = env.find(arg); it != env.end()) {
          return nl_.AddSlice(it->second, hi, lo);
        }
      }
    }
    if (rhs.starts_with("svcc_zext<") || rhs.starts_with("svcc_sext<")) {
      const bool is_s = rhs.starts_with("svcc_sext<");
      const size_t lp = rhs.find('(');
      const size_t rp = rhs.rfind(')');
      if (lp != std::string_view::npos && rp != std::string_view::npos) {
        const std::string arg(Trim(rhs.substr(lp + 1, rp - lp - 1)));
        if (auto it = env.find(arg); it != env.end()) {
          return nl_.AddOp(is_s ? NetOp::kSignExt : NetOp::kZeroExt, ty.width, ty.is_signed,
                           {it->second});
        }
      }
    }
    if (rhs.starts_with("svcc_concat(") && rhs.ends_with(")")) {
      const std::string_view inside = rhs.substr(12, rhs.size() - 13);
      std::vector<ValueId> parts;
      size_t p = 0;
      while (p < inside.size()) {
        const size_t c = inside.find(',', p);
        const std::string_view tok =
            Trim(c == std::string_view::npos ? inside.substr(p) : inside.substr(p, c - p));
        if (auto it = env.find(std::string(tok)); it != env.end()) {
          parts.push_back(it->second);
        }
        if (c == std::string_view::npos) {
          break;
        }
        p = c + 1;
      }
      return nl_.AddConcat(std::move(parts));
    }
    for (const auto& [fn, op] : std::vector<std::pair<std::string_view, NetOp>>{
             {"svcc_redor(", NetOp::kRedOr},
             {"svcc_redand(", NetOp::kRedAnd},
             {"svcc_redxor(", NetOp::kRedXor},
             {"svcc_isunknown(", NetOp::kIsUnknown},
         }) {
      if (rhs.starts_with(fn) && rhs.ends_with(")")) {
        const std::string arg(Trim(rhs.substr(fn.size(), rhs.size() - fn.size() - 1)));
        if (auto it = env.find(arg); it != env.end()) {
          return nl_.AddOp(op, 1u, false, {it->second});
        }
      }
    }
    // Strip outer parens for unary/binary/ternary ops.
    if (rhs.size() >= 2 && rhs.front() == '(' && rhs.back() == ')') {
      rhs = Trim(rhs.substr(1, rhs.size() - 2));
    }
    // Guarded div/mod: `v1 != 0 ? (v0 / v1) : 0`
    if (const size_t qm = rhs.find(" != 0 ? ("); qm != std::string_view::npos) {
      const size_t cp = rhs.find(')', qm + 9);
      if (cp != std::string_view::npos) {
        const std::string_view inner = Trim(rhs.substr(qm + 9, cp - (qm + 9)));
        const size_t divp = inner.find(" / ");
        const size_t modp = inner.find(" % ");
        const size_t op_pos = (divp != std::string_view::npos) ? divp : modp;
        if (op_pos != std::string_view::npos) {
          const std::string lhs_v(Trim(inner.substr(0, op_pos)));
          const std::string rhs_v(Trim(inner.substr(op_pos + 3)));
          if (env.contains(lhs_v) && env.contains(rhs_v)) {
            const NetOp op = (divp != std::string_view::npos)
                                 ? (ty.is_signed ? NetOp::kSDiv : NetOp::kUDiv)
                                 : (ty.is_signed ? NetOp::kSMod : NetOp::kUMod);
            return nl_.AddOp(op, ty.width, ty.is_signed, {env.at(lhs_v), env.at(rhs_v)});
          }
        }
      }
    }
    // Ternary mux: `c ? t : f`
    if (const size_t q = rhs.find(" ? "); q != std::string_view::npos) {
      const size_t col = rhs.find(" : ", q + 3);
      if (col != std::string_view::npos) {
        const std::string c(Trim(rhs.substr(0, q)));
        const std::string t(Trim(rhs.substr(q + 3, col - (q + 3))));
        const std::string f(Trim(rhs.substr(col + 3)));
        if (env.contains(c) && env.contains(t) && env.contains(f)) {
          return nl_.AddMux(env.at(c), env.at(t), env.at(f));
        }
      }
    }
    // Unary `~v` / `!v`
    if (rhs.starts_with("~")) {
      const std::string a(Trim(rhs.substr(1)));
      if (env.contains(a)) {
        return nl_.AddOp(NetOp::kBitNot, ty.width, ty.is_signed, {env.at(a)});
      }
    }
    if (rhs.starts_with("!")) {
      const std::string a(Trim(rhs.substr(1)));
      if (env.contains(a)) {
        return nl_.AddOp(NetOp::kLogNot, 1u, false, {env.at(a)});
      }
    }
    // Binary ops
    static constexpr std::pair<std::string_view, NetOp> kBinOps[] = {
        {" == ", NetOp::kEq},     {" != ", NetOp::kNeq},   {" <= ", NetOp::kULe},
        {" >= ", NetOp::kUGe},    {" << ", NetOp::kShl},   {" >> ", NetOp::kLShr},
        {" && ", NetOp::kLogAnd}, {" || ", NetOp::kLogOr}, {" + ", NetOp::kAdd},
        {" - ", NetOp::kSub},     {" * ", NetOp::kMul},    {" & ", NetOp::kBitAnd},
        {" | ", NetOp::kBitOr},   {" ^ ", NetOp::kBitXor}, {" < ", NetOp::kULt},
        {" > ", NetOp::kUGt},
    };
    for (const auto& [tok, base_op] : kBinOps) {
      if (const size_t p = rhs.find(tok); p != std::string_view::npos) {
        const std::string a(Trim(rhs.substr(0, p)));
        const std::string b(Trim(rhs.substr(p + tok.size())));
        if (env.contains(a) && env.contains(b)) {
          const ValueId la = env.at(a);
          const ValueId rb = env.at(b);
          const bool operands_signed =
              nl_.values[la.Index()].is_signed && nl_.values[rb.Index()].is_signed;
          NetOp op = base_op;
          if (operands_signed) {
            if (op == NetOp::kULt)
              op = NetOp::kSLt;
            else if (op == NetOp::kULe)
              op = NetOp::kSLe;
            else if (op == NetOp::kUGt)
              op = NetOp::kSGt;
            else if (op == NetOp::kUGe)
              op = NetOp::kSGe;
            else if (op == NetOp::kLShr)
              op = NetOp::kAShr;
          }
          return nl_.AddOp(op, ty.width, ty.is_signed, {la, rb});
        }
      }
    }
    if (auto it = env.find(std::string(rhs)); it != env.end()) {
      return it->second;
    }
    return nl_.AddConstU64(ty.width, 0, ty.is_signed);
  }

  std::string_view src_;
  Netlist nl_;
};

}  // namespace

Result<std::string> EmitSystemC(const Netlist& nl, const EmitSystemCOptions& options) {
  SV_RETURN_IF_ERROR(nl.VerifyTopology());

  std::string out;
  out.reserve(2048 + nl.values.size() * 64);
  out += "// Generated by svcc/c++ over svlang::ir_rtl\n";
  out += "#pragma once\n";
  if (options.include_systemc_header) {
    out += "#include <systemc>\n";
    out += "using namespace sc_core;\n";
    out += "using namespace sc_dt;\n\n";
  }

  // Inline bit-exact helper templates (compilable under SystemC 3.0.3 / C++17+).
  out += "template <unsigned HI, unsigned LO, typename T>\n";
  out += "static inline sc_uint<HI - LO + 1> svcc_slice(const T& v) {\n";
  out += "  return v.range(HI, LO);\n";
  out += "}\n";
  out += "template <unsigned W, typename T>\n";
  out += "static inline sc_uint<W> svcc_zext(const T& v) { return static_cast<sc_uint<W>>(v); }\n";
  out += "template <unsigned W, typename T>\n";
  out += "static inline sc_int<W> svcc_sext(const T& v) { return static_cast<sc_int<W>>(v); }\n";
  out +=
      "template <typename T> static inline bool svcc_redor(const T& v) { return v.or_reduce(); }\n";
  out +=
      "template <typename T> static inline bool svcc_redand(const T& v) { return v.and_reduce(); "
      "}\n";
  out +=
      "template <typename T> static inline bool svcc_redxor(const T& v) { return v.xor_reduce(); "
      "}\n";
  out += "template <typename T> static inline bool svcc_isunknown(const T&) { return false; }\n";
  bool uses_concat = false;
  for (const ValueNode& n : nl.values) {
    if (n.kind == ValueKind::kOp && n.op == NetOp::kConcat) {
      uses_concat = true;
      break;
    }
  }
  if (uses_concat) {
    out += "template <typename T> struct svcc_width;\n";
    out += "template <> struct svcc_width<bool> { static constexpr unsigned value = 1; };\n";
    out +=
        "template <int W> struct svcc_width<sc_uint<W>> { static constexpr unsigned value = "
        "static_cast<unsigned>(W); };\n";
    out +=
        "template <int W> struct svcc_width<sc_int<W>> { static constexpr unsigned value = "
        "static_cast<unsigned>(W); };\n";
    out +=
        "template <int W> struct svcc_width<sc_biguint<W>> { static constexpr unsigned value = "
        "static_cast<unsigned>(W); };\n";
    out +=
        "template <int W> struct svcc_width<sc_bigint<W>> { static constexpr unsigned value = "
        "static_cast<unsigned>(W); };\n";
    out +=
        "template <unsigned W, bool Small = (W <= 64)> struct svcc_uvec { using type = "
        "sc_uint<static_cast<int>(W)>; };\n";
    out +=
        "template <unsigned W> struct svcc_uvec<W, false> { using type = "
        "sc_biguint<static_cast<int>(W)>; };\n";
    out +=
        "template <typename A>\n"
        "static inline typename svcc_uvec<svcc_width<A>::value>::type svcc_concat(const A& a) {\n"
        "  return static_cast<typename svcc_uvec<svcc_width<A>::value>::type>(a);\n"
        "}\n";
    out +=
        "template <typename A, typename B>\n"
        "static inline typename svcc_uvec<svcc_width<A>::value + svcc_width<B>::value>::type\n"
        "svcc_concat(const A& a, const B& b) {\n"
        "  constexpr unsigned wa = svcc_width<A>::value;\n"
        "  constexpr unsigned wb = svcc_width<B>::value;\n"
        "  typename svcc_uvec<wa + wb>::type res = 0;\n"
        "  res.range(static_cast<int>(wa + wb - 1), static_cast<int>(wb)) =\n"
        "      static_cast<typename svcc_uvec<wa>::type>(a);\n"
        "  res.range(static_cast<int>(wb - 1), 0) = static_cast<typename svcc_uvec<wb>::type>(b);\n"
        "  return res;\n"
        "}\n";
    out +=
        "template <typename A, typename B, typename... Rest>\n"
        "static inline typename svcc_uvec<(svcc_width<A>::value + svcc_width<B>::value +\n"
        "                                  (svcc_width<Rest>::value + ...))>::type\n"
        "svcc_concat(const A& a, const B& b, const Rest&... rest) {\n"
        "  return svcc_concat(a, svcc_concat(b, rest...));\n"
        "}\n";
  }
  out.push_back('\n');

  const sv::syntax::SourceManager* src_mgr = options.emit_svcc_metadata ? options.sources : nullptr;
  const std::string mod_name = SanitizeIdent(nl.top_name);
  out += "SC_MODULE(" + mod_name + ") {\n";

  // Ports.
  for (const TopPort& p : nl.ports) {
    const std::string_view ch = (p.dir == sv::syntax::PortDir::kInput) ? "sc_in" : "sc_out";
    out += sv::Format("  {}<{}> {};{}\n", ch, ScTypeFor(p.width, p.is_signed), p.name,
                      FormatSvSourceComment(src_mgr, p.loc));
  }
  // States.
  std::vector<std::string> state_vars;
  state_vars.reserve(nl.states.size());
  for (size_t si = 0; si < nl.states.size(); ++si) {
    const State& st = nl.states[si];
    const std::string sv_name = sv::Format("s{}_{}", si, SanitizeIdent(st.name));
    state_vars.push_back(sv_name);
    out += sv::Format("  sc_signal<{}> {};{}\n", ScTypeFor(st.width, st.is_signed), sv_name,
                      FormatSvSourceComment(src_mgr, st.loc));
  }
  out.push_back('\n');

  auto compute_coi = [&](const std::vector<ValueId>& roots) {
    std::vector<bool> needed(nl.values.size(), false);
    std::vector<size_t> work;
    auto mark = [&](ValueId vid) {
      if (vid.IsValid() && vid.Index() < nl.values.size() && !needed[vid.Index()]) {
        needed[vid.Index()] = true;
        work.push_back(vid.Index());
      }
    };
    for (ValueId r : roots) {
      mark(r);
    }
    while (!work.empty()) {
      const size_t idx = work.back();
      work.pop_back();
      for (ValueId arg : nl.values[idx].args) {
        mark(arg);
      }
    }
    return needed;
  };

  auto emit_value_node = [&](size_t vi) {
    const ValueNode& n = nl.values[vi];
    const std::string ty = ScTypeFor(n.width, n.is_signed);
    const std::string src_comment = FormatSvSourceComment(src_mgr, n.loc);
    switch (n.kind) {
      case ValueKind::kConst:
        out += sv::Format("    const {} v{} = {};{}\n", ty, vi, FormatConstHex(n.const_val),
                          src_comment);
        break;
      case ValueKind::kInput:
        out += sv::Format("    const {} v{} = {}.read();{}\n", ty, vi, n.name, src_comment);
        break;
      case ValueKind::kState:
        out += sv::Format("    const {} v{} = {}.read();{}\n", ty, vi,
                          state_vars[n.state_id.Index()], src_comment);
        break;
      case ValueKind::kOp:
        out += sv::Format("    const {} v{} = {};{}\n", ty, vi, EmitOpExprSc(nl, n), src_comment);
        break;
      case ValueKind::kMemRead:
      case ValueKind::kAnySeq:
      case ValueKind::kAnyConst:
        out += sv::Format("    const {} v{} = 0x0ULL;{}\n", ty, vi, src_comment);
        break;
    }
  };

  // Combinational evaluation method (output cone of influence).
  std::vector<ValueId> comb_roots;
  for (const TopPort& p : nl.ports) {
    if (p.dir == sv::syntax::PortDir::kOutput) {
      comb_roots.push_back(p.value);
    }
  }
  const std::vector<bool> comb_needed = compute_coi(comb_roots);
  out += "  void eval_comb() {\n";
  for (size_t vi = 0; vi < nl.values.size(); ++vi) {
    if (comb_needed[vi]) {
      emit_value_node(vi);
    }
  }
  for (const TopPort& p : nl.ports) {
    if (p.dir == sv::syntax::PortDir::kOutput) {
      const sv::SourceLoc out_loc =
          p.loc.IsKnown() ? p.loc
                          : (p.value.Index() < nl.values.size() ? nl.values[p.value.Index()].loc
                                                                : sv::SourceLoc::Unknown());
      out += sv::Format("    {}.write(v{});{}\n", p.name, p.value.raw,
                        FormatSvSourceComment(src_mgr, out_loc));
    }
  }
  out += "  }\n\n";

  // Clocked sequential update method (self-contained sequential cone of influence).
  if (!nl.states.empty()) {
    std::vector<ValueId> seq_roots;
    seq_roots.reserve(nl.states.size() * 3u);
    for (const State& st : nl.states) {
      seq_roots.push_back(st.next);
      if (st.async_reset.has_value()) {
        seq_roots.push_back(st.async_reset->signal);
        seq_roots.push_back(st.async_reset->value);
      }
    }
    const std::vector<bool> seq_needed = compute_coi(seq_roots);
    out += "  void eval_seq() {\n";
    for (size_t vi = 0; vi < nl.values.size(); ++vi) {
      if (seq_needed[vi]) {
        emit_value_node(vi);
      }
    }
    for (size_t si = 0; si < nl.states.size(); ++si) {
      const State& st = nl.states[si];
      const sv::SourceLoc st_loc =
          st.loc.IsKnown() ? st.loc
                           : (st.next.Index() < nl.values.size() ? nl.values[st.next.Index()].loc
                                                                 : sv::SourceLoc::Unknown());
      const std::string src_comment = FormatSvSourceComment(src_mgr, st_loc);
      if (st.async_reset.has_value()) {
        out += sv::Format("    if ({}v{}) {}.write(v{}); else {}.write(v{});{}\n",
                          st.async_reset->active_high ? "" : "!", st.async_reset->signal.raw,
                          state_vars[si], st.async_reset->value.raw, state_vars[si], st.next.raw,
                          src_comment);
      } else {
        out += sv::Format("    {}.write(v{});{}\n", state_vars[si], st.next.raw, src_comment);
      }
    }
    out += "  }\n\n";
  }

  // Constructor.
  out += "  SC_CTOR(" + mod_name + ") {\n";
  out += "    SC_METHOD(eval_comb);\n";
  for (const TopPort& p : nl.ports) {
    if (p.dir == sv::syntax::PortDir::kInput) {
      out += sv::Format("    sensitive << {};\n", p.name);
    }
  }
  for (const std::string& sv_name : state_vars) {
    out += sv::Format("    sensitive << {};\n", sv_name);
  }
  if (!nl.states.empty()) {
    out += "    SC_METHOD(eval_seq);\n";
    out += "    dont_initialize();\n";
    auto resolve_sig_name = [&](ValueId vid) -> std::string {
      for (int hop = 0; hop < 8 && vid.IsValid() && vid.Index() < nl.values.size(); ++hop) {
        const ValueNode& vn = nl.values[vid.Index()];
        if (vn.kind == ValueKind::kInput && !vn.name.empty()) {
          return vn.name;
        }
        if (vn.kind == ValueKind::kState && vn.state_id.Index() < state_vars.size()) {
          return state_vars[vn.state_id.Index()];
        }
        if (vn.kind == ValueKind::kOp && !vn.args.empty() &&
            (vn.op == NetOp::kRedOr || vn.op == NetOp::kSlice || vn.op == NetOp::kZeroExt)) {
          vid = vn.args[0];
          continue;
        }
        break;
      }
      return {};
    };
    std::vector<std::string> seq_edges;
    auto add_edge = [&](ValueId sig_vid, bool is_neg) {
      const std::string sig = resolve_sig_name(sig_vid);
      if (sig.empty()) {
        return;
      }
      const std::string expr = sv::Format("{}.{}()", sig, is_neg ? "neg" : "pos");
      if (std::find(seq_edges.begin(), seq_edges.end(), expr) == seq_edges.end()) {
        seq_edges.push_back(expr);
      }
    };
    // Emit all distinct clock edges first, then all distinct async-reset edges.
    for (const State& st : nl.states) {
      if (st.clock.has_value()) {
        add_edge(st.clock->signal, st.clock->edge == Edge::kNegedge);
      }
    }
    for (const State& st : nl.states) {
      if (st.async_reset.has_value()) {
        add_edge(st.async_reset->signal, !st.async_reset->active_high);
      }
    }
    for (const std::string& edge_expr : seq_edges) {
      out += sv::Format("    sensitive << {};\n", edge_expr);
    }
  }
  out += "  }\n";
  out += "};\n";
  return out;
}

Result<Netlist> ParseSystemCModule(std::string_view sc_source) {
  ScParser parser(sc_source);
  return parser.Parse();
}

Result<std::string> EmitSystemVerilog(const Netlist& nl) {
  SV_RETURN_IF_ERROR(nl.VerifyTopology());

  std::string out;
  out.reserve(2048 + nl.values.size() * 48);
  out += "// Generated by svcc/c++ over svlang::ir_rtl\n";
  out += sv::Format("module {} (\n", SanitizeIdent(nl.top_name));
  for (size_t i = 0; i < nl.ports.size(); ++i) {
    const TopPort& p = nl.ports[i];
    const std::string_view dir = (p.dir == sv::syntax::PortDir::kInput) ? "input " : "output";
    const std::string_view sgn = p.is_signed ? " signed" : "";
    const std::string rng = (p.width > 1u) ? sv::Format(" [{}:0]", p.width - 1u) : "";
    out += sv::Format("  {} logic{}{} {}{}\n", dir, sgn, rng, p.name,
                      (i + 1 < nl.ports.size()) ? "," : "");
  }
  out += ");\n";

  for (size_t vi = 0; vi < nl.values.size(); ++vi) {
    const ValueNode& n = nl.values[vi];
    const std::string_view sgn = n.is_signed ? " signed" : "";
    const std::string rng = (n.width > 1u) ? sv::Format(" [{}:0]", n.width - 1u) : "";
    out += sv::Format("  logic{}{} v{};\n", sgn, rng, vi);
  }
  for (size_t vi = 0; vi < nl.values.size(); ++vi) {
    const ValueNode& n = nl.values[vi];
    if (n.kind == ValueKind::kConst) {
      out += sv::Format("  assign v{} = {};\n", vi, n.const_val.FormatCompactSv());
    } else if (n.kind == ValueKind::kInput) {
      out += sv::Format("  assign v{} = {};\n", vi, n.name);
    } else if (n.kind == ValueKind::kOp) {
      auto arg = [&](size_t i) -> std::string {
        return i < n.args.size() ? sv::Format("v{}", n.args[i].raw) : "1'b0";
      };
      std::string expr = "1'b0";
      switch (n.op) {
        case NetOp::kAdd:
          expr = sv::Format("{} + {}", arg(0), arg(1));
          break;
        case NetOp::kSub:
          expr = sv::Format("{} - {}", arg(0), arg(1));
          break;
        case NetOp::kMul:
          expr = sv::Format("{} * {}", arg(0), arg(1));
          break;
        case NetOp::kUDiv:
        case NetOp::kSDiv:
          expr = sv::Format("{} / {}", arg(0), arg(1));
          break;
        case NetOp::kUMod:
        case NetOp::kSMod:
          expr = sv::Format("{} % {}", arg(0), arg(1));
          break;
        case NetOp::kBitAnd:
          expr = sv::Format("{} & {}", arg(0), arg(1));
          break;
        case NetOp::kBitOr:
          expr = sv::Format("{} | {}", arg(0), arg(1));
          break;
        case NetOp::kBitXor:
          expr = sv::Format("{} ^ {}", arg(0), arg(1));
          break;
        case NetOp::kBitNot:
          expr = sv::Format("~{}", arg(0));
          break;
        case NetOp::kShl:
          expr = sv::Format("{} << {}", arg(0), arg(1));
          break;
        case NetOp::kLShr:
          expr = sv::Format("{} >> {}", arg(0), arg(1));
          break;
        case NetOp::kAShr:
          expr = sv::Format("{} >>> {}", arg(0), arg(1));
          break;
        case NetOp::kEq:
        case NetOp::kCaseEq:
          expr = sv::Format("{} == {}", arg(0), arg(1));
          break;
        case NetOp::kNeq:
        case NetOp::kCaseNeq:
          expr = sv::Format("{} != {}", arg(0), arg(1));
          break;
        case NetOp::kULt:
        case NetOp::kSLt:
          expr = sv::Format("{} < {}", arg(0), arg(1));
          break;
        case NetOp::kULe:
        case NetOp::kSLe:
          expr = sv::Format("{} <= {}", arg(0), arg(1));
          break;
        case NetOp::kUGt:
        case NetOp::kSGt:
          expr = sv::Format("{} > {}", arg(0), arg(1));
          break;
        case NetOp::kUGe:
        case NetOp::kSGe:
          expr = sv::Format("{} >= {}", arg(0), arg(1));
          break;
        case NetOp::kMux:
          expr = sv::Format("{} ? {} : {}", arg(0), arg(1), arg(2));
          break;
        case NetOp::kSlice:
          expr = sv::Format("{}[{}:{}]", arg(0), n.slice_hi, n.slice_lo);
          break;
        case NetOp::kConcat: {
          expr = "{";
          for (size_t i = 0; i < n.args.size(); ++i) {
            if (i > 0)
              expr += ", ";
            expr += arg(i);
          }
          expr += "}";
          break;
        }
        case NetOp::kZeroExt:
        case NetOp::kSignExt:
          expr = arg(0);
          break;
        case NetOp::kRedOr:
          expr = sv::Format("|{}", arg(0));
          break;
        case NetOp::kRedAnd:
          expr = sv::Format("&{}", arg(0));
          break;
        case NetOp::kRedXor:
          expr = sv::Format("^{}", arg(0));
          break;
        case NetOp::kLogNot:
          expr = sv::Format("!{}", arg(0));
          break;
        case NetOp::kLogAnd:
          expr = sv::Format("{} && {}", arg(0), arg(1));
          break;
        case NetOp::kLogOr:
          expr = sv::Format("{} || {}", arg(0), arg(1));
          break;
        case NetOp::kIsUnknown:
          expr = "1'b0";
          break;
      }
      out += sv::Format("  assign v{} = {};\n", vi, expr);
    }
  }
  for (const State& st : nl.states) {
    const std::string clk_str =
        st.clock.has_value()
            ? sv::Format("{} v{}", sv::ir_rtl::EdgeName(st.clock->edge), st.clock->signal.raw)
            : "posedge v0";
    if (st.async_reset.has_value()) {
      out += sv::Format("  always_ff @({} or {} v{}) if ({}v{}) v{} <= v{}; else v{} <= v{};\n",
                        clk_str, st.async_reset->active_high ? "posedge" : "negedge",
                        st.async_reset->signal.raw, st.async_reset->active_high ? "" : "!",
                        st.async_reset->signal.raw, st.value_id.raw, st.async_reset->value.raw,
                        st.value_id.raw, st.next.raw);
    } else {
      out += sv::Format("  always_ff @({}) v{} <= v{};\n", clk_str, st.value_id.raw, st.next.raw);
    }
  }
  for (const TopPort& p : nl.ports) {
    if (p.dir == sv::syntax::PortDir::kOutput) {
      out += sv::Format("  assign {} = v{};\n", p.name, p.value.raw);
    }
  }
  out += "endmodule\n";
  return out;
}

}  // namespace svcc::sc
