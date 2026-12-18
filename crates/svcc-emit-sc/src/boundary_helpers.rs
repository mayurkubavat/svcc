//! Header-only C++17 mixed-language SV <-> SystemC boundary helpers emitted by `svcc-emit-sc`:
//!
//! 1. **4-state `logic` <-> SystemC `sc_dt::sc_logic` / `sc_dt::sc_lv<W>` marshaling**
//!    (IEEE 1800-2023 §H.9 `svLogic` / `svLogicVecVal` `{aval, bval}` <-> IEEE 1666-2023
//!    `sc_dt::sc_logic` / `sc_dt::sc_lv<W>`, preserving exact `0`, `1`, `Z`, `X` bit states).
//! 2. **Real / RNM (`real` / `wreal` nettype) <-> `double` boundary conversion**
//!    (bit-exact IEEE 754 `$realtobits`/`$bitstoreal` conversion and deterministic multi-driver
//!    RNM resolution channels with built-in and user-defined IEEE 1800-2023 §6.6.7 resolvers).
//! 3. **Packed & unpacked struct boundary marshaling**
//!    (bit-exact IEEE 1800-2023 §7.2.1 MSB-first `sc_lv<W>` / `sc_bv<W>` / `svLogicVecVal`
//!    packing/unpacking for arbitrary widths, nested structs, and 4-state fields).
//! 4. **Deterministic delta-cycle synchronization**
//!    (bounded zero-time delta quiescence and 2-phase Active/Comb -> NBA/Edge -> Post-NBA
//!    co-simulation synchronization across combinational/sequential boundary feedback loops).

/// Emits the complete header-only C++17 mixed-language boundary runtime (`svcc_boundary_*`).
///
/// Safe to compile with `-std=c++17 -Wall -Wextra -Werror` against both live Accellera
/// SystemC 3.0.3 and the lightweight `testdata/cpp_shims/systemc` header.
pub fn emit_mixed_lang_boundary_runtime(out: &mut String) {
    emit_four_state_marshaling_helpers(out);
    emit_rnm_real_boundary_helpers(out);
    emit_struct_marshaling_helpers(out);
    emit_delta_cycle_sync_helpers(out);
}

