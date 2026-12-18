//! Header-only C++17 SystemC runtime helpers emitted on demand by `svcc-emit-sc`:
//! - `svcc_fixed_array<T, LEFT, RIGHT>` for fixed-size unpacked arrays preserving
//!   ascending/descending bounds (IEEE 1800-2023 §7.4.2).
//! - `$readmemh` / `$readmemb` / `$writememh` / `$writememb` with `@addr` directives,
//!   comments, digit separators, start/finish bounds, and ascending/descending ranges
//!   (IEEE 1800-2023 §21.4).
//! - `$test$plusargs` / `$value$plusargs`, `$timeformat` / `%t`, `$sformatf` / `%p`
//!   assignment-pattern formatting, and `$clog2` (IEEE 1800-2023 §21.2, §21.6, §20.8).

use svcc_ir::{IrModule, IrType, ScalarKind, SchedOp};

#[derive(Default)]
pub(crate) struct RuntimeNeeds {
    pub fixed_array: bool,
    pub mem_io: bool,
    pub fmt_plusargs: bool,
    pub math: bool,
    pub boundary_4state: bool,
    pub boundary_rnm: bool,
    pub boundary_struct: bool,
}

fn scan_type(ty: &IrType, needs: &mut RuntimeNeeds) {
    match &ty.kind {
        ScalarKind::FixedArray { elem, .. } => {
            needs.fixed_array = true;
            scan_type(elem, needs);
        }
        ScalarKind::DynamicArray(inner) | ScalarKind::Queue(inner) => scan_type(inner, needs),
        ScalarKind::AssocArray { key, val } => {
            scan_type(key, needs);
            scan_type(val, needs);
        }
        ScalarKind::LogicVector => {
            needs.boundary_4state = true;
        }
        ScalarKind::Real => {
            needs.boundary_rnm = true;
        }
        ScalarKind::StructRef(_) => {
            needs.boundary_struct = true;
        }
        _ => {}
    }
}

fn scan_text(s: &str, needs: &mut RuntimeNeeds) {
    if s.contains("$readmemh")
        || s.contains("$readmemb")
        || s.contains("$writememh")
        || s.contains("$writememb")
    {
        needs.mem_io = true;
        needs.fixed_array = true;
    }
    if s.contains("$test$plusargs")
        || s.contains("$value$plusargs")
        || s.contains("$sformatf")
        || s.contains("$timeformat")
    {
        needs.fmt_plusargs = true;
    }
    for kw in [
        "$realtobits",
        "$bitstoreal",
        "$shortrealtobits",
        "$bitstoshortreal",
        "$rtoi",
        "$itor",
    ] {
        if s.contains(kw) {
            needs.boundary_rnm = true;
            break;
        }
    }
    for kw in [
        "$clog2", "$ln", "$log10", "$exp", "$sqrt", "$pow", "$floor", "$ceil", "$sin", "$cos",
        "$tan", "$asin", "$acos", "$atan", "$atan2", "$hypot", "$sinh", "$cosh", "$tanh", "$asinh",
        "$acosh", "$atanh",
    ] {
        if s.contains(kw) {
            needs.math = true;
            break;
        }
    }
}

fn scan_ops(ops: &[SchedOp], needs: &mut RuntimeNeeds) {
    for op in ops {
        match op {
            SchedOp::LocalDecl { ty, init, .. } => {
                scan_type(ty, needs);
                if let Some(iv) = init {
                    scan_text(iv, needs);
                }
            }
            SchedOp::Assign { lhs, rhs, .. } => {
                scan_text(lhs, needs);
                scan_text(rhs, needs);
            }
            SchedOp::Return { expr: Some(e) } => {
                scan_text(e, needs);
            }
            SchedOp::Call { stmt } => scan_text(stmt, needs),
            SchedOp::Repeat { body, .. } => scan_ops(body, needs),
            SchedOp::RepeatExpr { count_expr, body } => {
                scan_text(count_expr, needs);
                scan_ops(body, needs);
            }
            SchedOp::ForEach { body, .. } => {
                scan_ops(body, needs);
            }
            SchedOp::If {
                cond,
                then_ops,
                else_ops,
            } => {
                scan_text(cond, needs);
                scan_ops(then_ops, needs);
                scan_ops(else_ops, needs);
            }
            SchedOp::Fork { branches, .. } => {
                for br in branches {
                    scan_ops(br, needs);
                }
            }
            _ => {}
        }
    }
}

