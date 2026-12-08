#include <cstdint>
#include <string>
#include <string_view>
#include <variant>
#include <vector>

#include "sv/base/format.hpp"
#include "sv/base/logic4.hpp"
#include "sv/syntax/ast.hpp"
#include "svcc/sc/systemc.hpp"

namespace svcc::sc {

namespace {

using sv::syntax::AstBinDecl;
using sv::syntax::AstBinRange;
using sv::syntax::AstConstraintExpr;
using sv::syntax::AstConstraintItem;
using sv::syntax::AstCoverpointDecl;
using sv::syntax::AstCrossDecl;
using sv::syntax::AstDistConstraint;
using sv::syntax::AstForeachConstraint;
using sv::syntax::AstIfElseConstraint;
using sv::syntax::AstImplicationConstraint;
using sv::syntax::AstRandQual;
using sv::syntax::AstSolveOrder;
using sv::syntax::AstUniqueConstraint;
using sv::syntax::BaseTypeKind;
using sv::syntax::BinaryExpr;
using sv::syntax::BinaryOp;
using sv::syntax::ClassDecl;
using sv::syntax::CompilationUnit;
using sv::syntax::ConstraintDecl;
using sv::syntax::CovergroupDecl;
using sv::syntax::DataType;
using sv::syntax::Expr;
using sv::syntax::IdentExpr;
using sv::syntax::InsideExpr;
using sv::syntax::IntLiteralExpr;
using sv::syntax::ModuleItem;
using sv::syntax::PackageDecl;
using sv::syntax::SubprogramDecl;
using sv::syntax::TypedefDecl;
using sv::syntax::UnaryExpr;
using sv::syntax::UnaryOp;
using sv::syntax::VarDecl;

std::string MapSvTypeToCpp(const DataType& dt) {
  if (dt.kind == BaseTypeKind::kNamed && !dt.type_name.empty()) {
    if (dt.type_name == "uvm_reg_field") {
      return "uvm::uvm_reg_field*";
    }
    if (dt.type_name == "uvm_analysis_port") {
      return "uvm::uvm_analysis_port<uvm::uvm_sequence_item>";
    }
    return dt.type_name;
  }
  switch (dt.kind) {
    case BaseTypeKind::kString:
      return "std::string";
    case BaseTypeKind::kByte:
      return dt.is_signed ? "int8_t" : "uint8_t";
    case BaseTypeKind::kShortint:
      return dt.is_signed ? "int16_t" : "uint16_t";
    case BaseTypeKind::kInt:
    case BaseTypeKind::kInteger:
      return dt.is_signed ? "int32_t" : "uint32_t";
    case BaseTypeKind::kLongint:
      return dt.is_signed ? "int64_t" : "uint64_t";
    case BaseTypeKind::kReal:
      return "double";
    case BaseTypeKind::kBit:
    case BaseTypeKind::kLogic: {
      if (dt.packed_dims.empty()) {
        return "bool";
      }
      // Estimate packed width from constant range literal when simple (`[31:0]`, `[7:0]`, etc.).
      uint64_t width = 32;
      const auto& d = dt.packed_dims[0];
      if (d.msb != nullptr && d.lsb != nullptr) {
        if (const auto* m = std::get_if<IntLiteralExpr>(&d.msb->node);
            m != nullptr && std::holds_alternative<IntLiteralExpr>(d.lsb->node)) {
          const auto& l = std::get<IntLiteralExpr>(d.lsb->node);
          const auto mv = sv::Logic4::ParseSvLiteral(m->raw);
          const auto lv = sv::Logic4::ParseSvLiteral(l.raw);
          if (mv.has_value() && lv.has_value()) {
            const uint64_t hi = mv->ToU64().value_or(0u);
            const uint64_t lo = lv->ToU64().value_or(0u);
            width = (hi >= lo ? hi - lo : lo - hi) + 1u;
          }
        }
      }
      if (width <= 1u) {
        return "bool";
      }
      if (width <= 8u) {
        return dt.is_signed ? "int8_t" : "uint8_t";
      }
      if (width <= 16u) {
        return dt.is_signed ? "int16_t" : "uint16_t";
      }
      if (width <= 32u) {
        return dt.is_signed ? "int32_t" : "uint32_t";
      }
      if (width <= 64u) {
        return dt.is_signed ? "int64_t" : "uint64_t";
      }
      return sv::Format("sc_dt::sc_bv<{}>", width);
    }
    default:
      return "uint32_t";
  }
}

std::string MapUvmBaseClass(const ClassDecl& cls) {
  if (cls.base_name.empty()) {
    return "";
  }
  const std::string& b = cls.base_name;
  std::string mapped = b;
  if (b == "uvm_sequence_item" || b == "uvm_object" || b == "uvm_component" || b == "uvm_driver" ||
      b == "uvm_monitor" || b == "uvm_agent" || b == "uvm_env" || b == "uvm_scoreboard" ||
      b == "uvm_subscriber" || b == "uvm_test" || b == "uvm_reg" || b == "uvm_reg_block") {
    mapped = "uvm::" + b;
  }
  if (!cls.base_param_args.empty()) {
    mapped += "<";
    for (size_t i = 0; i < cls.base_param_args.size(); ++i) {
      if (i > 0) {
        mapped += ", ";
      }
      if (cls.base_param_args[i].type_val != nullptr) {
        mapped += MapSvTypeToCpp(*cls.base_param_args[i].type_val);
      } else {
        mapped += "uvm::uvm_sequence_item";
      }
    }
    mapped += ">";
  }
  return mapped;
}

std::string FormatSvLiteralForCpp(std::string_view raw) {
  auto parsed = sv::Logic4::ParseSvLiteral(raw);
  if (parsed.has_value()) {
    return sv::Format("{}ULL", parsed->ToU64().value_or(0u));
  }
  return std::string(raw);
}

std::string FormatCraveExpr(const Expr* e) {
  if (e == nullptr) {
    return "true";
  }
  return std::visit(
      [&](const auto& node) -> std::string {
        using T = std::decay_t<decltype(node)>;
        if constexpr (std::is_same_v<T, IntLiteralExpr>) {
          return FormatSvLiteralForCpp(node.raw);
        } else if constexpr (std::is_same_v<T, IdentExpr>) {
          return node.name;
        } else if constexpr (std::is_same_v<T, UnaryExpr>) {
          const std::string op = (node.op == UnaryOp::kLogNot)   ? "!"
                                 : (node.op == UnaryOp::kBitNot) ? "~"
                                 : (node.op == UnaryOp::kMinus)  ? "-"
                                                                 : "+";
          return "(" + op + FormatCraveExpr(node.operand.get()) + ")";
        } else if constexpr (std::is_same_v<T, BinaryExpr>) {
          const char* op = "==";
          switch (node.op) {
            case BinaryOp::kAdd:
              op = "+";
              break;
            case BinaryOp::kSub:
              op = "-";
              break;
            case BinaryOp::kMul:
              op = "*";
              break;
            case BinaryOp::kDiv:
              op = "/";
              break;
            case BinaryOp::kMod:
              op = "%";
              break;
            case BinaryOp::kBitAnd:
              op = "&";
              break;
            case BinaryOp::kBitOr:
              op = "|";
              break;
            case BinaryOp::kBitXor:
              op = "^";
              break;
            case BinaryOp::kLogAnd:
              op = "&&";
              break;
            case BinaryOp::kLogOr:
              op = "||";
              break;
            case BinaryOp::kEq:
              op = "==";
              break;
            case BinaryOp::kNeq:
              op = "!=";
              break;
            case BinaryOp::kLt:
              op = "<";
              break;
            case BinaryOp::kLe:
              op = "<=";
              break;
            case BinaryOp::kGt:
              op = ">";
              break;
            case BinaryOp::kGe:
              op = ">=";
              break;
            case BinaryOp::kShl:
              op = "<<";
              break;
            case BinaryOp::kShr:
              op = ">>";
              break;
            default:
              op = "==";
              break;
          }
          return "(" + FormatCraveExpr(node.lhs.get()) + " " + op + " " +
                 FormatCraveExpr(node.rhs.get()) + ")";
        } else if constexpr (std::is_same_v<T, InsideExpr>) {
          const std::string lhs = FormatCraveExpr(node.value.get());
          std::string out = "(";
          for (size_t i = 0; i < node.ranges.size(); ++i) {
            if (i > 0) {
              out += " || ";
            }
            const auto& r = node.ranges[i];
            if (r.high != nullptr) {
              out += "((" + lhs + " >= " + FormatCraveExpr(r.low.get()) + ") && (" + lhs +
                     " <= " + FormatCraveExpr(r.high.get()) + "))";
            } else {
              out += "(" + lhs + " == " + FormatCraveExpr(r.low.get()) + ")";
            }
          }
          out += ")";
          return node.ranges.empty() ? "true" : out;
        } else {
          return "true";
        }
      },
      e->node);
}

void EmitConstraintItems(const std::vector<AstConstraintItem>& items, std::string& out,
                         std::string_view indent) {
  for (const AstConstraintItem& item : items) {
    std::visit(
        [&](const auto& node) {
          using T = std::decay_t<decltype(node)>;
          if constexpr (std::is_same_v<T, AstConstraintExpr>) {
            const std::string expr = FormatCraveExpr(node.expr.get());
            if (node.is_soft) {
              out += sv::Format("{}crave::soft_constraint({});\n", indent, expr);
            } else {
              out += sv::Format("{}crave::constraint({});\n", indent, expr);
            }
          } else if constexpr (std::is_same_v<T, AstImplicationConstraint>) {
            const std::string cond = FormatCraveExpr(node.cond.get());
            out += std::string(indent) + "crave::if_then(" + cond + ", [&]() {\n";
            EmitConstraintItems(node.body, out, std::string(indent) + "  ");
            out += std::string(indent) + "});\n";
          } else if constexpr (std::is_same_v<T, AstIfElseConstraint>) {
            const std::string cond = FormatCraveExpr(node.cond.get());
            out += std::string(indent) + "crave::if_then_else(" + cond + ", [&]() {\n";
            EmitConstraintItems(node.then_body, out, std::string(indent) + "  ");
            out += std::string(indent) + "}, [&]() {\n";
            EmitConstraintItems(node.else_body, out, std::string(indent) + "  ");
            out += std::string(indent) + "});\n";
          } else if constexpr (std::is_same_v<T, AstDistConstraint>) {
            const std::string tgt = FormatCraveExpr(node.target.get());
            out += std::string(indent) + "// CRAVE weighted distribution on " + tgt + "\n";
            out += std::string(indent) + "crave::dist(" + tgt + ", {";
            for (size_t i = 0; i < node.items.size(); ++i) {
              if (i > 0) {
                out += ", ";
              }
              const auto& di = node.items[i];
              const std::string lo = FormatCraveExpr(di.low.get());
              const std::string hi = di.high != nullptr ? FormatCraveExpr(di.high.get()) : lo;
              const std::string w = di.weight != nullptr ? FormatCraveExpr(di.weight.get()) : "1";
              out += "crave::weighted_range(" + lo + ", " + hi + ", " + w + ")";
            }
            out += "});\n";
          } else if constexpr (std::is_same_v<T, AstUniqueConstraint>) {
            out += std::string(indent) + "crave::unique({";
            for (size_t i = 0; i < node.targets.size(); ++i) {
              if (i > 0) {
                out += ", ";
              }
              out += FormatCraveExpr(node.targets[i].get());
            }
            out += "});\n";
          } else if constexpr (std::is_same_v<T, AstSolveOrder>) {
            out += std::string(indent) + "// solve-before ordering preserved as metadata\n";
          } else if constexpr (std::is_same_v<T, AstForeachConstraint>) {
            out += std::string(indent) + "// foreach (" + node.array_name + "[" + node.iter_var +
                   "])\n";
          }
        },
        item.node);
  }
}

void EmitCovergroup(const CovergroupDecl& cg, std::string& out, std::string_view indent) {
  out += std::string(indent) + "class " + cg.name + " : public fc4sc::covergroup {\n";
  out += std::string(indent) + " public:\n";
  out += std::string(indent) + "  CG_CONS(" + cg.name + ") {}\n";
  for (const AstCoverpointDecl& cp : cg.coverpoints) {
    const std::string cp_name = cp.name.empty() ? "cp_anon" : cp.name;
    const std::string expr_s = FormatCraveExpr(cp.expr.get());
    out += std::string(indent) + "  fc4sc::coverpoint<uint64_t> " + cp_name + "{\n";
    out += std::string(indent) + "      this, \"" + cp_name + "\", " + expr_s;
    for (const AstBinDecl& bin : cp.bins) {
      out += ",\n" + std::string(indent) + "      fc4sc::bin<uint64_t>(\"" + bin.name + "\"";
      for (const AstBinRange& r : bin.ranges) {
        const std::string lo = FormatCraveExpr(r.low.get());
        if (r.is_range && r.high != nullptr) {
          out += ", fc4sc::interval(" + lo + ", " + FormatCraveExpr(r.high.get()) + ")";
        } else {
          out += ", " + lo;
        }
      }
      out += ")";
    }
    out += "\n" + std::string(indent) + "  };\n";
  }
  for (const AstCrossDecl& cx : cg.crosses) {
    out +=
        std::string(indent) + "  fc4sc::cross<uint64_t> " + cx.name + "{this, \"" + cx.name + "\"";
    for (const std::string& ref : cx.coverpoints) {
      out += ", &" + ref;
    }
    out += "};\n";
  }
  out += std::string(indent) + "};\n";
}

void EmitSvSourceCommentLine(const sv::syntax::SourceManager* sources, sv::SourceLoc loc,
                             std::string& out) {
  if (sources == nullptr || !loc.IsKnown()) {
    return;
  }
  const sv::SourceLoc call_loc = sources->ResolveCallSiteLoc(loc);
  const sv::syntax::SourceFile* call_file = sources->GetFile(call_loc.file);
  if (call_file == nullptr) {
    return;
  }
  out += sv::Format("// svcc:src {}:{}:{}", call_file->path, call_loc.line,
                    call_loc.column > 0 ? call_loc.column : 1u);
  if (loc.HasExpansion()) {
    const sv::syntax::SourceFile* def_file = sources->GetFile(loc.file);
    const std::string_view def_path =
        (def_file != nullptr) ? std::string_view(def_file->path) : "<unknown>";
    out += sv::Format(" (macro {}:{}:{})", def_path, loc.line, loc.column > 0 ? loc.column : 1u);
  }
  out.push_back('\n');
}

void EmitTypedef(const TypedefDecl& td, std::string& out) {
  if (td.type.kind == BaseTypeKind::kEnum && !td.type.enum_members.empty()) {
    out += "enum class " + td.name + " : uint32_t {\n";
    for (size_t i = 0; i < td.type.enum_members.size(); ++i) {
      const auto& m = td.type.enum_members[i];
      out += "  " + m.name;
      if (m.value != nullptr) {
        out += " = " + FormatCraveExpr(m.value.get());
      }
      out += (i + 1 < td.type.enum_members.size()) ? ",\n" : "\n";
    }
    out += "};\n\n";
  }
}

void EmitClass(const ClassDecl& cls, std::string& out, const EmitUvmOptions& opts) {
  const std::string base = MapUvmBaseClass(cls);
  const bool has_rand = [&]() {
    for (const VarDecl& f : cls.fields) {
      if (f.rand_qual != AstRandQual::kNone) {
        return true;
      }
    }
    return false;
  }();

  out += "class " + cls.name;
  if (!base.empty()) {
    out += " : public " + base;
    if (opts.emit_crave && has_rand) {
      out += ", public crave::rand_obj";
    }
  } else if (opts.emit_crave && has_rand) {
    out += " : public crave::rand_obj";
  }
  out += " {\n public:\n";

  // UVM factory registration macro
  if (cls.base_name == "uvm_sequence_item" || cls.base_name == "uvm_object" ||
      cls.base_name == "uvm_reg" || cls.base_name == "uvm_reg_block") {
    out += "  UVM_OBJECT_UTILS(" + cls.name + ");\n";
  } else if (!cls.base_name.empty()) {
    out += "  UVM_COMPONENT_UTILS(" + cls.name + ");\n";
  }

  // Fields (with CRAVE randv<T> wrapping for rand / randc)
  for (const VarDecl& f : cls.fields) {
    const std::string cpp_ty = MapSvTypeToCpp(f.type);
    if (opts.emit_crave && f.rand_qual != AstRandQual::kNone) {
      const char* q = (f.rand_qual == AstRandQual::kRandc) ? "/*randc*/ " : "";
      out += "  " + std::string(q) + "crave::randv<" + cpp_ty + "> " + f.name + "{this};\n";
    } else {
      out += "  " + cpp_ty + " " + f.name + "{};\n";
    }
  }

  // Embedded FC4SC covergroups
  if (opts.emit_fc4sc) {
    for (const CovergroupDecl& cg : cls.covergroups) {
      out += "\n";
      EmitCovergroup(cg, out, "  ");
    }
  }

  // Constructor
  out += "\n  explicit " + cls.name + "(const std::string& name = \"" + cls.name + "\")";
  if (!base.empty()) {
    out += " : " + base + "(name)";
    if (opts.emit_crave && has_rand) {
      out += ", crave::rand_obj()";
    }
  } else if (opts.emit_crave && has_rand) {
    out += " : crave::rand_obj()";
  }
  out += " {\n";
  if (opts.emit_crave) {
    for (const ConstraintDecl& c : cls.constraints) {
      out += "    // constraint " + c.name + "\n";
      EmitConstraintItems(c.items, out, "    ");
    }
  }
  out += "  }\n";

  // Method declarations
  for (const SubprogramDecl& m : cls.methods) {
    if (m.name == "new") {
      continue;
    }
    out += "  virtual void " + m.name + "() {}\n";
  }

  out += "};\n\n";
}

void CollectModuleItems(const std::vector<ModuleItem>& items, std::vector<const TypedefDecl*>& tds,
                        std::vector<const ClassDecl*>& classes,
                        std::vector<const CovergroupDecl*>& cgs) {
  for (const ModuleItem& it : items) {
    if (const auto* td = std::get_if<TypedefDecl>(&it.node); td != nullptr) {
      tds.push_back(td);
    } else if (const auto* cl = std::get_if<ClassDecl>(&it.node); cl != nullptr) {
      classes.push_back(cl);
    } else if (const auto* cg = std::get_if<CovergroupDecl>(&it.node); cg != nullptr) {
      cgs.push_back(cg);
    }
  }
}

}  // namespace

sv::Result<std::string> EmitUvmTestbench(const CompilationUnit& unit,
                                         const EmitUvmOptions& options) {
  std::vector<const TypedefDecl*> tds;
  std::vector<const ClassDecl*> classes;
  std::vector<const CovergroupDecl*> top_cgs;

  CollectModuleItems(unit.unit_items, tds, classes, top_cgs);
  for (const PackageDecl& pkg : unit.packages) {
    CollectModuleItems(pkg.items, tds, classes, top_cgs);
  }
  for (const auto& mod : unit.modules) {
    CollectModuleItems(mod.items, tds, classes, top_cgs);
  }

  std::string out;
  out += "// Generated by svcc-cpp (pure-C++23 SV -> UVM-SystemC / CRAVE / FC4SC bridge)\n";
  out += "#pragma once\n\n";
  out += "#include <cstdint>\n#include <string>\n";
  if (options.include_uvm_headers) {
    out += "#include <uvm>\n";
  }
  if (options.emit_crave) {
    out += "#include <crave/ConstrainedRandom.hpp>\n";
  }
  if (options.emit_fc4sc) {
    out += "#include <fc4sc.hpp>\n";
  }
  out += "\n";

  for (const TypedefDecl* td : tds) {
    EmitSvSourceCommentLine(options.sources, td->loc, out);
    EmitTypedef(*td, out);
  }
  for (const CovergroupDecl* cg : top_cgs) {
    if (options.emit_fc4sc) {
      EmitSvSourceCommentLine(options.sources, cg->loc, out);
      EmitCovergroup(*cg, out, "");
      out += "\n";
    }
  }
  for (const ClassDecl* cls : classes) {
    EmitSvSourceCommentLine(options.sources, cls->loc, out);
    EmitClass(*cls, out, options);
  }

  return out;
}

}  // namespace svcc::sc