/// Emits 4-state `logic` <-> `sc_dt::sc_logic` / `sc_dt::sc_lv<W>` marshaling helpers.
pub(crate) fn emit_four_state_marshaling_helpers(out: &mut String) {
    out.push_str(
        "// ---- svcc mixed-language boundary: 4-state logic <-> sc_logic / sc_lv<W> ----\n\
         #ifndef SVCC_FOUR_STATE_BOUNDARY_HELPERS_DEFINED\n\
         #define SVCC_FOUR_STATE_BOUNDARY_HELPERS_DEFINED\n\
         enum svcc_logic_bit : uint8_t {\n\
           SVCC_LOGIC_0 = 0U,\n\
           SVCC_LOGIC_1 = 1U,\n\
           SVCC_LOGIC_Z = 2U,\n\
           SVCC_LOGIC_X = 3U\n\
         };\n\
         \n\
         // Layout-compatible with IEEE 1800-2023 Annex H `svLogicVecVal` ({aval, bval}).\n\
         // Per bit: (a=0,b=0)->0, (a=1,b=0)->1, (a=0,b=1)->Z, (a=1,b=1)->X.\n\
         struct svcc_logic_vec_word {\n\
           uint32_t aval = 0U;\n\
           uint32_t bval = 0U;\n\
         };\n\
         \n\
         template <typename T> struct svcc_is_sc_lv : std::false_type {};\n\
         template <int W> struct svcc_is_sc_lv<sc_dt::sc_lv<W>> : std::true_type {};\n\
         template <typename T> struct svcc_is_sc_bv : std::false_type {};\n\
         template <int W> struct svcc_is_sc_bv<sc_dt::sc_bv<W>> : std::true_type {};\n\
         \n\
         inline sc_dt::sc_logic svcc_sv_to_sc_logic(uint8_t sv_bit) noexcept {\n\
           switch (sv_bit & 0x3U) {\n\
             case SVCC_LOGIC_0: return sc_dt::SC_LOGIC_0;\n\
             case SVCC_LOGIC_1: return sc_dt::SC_LOGIC_1;\n\
             case SVCC_LOGIC_Z: return sc_dt::SC_LOGIC_Z;\n\
             default:           return sc_dt::SC_LOGIC_X;\n\
           }\n\
         }\n\
         \n\
         inline uint8_t svcc_sc_logic_to_sv(const sc_dt::sc_logic& v) noexcept {\n\
           switch (v.value()) {\n\
             case sc_dt::Log_0: return SVCC_LOGIC_0;\n\
             case sc_dt::Log_1: return SVCC_LOGIC_1;\n\
             case sc_dt::Log_Z: return SVCC_LOGIC_Z;\n\
             default:           return SVCC_LOGIC_X;\n\
           }\n\
         }\n\
         \n\
         inline sc_dt::sc_logic svcc_lv1_to_sc_logic(const sc_dt::sc_lv<1>& v) noexcept {\n\
           return sc_dt::sc_logic(v.get_bit(0));\n\
         }\n\
         \n\
         inline sc_dt::sc_lv<1> svcc_sc_logic_to_lv1(const sc_dt::sc_logic& v) noexcept {\n\
           sc_dt::sc_lv<1> out;\n\
           out.set_bit(0, v.value());\n\
           return out;\n\
         }\n\
         \n\
         template <int W>\n\
         inline sc_dt::sc_lv<W> svcc_sv_to_sc_lv(const svcc_logic_vec_word* words) {\n\
           sc_dt::sc_lv<W> out;\n\
           for (int i = 0; i < W; ++i) {\n\
             const int widx = i / 32;\n\
             const int bidx = i % 32;\n\
             const uint32_t a = (words[widx].aval >> bidx) & 1U;\n\
             const uint32_t b = (words[widx].bval >> bidx) & 1U;\n\
             const uint8_t enc = static_cast<uint8_t>((b << 1U) | a);\n\
             out.set_bit(i, svcc_sv_to_sc_logic(enc).value());\n\
           }\n\
           return out;\n\
         }\n\
         \n\
         template <int W>\n\
         inline void svcc_sc_lv_to_sv(const sc_dt::sc_lv<W>& lv, svcc_logic_vec_word* words) {\n\
           constexpr int kWords = (W + 31) / 32;\n\
           for (int w = 0; w < kWords; ++w) {\n\
             words[w].aval = 0U;\n\
             words[w].bval = 0U;\n\
           }\n\
           for (int i = 0; i < W; ++i) {\n\
             const int widx = i / 32;\n\
             const int bidx = i % 32;\n\
             const uint8_t enc = svcc_sc_logic_to_sv(sc_dt::sc_logic(lv.get_bit(i)));\n\
             if (enc & 1U) words[widx].aval |= (1U << bidx);\n\
             if (enc & 2U) words[widx].bval |= (1U << bidx);\n\
           }\n\
         }\n\
         \n\
         template <int W>\n\
         inline sc_dt::sc_lv<W> svcc_dual_rail_to_sc_lv(uint64_t aval, uint64_t bval) {\n\
           static_assert(W > 0 && W <= 64, \"svcc_dual_rail_to_sc_lv requires 1 <= W <= 64\");\n\
           sc_dt::sc_lv<W> out;\n\
           for (int i = 0; i < W; ++i) {\n\
             const uint8_t a = static_cast<uint8_t>((aval >> i) & 1ULL);\n\
             const uint8_t b = static_cast<uint8_t>((bval >> i) & 1ULL);\n\
             out.set_bit(i, svcc_sv_to_sc_logic(static_cast<uint8_t>((b << 1U) | a)).value());\n\
           }\n\
           return out;\n\
         }\n\
         \n\
         template <int W>\n\
         inline void svcc_sc_lv_to_dual_rail(const sc_dt::sc_lv<W>& lv, uint64_t& aval, uint64_t& bval) {\n\
           static_assert(W > 0 && W <= 64, \"svcc_sc_lv_to_dual_rail requires 1 <= W <= 64\");\n\
           aval = 0ULL;\n\
           bval = 0ULL;\n\
           for (int i = 0; i < W; ++i) {\n\
             const uint8_t enc = svcc_sc_logic_to_sv(sc_dt::sc_logic(lv.get_bit(i)));\n\
             if (enc & 1U) aval |= (1ULL << i);\n\
             if (enc & 2U) bval |= (1ULL << i);\n\
           }\n\
         }\n\
         \n\
         template <int W>\n\
         inline bool svcc_sc_lv_has_xz(const sc_dt::sc_lv<W>& lv) noexcept {\n\
           for (int i = 0; i < W; ++i) {\n\
             const auto bit = lv.get_bit(i);\n\
             if (bit != sc_dt::Log_0 && bit != sc_dt::Log_1) return true;\n\
           }\n\
           return false;\n\
         }\n\
         \n\
         template <int W>\n\
         inline uint64_t svcc_sc_lv_xz_mask(const sc_dt::sc_lv<W>& lv) noexcept {\n\
           static_assert(W > 0 && W <= 64, \"svcc_sc_lv_xz_mask requires 1 <= W <= 64\");\n\
           uint64_t mask = 0ULL;\n\
           for (int i = 0; i < W; ++i) {\n\
             const auto bit = lv.get_bit(i);\n\
             if (bit != sc_dt::Log_0 && bit != sc_dt::Log_1) mask |= (1ULL << i);\n\
           }\n\
           return mask;\n\
         }\n\
         \n\
         template <int W>\n\
         inline uint64_t svcc_sc_lv_to_u64_safe(const sc_dt::sc_lv<W>& lv) noexcept {\n\
           uint64_t out = 0ULL;\n\
           const int lim = (W < 64) ? W : 64;\n\
           for (int i = 0; i < lim; ++i) {\n\
             if (lv.get_bit(i) == sc_dt::Log_1) out |= (1ULL << i);\n\
           }\n\
           return out;\n\
         }\n\
         \n\
         template <int W>\n\
         struct svcc_logic_boundary_port : public sc_core::sc_module {\n\
           sc_core::sc_in<sc_dt::sc_lv<W>> sv_in{\"sv_in\"};\n\
           sc_core::sc_out<sc_dt::sc_lv<W>> sc_out{\"sc_out\"};\n\
           sc_core::sc_out<bool> has_xz{\"has_xz\"};\n\
           std::array<svcc_logic_vec_word, (W + 31) / 32> wire_words{};\n\
           void marshal() {\n\
             const sc_dt::sc_lv<W> v = sv_in.read();\n\
             svcc_sc_lv_to_sv<W>(v, wire_words.data());\n\
             const sc_dt::sc_lv<W> rt = svcc_sv_to_sc_lv<W>(wire_words.data());\n\
             sc_out.write(rt);\n\
             has_xz.write(svcc_sc_lv_has_xz<W>(rt));\n\
           }\n\
           SC_CTOR(svcc_logic_boundary_port) {\n\
             SC_METHOD(marshal);\n\
             sensitive << sv_in;\n\
           }\n\
         };\n\
         \n\
         struct svcc_scalar_logic_boundary_port : public sc_core::sc_module {\n\
           sc_core::sc_in<sc_dt::sc_logic> sv_in{\"sv_in\"};\n\
           sc_core::sc_out<sc_dt::sc_logic> sc_out{\"sc_out\"};\n\
           sc_core::sc_out<bool> has_xz{\"has_xz\"};\n\
           uint8_t wire_bit = SVCC_LOGIC_X;\n\
           void marshal() {\n\
             wire_bit = svcc_sc_logic_to_sv(sv_in.read());\n\
             const sc_dt::sc_logic rt = svcc_sv_to_sc_logic(wire_bit);\n\
             sc_out.write(rt);\n\
             has_xz.write(rt != sc_dt::SC_LOGIC_0 && rt != sc_dt::SC_LOGIC_1);\n\
           }\n\
           SC_CTOR(svcc_scalar_logic_boundary_port) {\n\
             SC_METHOD(marshal);\n\
             sensitive << sv_in;\n\
           }\n\
         };\n\
         #endif // SVCC_FOUR_STATE_BOUNDARY_HELPERS_DEFINED\n\n",
    );
}