pub(crate) fn analyze_runtime_needs(module: &IrModule) -> RuntimeNeeds {
    let mut needs = RuntimeNeeds::default();
    if !module.structs.is_empty() {
        needs.boundary_struct = true;
        needs.boundary_4state = true;
    }
    if !module.nettypes.is_empty() {
        needs.boundary_rnm = true;
    }
    for st in &module.structs {
        for f in &st.fields {
            scan_type(&f.ty, &mut needs);
        }
    }
    for pf in &module.package_funcs {
        if pf.return_type == "double" || pf.params.iter().any(|(t, _)| t.contains("double")) {
            needs.boundary_rnm = true;
        }
        scan_ops(&pf.body_ops, &mut needs);
    }
    for iface in &module.interfaces {
        for (_, pty) in &iface.ports {
            scan_type(pty, &mut needs);
        }
        for sig in &iface.signals {
            scan_type(&sig.ty, &mut needs);
        }
        for m in &iface.methods {
            scan_ops(&m.body_ops, &mut needs);
        }
    }
    for cls in &module.classes {
        for f in &cls.fields {
            scan_type(&f.ty, &mut needs);
        }
        for m in &cls.methods {
            scan_ops(&m.body_ops, &mut needs);
        }
    }
    needs
}

pub(crate) fn emit_runtime_includes(out: &mut String, needs: &RuntimeNeeds) {
    if needs.mem_io {
        out.push_str("#include <cctype>\n");
        out.push_str("#include <fstream>\n");
    }
    if needs.mem_io
        || needs.fmt_plusargs
        || needs.boundary_4state
        || needs.boundary_struct
        || needs.fixed_array
    {
        out.push_str("#include <cstdlib>\n");
        out.push_str("#include <iomanip>\n");
        out.push_str("#include <type_traits>\n");
    }
    if needs.boundary_rnm || needs.boundary_struct {
        out.push_str("#include <cstring>\n");
    }
    if needs.boundary_struct || needs.fixed_array {
        out.push_str("#include <ostream>\n");
    }
    if needs.fmt_plusargs || needs.math || needs.boundary_rnm || needs.boundary_struct {
        out.push_str("#include <cmath>\n");
    }
}

pub(crate) fn emit_runtime_helpers(out: &mut String, needs: &RuntimeNeeds) {
    if needs.mem_io
        || needs.fmt_plusargs
        || needs.boundary_4state
        || needs.boundary_struct
        || needs.fixed_array
    {
        emit_bit_width_and_u64_traits(out);
    }
    if needs.boundary_4state || needs.boundary_struct || needs.fixed_array {
        crate::boundary_helpers::emit_four_state_marshaling_helpers(out);
    }
    if needs.boundary_rnm || needs.boundary_struct {
        crate::boundary_helpers::emit_rnm_real_boundary_helpers(out);
    }
    if needs.boundary_struct {
        crate::boundary_helpers::emit_struct_marshaling_helpers(out);
    }
    if needs.boundary_4state || needs.boundary_rnm || needs.boundary_struct {
        crate::boundary_helpers::emit_delta_cycle_sync_helpers(out);
    }
    if needs.fixed_array {
        emit_fixed_array_helper(out);
    }
    if needs.mem_io {
        emit_readmem_writemem_helpers(out);
    }
    if needs.fmt_plusargs {
        emit_plusargs_and_format_helpers(out);
    }
    if needs.math {
        emit_math_helpers(out);
    }
}