/// Emits IEEE 754 `real` / RNM `wreal` nettype <-> `double` conversion and resolution helpers.
pub(crate) fn emit_rnm_real_boundary_helpers(out: &mut String) {
    out.push_str(
        "// ---- svcc mixed-language boundary: real / wreal RNM <-> double ----\n\
         #ifndef SVCC_RNM_BOUNDARY_HELPERS_DEFINED\n\
         #define SVCC_RNM_BOUNDARY_HELPERS_DEFINED\n\
         inline uint64_t svcc_realtobits(double v) noexcept {\n\
           uint64_t bits = 0ULL;\n\
           std::memcpy(&bits, &v, sizeof(bits));\n\
           return bits;\n\
         }\n\
         \n\
         inline double svcc_bitstoreal(uint64_t bits) noexcept {\n\
           double v = 0.0;\n\
           std::memcpy(&v, &bits, sizeof(v));\n\
           return v;\n\
         }\n\
         \n\
         inline uint32_t svcc_shortrealtobits(float v) noexcept {\n\
           uint32_t bits = 0U;\n\
           std::memcpy(&bits, &v, sizeof(bits));\n\
           return bits;\n\
         }\n\
         \n\
         inline float svcc_bitstoshortreal(uint32_t bits) noexcept {\n\
           float v = 0.0f;\n\
           std::memcpy(&v, &bits, sizeof(v));\n\
           return v;\n\
         }\n\
         \n\
         inline int32_t svcc_rtoi(double v) noexcept {\n\
           return static_cast<int32_t>(v);\n\
         }\n\
         \n\
         inline double svcc_itor(int32_t v) noexcept {\n\
           return static_cast<double>(v);\n\
         }\n\
         \n\
         // Canonical IEEE 754 quiet-NaN payload sentinels for RNM high-Z and unknown states.\n\
         inline constexpr uint64_t SVCC_WREAL_Z_BITS = 0x7FF8000000000001ULL;\n\
         inline constexpr uint64_t SVCC_WREAL_X_BITS = 0x7FF8000000000002ULL;\n\
         \n\
         inline double svcc_wreal_z() noexcept { return svcc_bitstoreal(SVCC_WREAL_Z_BITS); }\n\
         inline double svcc_wreal_x() noexcept { return svcc_bitstoreal(SVCC_WREAL_X_BITS); }\n\
         inline bool svcc_is_wreal_z(double v) noexcept {\n\
           return svcc_realtobits(v) == SVCC_WREAL_Z_BITS;\n\
         }\n\
         inline bool svcc_is_wreal_x(double v) noexcept {\n\
           const uint64_t b = svcc_realtobits(v);\n\
           return (b == SVCC_WREAL_X_BITS) || (std::isnan(v) && b != SVCC_WREAL_Z_BITS);\n\
         }\n\
         \n\
         inline double svcc_rnm_resolve_sum(const std::vector<double>& drivers) noexcept {\n\
           double acc = 0.0;\n\
           for (double d : drivers) {\n\
             if (svcc_is_wreal_z(d)) continue;\n\
             if (svcc_is_wreal_x(d)) return svcc_wreal_x();\n\
             acc += d;\n\
           }\n\
           return acc;\n\
         }\n\
         \n\
         inline double svcc_rnm_resolve_avg(const std::vector<double>& drivers) noexcept {\n\
           double acc = 0.0;\n\
           size_t cnt = 0U;\n\
           for (double d : drivers) {\n\
             if (svcc_is_wreal_z(d)) continue;\n\
             if (svcc_is_wreal_x(d)) return svcc_wreal_x();\n\
             acc += d;\n\
             ++cnt;\n\
           }\n\
           return (cnt == 0U) ? svcc_wreal_z() : (acc / static_cast<double>(cnt));\n\
         }\n\
         \n\
         inline double svcc_rnm_resolve_min(const std::vector<double>& drivers) noexcept {\n\
           bool has = false;\n\
           double best = 0.0;\n\
           for (double d : drivers) {\n\
             if (svcc_is_wreal_z(d)) continue;\n\
             if (svcc_is_wreal_x(d)) return svcc_wreal_x();\n\
             if (!has || d < best) { best = d; has = true; }\n\
           }\n\
           return has ? best : svcc_wreal_z();\n\
         }\n\
         \n\
         inline double svcc_rnm_resolve_max(const std::vector<double>& drivers) noexcept {\n\
           bool has = false;\n\
           double best = 0.0;\n\
           for (double d : drivers) {\n\
             if (svcc_is_wreal_z(d)) continue;\n\
             if (svcc_is_wreal_x(d)) return svcc_wreal_x();\n\
             if (!has || d > best) { best = d; has = true; }\n\
           }\n\
           return has ? best : svcc_wreal_z();\n\
         }\n\
         \n\
         inline double svcc_rnm_resolve_single(const std::vector<double>& drivers) noexcept {\n\
           bool has = false;\n\
           double val = 0.0;\n\
           for (double d : drivers) {\n\
             if (svcc_is_wreal_z(d)) continue;\n\
             if (svcc_is_wreal_x(d)) return svcc_wreal_x();\n\
             if (has && svcc_realtobits(d) != svcc_realtobits(val)) return svcc_wreal_x();\n\
             val = d;\n\
             has = true;\n\
           }\n\
           return has ? val : svcc_wreal_z();\n\
         }\n\
         \n\
         // Deterministic multi-driver RNM net backed by an ordered driver table (keyed by driver_id).\n\
         template <double (*ResolveFn)(const std::vector<double>&)>\n\
         struct svcc_rnm_net {\n\
           std::map<uint32_t, double> drivers_{};\n\
           void drive(uint32_t driver_id, double value) {\n\
             if (svcc_is_wreal_z(value)) {\n\
               drivers_.erase(driver_id);\n\
             } else {\n\
               drivers_[driver_id] = value;\n\
             }\n\
           }\n\
           void release(uint32_t driver_id) { drivers_.erase(driver_id); }\n\
           void clear() { drivers_.clear(); }\n\
           size_t active_driver_count() const noexcept { return drivers_.size(); }\n\
           double resolve() const {\n\
             std::vector<double> active;\n\
             active.reserve(drivers_.size());\n\
             for (const auto& kv : drivers_) {\n\
               active.push_back(kv.second);\n\
             }\n\
             return ResolveFn(active);\n\
           }\n\
         };\n\
         \n\
         // SystemC boundary channel bridging multi-driver RNM resolution onto `sc_core::sc_signal<double>`.\n\
         template <double (*ResolveFn)(const std::vector<double>&)>\n\
         struct svcc_rnm_sc_channel {\n\
           svcc_rnm_net<ResolveFn> net_{};\n\
           sc_core::sc_signal<double> sig;\n\
           explicit svcc_rnm_sc_channel(const char* nm) : sig(nm) {}\n\
           void drive(uint32_t driver_id, double value) {\n\
             net_.drive(driver_id, value);\n\
             sig.write(net_.resolve());\n\
           }\n\
           void release(uint32_t driver_id) {\n\
             net_.release(driver_id);\n\
             sig.write(net_.resolve());\n\
           }\n\
           double read() const { return sig.read(); }\n\
           double resolved_now() const { return net_.resolve(); }\n\
         };\n\
         #endif // SVCC_RNM_BOUNDARY_HELPERS_DEFINED\n\n",
    );
}