fn emit_bit_width_and_u64_traits(out: &mut String) {
    out.push_str(
        "template <typename T>\n\
         struct svcc_bit_width {\n\
           static constexpr uint32_t value = static_cast<uint32_t>(sizeof(T) * 8U);\n\
         };\n\
         template <> struct svcc_bit_width<bool> { static constexpr uint32_t value = 1U; };\n\
         template <int W> struct svcc_bit_width<sc_dt::sc_uint<W>> { static constexpr uint32_t value = static_cast<uint32_t>(W); };\n\
         template <int W> struct svcc_bit_width<sc_dt::sc_int<W>> { static constexpr uint32_t value = static_cast<uint32_t>(W); };\n\
         template <int W> struct svcc_bit_width<sc_dt::sc_bv<W>> { static constexpr uint32_t value = static_cast<uint32_t>(W); };\n\
         template <int W> struct svcc_bit_width<sc_dt::sc_lv<W>> { static constexpr uint32_t value = static_cast<uint32_t>(W); };\n\
         \n\
         template <typename T, typename = void>\n\
         struct svcc_has_to_uint64 : std::false_type {};\n\
         template <typename T>\n\
         struct svcc_has_to_uint64<T, std::void_t<decltype(std::declval<const T&>().to_uint64())>> : std::true_type {};\n\
         \n\
         template <typename T>\n\
         inline uint64_t svcc_to_u64(const T& v) {\n\
           if constexpr (svcc_has_to_uint64<T>::value) {\n\
             return static_cast<uint64_t>(v.to_uint64());\n\
           } else if constexpr (std::is_enum_v<T>) {\n\
             return static_cast<uint64_t>(v);\n\
           } else {\n\
             return static_cast<uint64_t>(v);\n\
           }\n\
         }\n\n",
    );
}

fn emit_fixed_array_helper(out: &mut String) {
    out.push_str(
        "template <typename T, int64_t LEFT, int64_t RIGHT>\n\
         struct svcc_fixed_array {\n\
           using value_type = T;\n\
           static constexpr int64_t kLeft = LEFT;\n\
           static constexpr int64_t kRight = RIGHT;\n\
           static constexpr int64_t kLo = (LEFT <= RIGHT) ? LEFT : RIGHT;\n\
           static constexpr int64_t kHi = (LEFT <= RIGHT) ? RIGHT : LEFT;\n\
           static constexpr bool kDescending = (LEFT > RIGHT);\n\
           static constexpr size_t kSize = static_cast<size_t>(kHi - kLo + 1);\n\
           std::array<T, kSize> data_{};\n\
           T& operator[](int64_t idx) { return data_[static_cast<size_t>(idx - kLo)]; }\n\
           const T& operator[](int64_t idx) const { return data_[static_cast<size_t>(idx - kLo)]; }\n\
           constexpr size_t size() const noexcept { return kSize; }\n\
           bool operator==(const svcc_fixed_array& rhs) const { return data_ == rhs.data_; }\n\
           bool operator!=(const svcc_fixed_array& rhs) const { return !(data_ == rhs.data_); }\n\
           std::string svcc_format_pattern() const {\n\
             std::ostringstream oss;\n\
             oss << \"'{\";\n\
             int64_t step = (kLeft <= kRight) ? 1 : -1;\n\
             bool first = true;\n\
             for (int64_t cur = kLeft; ; cur += step) {\n\
               if (!first) oss << \", \";\n\
               first = false;\n\
               if constexpr (std::is_same_v<T, std::string>) {\n\
                 oss << '\"' << (*this)[cur] << '\"';\n\
               } else if constexpr (std::is_floating_point_v<T>) {\n\
                 oss << (*this)[cur];\n\
               } else if constexpr (svcc_is_sc_lv<T>::value) {\n\
                 oss << (*this)[cur].to_string();\n\
               } else {\n\
                 oss << static_cast<uint64_t>((*this)[cur]);\n\
               }\n\
               if (cur == kRight) break;\n\
             }\n\
             oss << \"}\";\n\
             return oss.str();\n\
           }\n\
         };\n\n",
    );
}