/// Emits packed/unpacked struct bit-exact 4-state/2-state field marshaling helpers.
pub(crate) fn emit_struct_marshaling_helpers(out: &mut String) {
    out.push_str(
        "// ---- svcc mixed-language boundary: packed/unpacked struct marshaling ----\n\
         #ifndef SVCC_STRUCT_MARSHAL_HELPERS_DEFINED\n\
         #define SVCC_STRUCT_MARSHAL_HELPERS_DEFINED\n\
         template <typename T, typename = void>\n\
         struct svcc_has_pack_lv : std::false_type {};\n\
         template <typename T>\n\
         struct svcc_has_pack_lv<T, std::void_t<decltype(std::declval<const T&>().pack_lv())>> : std::true_type {};\n\
         \n\
         template <typename T, typename = void>\n\
         struct svcc_has_pack_bits : std::false_type {};\n\
         template <typename T>\n\
         struct svcc_has_pack_bits<T, std::void_t<decltype(std::declval<const T&>().pack_bits())>> : std::true_type {};\n\
         \n\
         template <typename T>\n\
         inline uint64_t svcc_field_to_u64(const T& v) {\n\
           using D = std::decay_t<T>;\n\
           if constexpr (svcc_is_sc_lv<D>::value) {\n\
             return svcc_sc_lv_to_u64_safe(v);\n\
           } else if constexpr (std::is_same_v<D, sc_dt::sc_logic>) {\n\
             return (v.value() == sc_dt::Log_1) ? 1ULL : 0ULL;\n\
           } else if constexpr (svcc_has_pack_bits<D>::value) {\n\
             return v.pack_bits();\n\
           } else if constexpr (std::is_enum_v<D>) {\n\
             return static_cast<uint64_t>(v);\n\
           } else {\n\
             return static_cast<uint64_t>(v);\n\
           }\n\
         }\n\
         \n\
         template <int W, int FW, typename FieldT>\n\
         inline void svcc_pack_field_lv(sc_dt::sc_lv<W>& dst, int lo, const FieldT& f) {\n\
           using D = std::decay_t<FieldT>;\n\
           if constexpr (svcc_is_sc_lv<D>::value) {\n\
             for (int b = 0; b < FW; ++b) {\n\
               dst.set_bit(lo + b, f.get_bit(b));\n\
             }\n\
           } else if constexpr (std::is_same_v<D, sc_dt::sc_logic>) {\n\
             dst.set_bit(lo, f.value());\n\
           } else if constexpr (svcc_has_pack_lv<D>::value) {\n\
             const auto sub = f.pack_lv();\n\
             for (int b = 0; b < FW; ++b) {\n\
               dst.set_bit(lo + b, sub.get_bit(b));\n\
             }\n\
           } else if constexpr (svcc_is_sc_bv<D>::value) {\n\
             for (int b = 0; b < FW; ++b) {\n\
               dst.set_bit(lo + b, f.get_bit(b));\n\
             }\n\
           } else {\n\
             const uint64_t raw = svcc_field_to_u64(f);\n\
             for (int b = 0; b < FW; ++b) {\n\
               const bool bit = (b < 64) ? (((raw >> b) & 1ULL) != 0ULL) : false;\n\
               dst.set_bit(lo + b, bit ? sc_dt::Log_1 : sc_dt::Log_0);\n\
             }\n\
           }\n\
         }\n\
         \n\
         template <int W, int FW, typename FieldT>\n\
         inline void svcc_unpack_field_lv(const sc_dt::sc_lv<W>& src, int lo, FieldT& f) {\n\
           using D = std::decay_t<FieldT>;\n\
           if constexpr (svcc_is_sc_lv<D>::value) {\n\
             for (int b = 0; b < FW; ++b) {\n\
               f.set_bit(b, src.get_bit(lo + b));\n\
             }\n\
           } else if constexpr (std::is_same_v<D, sc_dt::sc_logic>) {\n\
             f = sc_dt::sc_logic(src.get_bit(lo));\n\
           } else if constexpr (svcc_has_pack_lv<D>::value) {\n\
             sc_dt::sc_lv<FW> sub;\n\
             for (int b = 0; b < FW; ++b) {\n\
               sub.set_bit(b, src.get_bit(lo + b));\n\
             }\n\
             f.unpack_lv(sub);\n\
           } else if constexpr (svcc_is_sc_bv<D>::value) {\n\
             for (int b = 0; b < FW; ++b) {\n\
               f.set_bit(b, (src.get_bit(lo + b) == sc_dt::Log_1) ? sc_dt::Log_1 : sc_dt::Log_0);\n\
             }\n\
           } else {\n\
             uint64_t acc = 0ULL;\n\
             const int lim = (FW < 64) ? FW : 64;\n\
             for (int b = 0; b < lim; ++b) {\n\
               if (src.get_bit(lo + b) == sc_dt::Log_1) acc |= (1ULL << b);\n\
             }\n\
             if constexpr (std::is_same_v<D, bool>) {\n\
               f = (acc != 0ULL);\n\
             } else {\n\
               f = static_cast<D>(acc);\n\
             }\n\
           }\n\
         }\n\
         \n\
         template <int W, int FW, typename FieldT>\n\
         inline void svcc_pack_field_bv(sc_dt::sc_bv<W>& dst, int lo, const FieldT& f) {\n\
           sc_dt::sc_lv<W> tmp;\n\
           svcc_pack_field_lv<W, FW>(tmp, lo, f);\n\
           for (int b = 0; b < FW; ++b) {\n\
             dst.set_bit(lo + b, (tmp.get_bit(lo + b) == sc_dt::Log_1) ? sc_dt::Log_1 : sc_dt::Log_0);\n\
           }\n\
         }\n\
         \n\
         template <int W, int FW, typename FieldT>\n\
         inline void svcc_unpack_field_bv(const sc_dt::sc_bv<W>& src, int lo, FieldT& f) {\n\
           sc_dt::sc_lv<W> tmp;\n\
           for (int b = 0; b < FW; ++b) {\n\
             tmp.set_bit(lo + b, (src.get_bit(lo + b) == sc_dt::Log_1) ? sc_dt::Log_1 : sc_dt::Log_0);\n\
           }\n\
           svcc_unpack_field_lv<W, FW>(tmp, lo, f);\n\
         }\n\
         #endif // SVCC_STRUCT_MARSHAL_HELPERS_DEFINED\n\n",
    );
}