fn emit_readmem_writemem_helpers(out: &mut String) {
    out.push_str(
        "inline std::vector<std::string> svcc_tokenize_memfile(const std::string& filename) {\n\
           std::ifstream ifs(filename);\n\
           std::vector<std::string> toks;\n\
           if (!ifs.is_open()) return toks;\n\
           std::string content((std::istreambuf_iterator<char>(ifs)), std::istreambuf_iterator<char>());\n\
           std::string cleaned;\n\
           cleaned.reserve(content.size());\n\
           for (size_t i = 0; i < content.size(); ) {\n\
             if (i + 1 < content.size() && content[i] == '/' && content[i + 1] == '/') {\n\
               i += 2;\n\
               while (i < content.size() && content[i] != '\\n') ++i;\n\
             } else if (i + 1 < content.size() && content[i] == '/' && content[i + 1] == '*') {\n\
               i += 2;\n\
               while (i + 1 < content.size() && !(content[i] == '*' && content[i + 1] == '/')) ++i;\n\
               if (i + 1 < content.size()) i += 2;\n\
               cleaned.push_back(' ');\n\
             } else {\n\
               cleaned.push_back(content[i++]);\n\
             }\n\
           }\n\
           std::istringstream iss(cleaned);\n\
           std::string tok;\n\
           while (iss >> tok) toks.push_back(tok);\n\
           return toks;\n\
         }\n\
         \n\
         inline uint64_t svcc_parse_mem_word(const std::string& tok, int base) {\n\
           uint64_t acc = 0ULL;\n\
           for (char c : tok) {\n\
             if (c == '_') continue;\n\
             uint64_t d = 0ULL;\n\
             if (c >= '0' && c <= '9') d = static_cast<uint64_t>(c - '0');\n\
             else if (base == 16 && c >= 'a' && c <= 'f') d = static_cast<uint64_t>(10 + (c - 'a'));\n\
             else if (base == 16 && c >= 'A' && c <= 'F') d = static_cast<uint64_t>(10 + (c - 'A'));\n\
             else if (c == 'x' || c == 'X' || c == 'z' || c == 'Z' || c == '?') d = 0ULL;\n\
             else continue;\n\
             acc = (base == 16) ? ((acc << 4U) | (d & 0xFULL)) : ((acc << 1U) | (d & 1ULL));\n\
           }\n\
           return acc;\n\
         }\n\
         \n\
         template <int BASE, typename T, int64_t LEFT, int64_t RIGHT>\n\
         inline void svcc_readmem_impl(\n\
             const std::string& filename,\n\
             svcc_fixed_array<T, LEFT, RIGHT>& mem,\n\
             bool has_start,\n\
             int64_t start_arg,\n\
             bool has_finish,\n\
             int64_t finish_arg) {\n\
           using Arr = svcc_fixed_array<T, LEFT, RIGHT>;\n\
           int64_t start = has_start ? start_arg : Arr::kLeft;\n\
           int64_t finish = has_finish ? finish_arg : Arr::kRight;\n\
           int64_t step = (has_start && has_finish)\n\
               ? ((start <= finish) ? 1 : -1)\n\
               : ((Arr::kLeft <= Arr::kRight) ? 1 : -1);\n\
           int64_t rlo = std::min(start, finish);\n\
           int64_t rhi = std::max(start, finish);\n\
           constexpr uint32_t W = svcc_bit_width<T>::value;\n\
           const uint64_t mask = (W >= 64U) ? ~0ULL : ((1ULL << W) - 1ULL);\n\
           auto toks = svcc_tokenize_memfile(filename);\n\
           int64_t cur = start;\n\
           for (const auto& tok : toks) {\n\
             if (!tok.empty() && tok[0] == '@') {\n\
               cur = static_cast<int64_t>(std::strtoull(tok.c_str() + 1, nullptr, 16));\n\
               continue;\n\
             }\n\
             if (cur < rlo || cur > rhi || cur < Arr::kLo || cur > Arr::kHi) continue;\n\
             uint64_t val = svcc_parse_mem_word(tok, BASE) & mask;\n\
             mem[cur] = static_cast<T>(val);\n\
             cur += step;\n\
           }\n\
         }\n\
         \n\
         template <int BASE, typename T, int64_t LEFT, int64_t RIGHT>\n\
         inline void svcc_writemem_impl(\n\
             const std::string& filename,\n\
             const svcc_fixed_array<T, LEFT, RIGHT>& mem,\n\
             bool has_start,\n\
             int64_t start_arg,\n\
             bool has_finish,\n\
             int64_t finish_arg) {\n\
           using Arr = svcc_fixed_array<T, LEFT, RIGHT>;\n\
           std::ofstream ofs(filename);\n\
           if (!ofs.is_open()) return;\n\
           int64_t start = has_start ? start_arg : Arr::kLeft;\n\
           int64_t finish = has_finish ? finish_arg : Arr::kRight;\n\
           int64_t step = (has_start && has_finish)\n\
               ? ((start <= finish) ? 1 : -1)\n\
               : ((Arr::kLeft <= Arr::kRight) ? 1 : -1);\n\
           constexpr uint32_t W = svcc_bit_width<T>::value;\n\
           const uint64_t mask = (W >= 64U) ? ~0ULL : ((1ULL << W) - 1ULL);\n\
           for (int64_t cur = start; ; cur += step) {\n\
             if (cur >= Arr::kLo && cur <= Arr::kHi) {\n\
               uint64_t v = svcc_to_u64(mem[cur]) & mask;\n\
               if constexpr (BASE == 16) {\n\
                 uint32_t digits = (W + 3U) / 4U;\n\
                 std::ostringstream oss;\n\
                 oss << std::hex << std::nouppercase << std::setfill('0') << std::setw(static_cast<int>(digits)) << v;\n\
                 ofs << oss.str() << '\\n';\n\
               } else {\n\
                 std::string bits(W, '0');\n\
                 for (uint32_t b = 0; b < W; ++b) {\n\
                   if ((v >> b) & 1ULL) bits[W - 1U - b] = '1';\n\
                 }\n\
                 ofs << bits << '\\n';\n\
               }\n\
             }\n\
             if (cur == finish) break;\n\
           }\n\
         }\n\
         \n\
         template <typename T, int64_t L, int64_t R>\n\
         inline void svcc_readmemh(const std::string& f, svcc_fixed_array<T, L, R>& m) { svcc_readmem_impl<16>(f, m, false, 0, false, 0); }\n\
         template <typename T, int64_t L, int64_t R>\n\
         inline void svcc_readmemh(const std::string& f, svcc_fixed_array<T, L, R>& m, int64_t s) { svcc_readmem_impl<16>(f, m, true, s, false, 0); }\n\
         template <typename T, int64_t L, int64_t R>\n\
         inline void svcc_readmemh(const std::string& f, svcc_fixed_array<T, L, R>& m, int64_t s, int64_t e) { svcc_readmem_impl<16>(f, m, true, s, true, e); }\n\
         \n\
         template <typename T, int64_t L, int64_t R>\n\
         inline void svcc_readmemb(const std::string& f, svcc_fixed_array<T, L, R>& m) { svcc_readmem_impl<2>(f, m, false, 0, false, 0); }\n\
         template <typename T, int64_t L, int64_t R>\n\
         inline void svcc_readmemb(const std::string& f, svcc_fixed_array<T, L, R>& m, int64_t s) { svcc_readmem_impl<2>(f, m, true, s, false, 0); }\n\
         template <typename T, int64_t L, int64_t R>\n\
         inline void svcc_readmemb(const std::string& f, svcc_fixed_array<T, L, R>& m, int64_t s, int64_t e) { svcc_readmem_impl<2>(f, m, true, s, true, e); }\n\
         \n\
         template <typename T, int64_t L, int64_t R>\n\
         inline void svcc_writememh(const std::string& f, const svcc_fixed_array<T, L, R>& m) { svcc_writemem_impl<16>(f, m, false, 0, false, 0); }\n\
         template <typename T, int64_t L, int64_t R>\n\
         inline void svcc_writememh(const std::string& f, const svcc_fixed_array<T, L, R>& m, int64_t s) { svcc_writemem_impl<16>(f, m, true, s, false, 0); }\n\
         template <typename T, int64_t L, int64_t R>\n\
         inline void svcc_writememh(const std::string& f, const svcc_fixed_array<T, L, R>& m, int64_t s, int64_t e) { svcc_writemem_impl<16>(f, m, true, s, true, e); }\n\
         \n\
         template <typename T, int64_t L, int64_t R>\n\
         inline void svcc_writememb(const std::string& f, const svcc_fixed_array<T, L, R>& m) { svcc_writemem_impl<2>(f, m, false, 0, false, 0); }\n\
         template <typename T, int64_t L, int64_t R>\n\
         inline void svcc_writememb(const std::string& f, const svcc_fixed_array<T, L, R>& m, int64_t s) { svcc_writemem_impl<2>(f, m, true, s, false, 0); }\n\
         template <typename T, int64_t L, int64_t R>\n\
         inline void svcc_writememb(const std::string& f, const svcc_fixed_array<T, L, R>& m, int64_t s, int64_t e) { svcc_writemem_impl<2>(f, m, true, s, true, e); }\n\n",
    );
}

fn emit_plusargs_and_format_helpers(out: &mut String) {
    out.push_str(
        "namespace svcc_plusargs {\n\
           inline std::vector<std::string>& storage() {\n\
             static std::vector<std::string> args;\n\
             return args;\n\
           }\n\
           inline void clear() { storage().clear(); }\n\
           inline void set_args(const std::vector<std::string>& a) { storage() = a; }\n\
           inline void set_args(int argc, const char* const* argv) {\n\
             storage().clear();\n\
             for (int i = 1; i < argc; ++i) {\n\
               if (argv[i]) storage().emplace_back(argv[i]);\n\
             }\n\
           }\n\
           inline std::string strip_plus(const std::string& s) {\n\
             return (!s.empty() && s[0] == '+') ? s.substr(1) : s;\n\
           }\n\
         } // namespace svcc_plusargs\n\
         \n\
         inline int svcc_test_plusargs(const std::string& prefix) {\n\
           for (const auto& raw : svcc_plusargs::storage()) {\n\
             std::string a = svcc_plusargs::strip_plus(raw);\n\
             if (a.compare(0, prefix.size(), prefix) == 0) return 1;\n\
           }\n\
           return 0;\n\
         }\n\
         \n\
         template <typename T>\n\
         inline int svcc_value_plusargs(const std::string& fmt, T& out) {\n\
           size_t pct = fmt.find('%');\n\
           if (pct == std::string::npos) return 0;\n\
           std::string prefix = fmt.substr(0, pct);\n\
           size_t si = pct + 1;\n\
           while (si < fmt.size() && (fmt[si] == '0' || (fmt[si] >= '1' && fmt[si] <= '9'))) ++si;\n\
           char spec = (si < fmt.size()) ? fmt[si] : 'd';\n\
           for (const auto& raw : svcc_plusargs::storage()) {\n\
             std::string a = svcc_plusargs::strip_plus(raw);\n\
             if (a.compare(0, prefix.size(), prefix) != 0) continue;\n\
             std::string val = a.substr(prefix.size());\n\
             if constexpr (std::is_same_v<T, std::string>) {\n\
               out = val;\n\
               return 1;\n\
             } else if constexpr (std::is_floating_point_v<T>) {\n\
               out = static_cast<T>(std::strtod(val.c_str(), nullptr));\n\
               return 1;\n\
             } else {\n\
               std::string cleaned;\n\
               for (char c : val) if (c != '_') cleaned.push_back(c);\n\
               if (spec == 'h' || spec == 'H' || spec == 'x' || spec == 'X') {\n\
                 out = static_cast<T>(std::strtoull(cleaned.c_str(), nullptr, 16));\n\
               } else if (spec == 'b' || spec == 'B') {\n\
                 out = static_cast<T>(std::strtoull(cleaned.c_str(), nullptr, 2));\n\
               } else if (spec == 'o' || spec == 'O') {\n\
                 out = static_cast<T>(std::strtoull(cleaned.c_str(), nullptr, 8));\n\
               } else {\n\
                 out = static_cast<T>(std::strtoll(cleaned.c_str(), nullptr, 10));\n\
               }\n\
               return 1;\n\
             }\n\
           }\n\
           return 0;\n\
         }\n\
         \n\
         struct svcc_timeformat_cfg {\n\
           int units = -9;\n\
           int precision = 0;\n\
           std::string suffix = \"\";\n\
           int min_width = 20;\n\
         };\n\
         inline svcc_timeformat_cfg& svcc_timeformat_state() {\n\
           static svcc_timeformat_cfg cfg;\n\
           return cfg;\n\
         }\n\
         inline void svcc_timeformat(int units = -9, int precision = 0, const std::string& suffix = \"\", int min_width = 20) {\n\
           auto& cfg = svcc_timeformat_state();\n\
           cfg.units = units;\n\
           cfg.precision = precision;\n\
           cfg.suffix = suffix;\n\
           cfg.min_width = min_width;\n\
         }\n\
         inline std::string svcc_format_time(double raw_time, bool zero_width) {\n\
           const auto& cfg = svcc_timeformat_state();\n\
           double scale = std::pow(10.0, static_cast<double>(-9 - cfg.units));\n\
           double scaled = raw_time * scale;\n\
           std::ostringstream oss;\n\
           oss << std::fixed << std::setprecision(cfg.precision) << scaled << cfg.suffix;\n\
           std::string s = oss.str();\n\
           if (!zero_width && static_cast<int>(s.size()) < cfg.min_width) {\n\
             s.insert(0, static_cast<size_t>(cfg.min_width - static_cast<int>(s.size())), ' ');\n\
           }\n\
           return s;\n\
         }\n\
         \n\
         template <typename T, typename = void>\n\
         struct svcc_has_format_pattern : std::false_type {};\n\
         template <typename T>\n\
         struct svcc_has_format_pattern<T, std::void_t<decltype(std::declval<const T&>().svcc_format_pattern())>> : std::true_type {};\n\
         \n\
         struct svcc_fmt_arg {\n\
           bool is_str = false;\n\
           bool is_real = false;\n\
           uint64_t u64 = 0ULL;\n\
           int64_t i64 = 0LL;\n\
           double dbl = 0.0;\n\
           uint32_t bit_width = 32U;\n\
           std::string str{};\n\
           std::string pat{};\n\
         };\n\
         \n\
         template <typename T>\n\
         inline svcc_fmt_arg svcc_make_fmt_arg(const T& v) {\n\
           svcc_fmt_arg a{};\n\
           if constexpr (std::is_same_v<std::decay_t<T>, std::string>) {\n\
             a.is_str = true;\n\
             a.str = v;\n\
             a.pat = std::string(\"\\\"\") + v + \"\\\"\";\n\
           } else if constexpr (std::is_convertible_v<T, const char*>) {\n\
             a.is_str = true;\n\
             a.str = v ? std::string(v) : std::string();\n\
             a.pat = std::string(\"\\\"\") + a.str + \"\\\"\";\n\
           } else if constexpr (svcc_has_format_pattern<std::decay_t<T>>::value) {\n\
             a.pat = v.svcc_format_pattern();\n\
             a.str = a.pat;\n\
           } else if constexpr (std::is_floating_point_v<std::decay_t<T>>) {\n\
             a.is_real = true;\n\
             a.dbl = static_cast<double>(v);\n\
             a.i64 = static_cast<int64_t>(v);\n\
             a.u64 = static_cast<uint64_t>(v);\n\
             std::ostringstream oss;\n\
             oss << a.dbl;\n\
             a.pat = oss.str();\n\
           } else {\n\
             a.bit_width = svcc_bit_width<std::decay_t<T>>::value;\n\
             a.u64 = svcc_to_u64(v);\n\
             if constexpr (std::is_signed_v<std::decay_t<T>>) {\n\
               a.i64 = static_cast<int64_t>(v);\n\
               a.dbl = static_cast<double>(a.i64);\n\
               a.pat = std::to_string(a.i64);\n\
             } else {\n\
               a.i64 = static_cast<int64_t>(a.u64);\n\
               a.dbl = static_cast<double>(a.u64);\n\
               a.pat = std::to_string(a.u64);\n\
             }\n\
           }\n\
           return a;\n\
         }\n\
         \n\
         inline std::string svcc_sformatf_impl(const std::string& fmt, const std::vector<svcc_fmt_arg>& args) {\n\
           std::string out;\n\
           size_t ai = 0;\n\
           for (size_t i = 0; i < fmt.size(); ) {\n\
             if (fmt[i] != '%') {\n\
               out.push_back(fmt[i++]);\n\
               continue;\n\
             }\n\
             ++i;\n\
             if (i >= fmt.size()) break;\n\
             if (fmt[i] == '%') { out.push_back('%'); ++i; continue; }\n\
             bool zero_width = false;\n\
             int width = -1;\n\
             int prec = -1;\n\
             if (fmt[i] == '0') { zero_width = true; ++i; }\n\
             if (i < fmt.size() && fmt[i] >= '1' && fmt[i] <= '9') {\n\
               width = 0;\n\
               while (i < fmt.size() && fmt[i] >= '0' && fmt[i] <= '9') { width = width * 10 + (fmt[i++] - '0'); }\n\
             }\n\
             if (i < fmt.size() && fmt[i] == '.') {\n\
               ++i; prec = 0;\n\
               while (i < fmt.size() && fmt[i] >= '0' && fmt[i] <= '9') { prec = prec * 10 + (fmt[i++] - '0'); }\n\
             }\n\
             if (i >= fmt.size()) break;\n\
             char spec = fmt[i++];\n\
             svcc_fmt_arg arg = (ai < args.size()) ? args[ai++] : svcc_fmt_arg{};\n\
             std::ostringstream oss;\n\
             switch (spec) {\n\
               case 'd': case 'D':\n\
                 if (width > 0) oss << std::setw(width) << (zero_width ? std::setfill('0') : std::setfill(' '));\n\
                 oss << arg.i64;\n\
                 out += oss.str();\n\
                 break;\n\
               case 'u': case 'U':\n\
                 if (width > 0) oss << std::setw(width) << (zero_width ? std::setfill('0') : std::setfill(' '));\n\
                 oss << arg.u64;\n\
                 out += oss.str();\n\
                 break;\n\
               case 'h': case 'H': case 'x': case 'X': {\n\
                 int w = width;\n\
                 if (!zero_width && w < 0) w = static_cast<int>((arg.bit_width + 3U) / 4U);\n\
                 oss << std::hex << std::nouppercase;\n\
                 if (w > 0) oss << std::setfill('0') << std::setw(w);\n\
                 oss << arg.u64;\n\
                 out += oss.str();\n\
                 break;\n\
               }\n\
               case 'o': case 'O':\n\
                 oss << std::oct << arg.u64;\n\
                 out += oss.str();\n\
                 break;\n\
               case 'b': case 'B': {\n\
                 uint32_t bw = zero_width ? 0U : arg.bit_width;\n\
                 std::string bits;\n\
                 if (bw == 0U) {\n\
                   uint64_t v = arg.u64;\n\
                   if (v == 0ULL) bits = \"0\";\n\
                   else { while (v > 0ULL) { bits.push_back((v & 1ULL) ? '1' : '0'); v >>= 1U; } std::reverse(bits.begin(), bits.end()); }\n\
                 } else {\n\
                   bits.assign(bw, '0');\n\
                   for (uint32_t b = 0; b < bw; ++b) if ((arg.u64 >> b) & 1ULL) bits[bw - 1U - b] = '1';\n\
                 }\n\
                 out += bits;\n\
                 break;\n\
               }\n\
               case 's': case 'S':\n\
                 out += arg.str;\n\
                 break;\n\
               case 'f': case 'F':\n\
                 oss << std::fixed << std::setprecision(prec >= 0 ? prec : 6) << arg.dbl;\n\
                 out += oss.str();\n\
                 break;\n\
               case 't': case 'T':\n\
                 out += svcc_format_time(arg.dbl, zero_width);\n\
                 break;\n\
               case 'p': case 'P':\n\
                 out += arg.pat;\n\
                 break;\n\
               default:\n\
                 out.push_back('%');\n\
                 out.push_back(spec);\n\
                 break;\n\
             }\n\
           }\n\
           return out;\n\
         }\n\
         \n\
         template <typename... Args>\n\
         inline std::string svcc_sformatf(const std::string& fmt, const Args&... args) {\n\
           std::vector<svcc_fmt_arg> vec;\n\
           vec.reserve(sizeof...(Args));\n\
           (vec.push_back(svcc_make_fmt_arg(args)), ...);\n\
           return svcc_sformatf_impl(fmt, vec);\n\
         }\n\n",
    );
}

fn emit_math_helpers(out: &mut String) {
    out.push_str(
        "inline uint32_t svcc_clog2(uint64_t v) noexcept {\n\
           if (v <= 1ULL) return 0U;\n\
           uint64_t x = v - 1ULL;\n\
           uint32_t r = 0U;\n\
           while (x > 0ULL) { x >>= 1U; ++r; }\n\
           return r;\n\
         }\n\n",
    );
}