/// Emits deterministic zero-time delta-cycle synchronization helpers for SV <-> SystemC loops.
pub(crate) fn emit_delta_cycle_sync_helpers(out: &mut String) {
    out.push_str(
        "// ---- svcc mixed-language boundary: deterministic delta-cycle synchronization ----\n\
         #ifndef SVCC_DELTA_SYNC_HELPERS_DEFINED\n\
         #define SVCC_DELTA_SYNC_HELPERS_DEFINED\n\
         struct svcc_delta_sync_result {\n\
           uint64_t deltas_executed = 0ULL;\n\
           bool converged = true;\n\
         };\n\
         \n\
         // Advances IEEE 1666 zero-time delta cycles until all combinational boundary feedback\n\
         // loops reach fixed-point quiescence (`!sc_pending_activity_at_current_time()`) within `max_deltas`.\n\
         inline svcc_delta_sync_result svcc_settle_deltas(uint64_t max_deltas = 64ULL) {\n\
           svcc_delta_sync_result res{};\n\
           const uint64_t start_delta = static_cast<uint64_t>(sc_core::sc_delta_count());\n\
           if (!sc_core::sc_start_of_simulation_invoked()) {\n\
             sc_core::sc_start(sc_core::SC_ZERO_TIME);\n\
           }\n\
           uint64_t step = 0ULL;\n\
           while (sc_core::sc_pending_activity_at_current_time()) {\n\
             if (step >= max_deltas) {\n\
               res.deltas_executed = static_cast<uint64_t>(sc_core::sc_delta_count()) - start_delta;\n\
               res.converged = false;\n\
               return res;\n\
             }\n\
             sc_core::sc_start(sc_core::SC_ZERO_TIME);\n\
             ++step;\n\
           }\n\
           res.deltas_executed = static_cast<uint64_t>(sc_core::sc_delta_count()) - start_delta;\n\
           res.converged = true;\n\
           return res;\n\
         }\n\
         \n\
         // Two-phase deterministic SV/SystemC boundary step controller:\n\
         // 1. `settle_comb()` converges all Active/Combinational boundary feedback loops.\n\
         // 2. `commit_edge(clk_sig, level)` applies a synchronized clock transition so all\n\
         //    sequential processes sample pre-edge settled values and commit via Update/NBA.\n\
         struct svcc_boundary_phase_controller {\n\
           uint64_t max_deltas_per_phase = 64ULL;\n\
           uint64_t total_comb_deltas = 0ULL;\n\
           uint64_t total_edge_deltas = 0ULL;\n\
           uint64_t cycles = 0ULL;\n\
           \n\
           svcc_delta_sync_result settle_comb() {\n\
             auto r = svcc_settle_deltas(max_deltas_per_phase);\n\
             total_comb_deltas += r.deltas_executed;\n\
             return r;\n\
           }\n\
           \n\
           template <typename ClkSig, typename LevelT>\n\
           svcc_delta_sync_result commit_edge(ClkSig& clk_sig, LevelT level) {\n\
             clk_sig.write(level);\n\
             auto r = svcc_settle_deltas(max_deltas_per_phase);\n\
             total_edge_deltas += r.deltas_executed;\n\
             return r;\n\
           }\n\
           \n\
           template <typename ClkSig>\n\
           bool step_cycle(ClkSig& clk_sig, uint64_t half_period_ns = 5ULL) {\n\
             auto pre = settle_comb();\n\
             if (!pre.converged) return false;\n\
             auto rise = commit_edge(clk_sig, true);\n\
             if (!rise.converged) return false;\n\
             if (half_period_ns > 0ULL) {\n\
               sc_core::sc_start(static_cast<double>(half_period_ns), sc_core::SC_NS);\n\
             }\n\
             auto fall = commit_edge(clk_sig, false);\n\
             if (!fall.converged) return false;\n\
             if (half_period_ns > 0ULL) {\n\
               sc_core::sc_start(static_cast<double>(half_period_ns), sc_core::SC_NS);\n\
             }\n\
             ++cycles;\n\
             return true;\n\
           }\n\
         };\n\
         #endif // SVCC_DELTA_SYNC_HELPERS_DEFINED\n\n",
    );
}
