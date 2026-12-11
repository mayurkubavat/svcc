//! IEEE 1800-2023 4-state `logic` <-> IEEE 1666-2023 SystemC `sc_lv<W>` dual-rail `(val, xz)`
//! Z3 `QF_BV` equivalence verifier.
//!
//! Encoding per bit (canonical dual-rail IEEE 1364/1800 & IEEE 1666):
//! - `0`: `(v=0, x=0)`
//! - `1`: `(v=1, x=0)`
//! - `X`: `(v=0, x=1)`
//! - `Z`: `(v=1, x=1)`
//!
//! Notice `x = 1` iff the bit is unknown (`X` or `Z`), and when `x = 0`, `v` is the known binary
//! value (`0` or `1`). This matches SystemC `sc_dt::sc_lv<W>` (`m_data`, `m_ctrl`) bit-for-bit.

use crate::{run_z3_stdin, SmtVerdict};
use std::fmt::Write as FmtWrite;
use svcc_ir::SvccError;

/// A 4-state word-level expression over `W`-bit dual-rail `(val, xz)` variables.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FourStateExpr {
    /// Named input variable of width `w`.
    Var { name: String, width: u32 },
    /// Constant with explicit `(val_bits, xz_bits)` masks of width `w`.
    Const { val: u64, xz: u64, width: u32 },
    /// Bitwise NOT (`~a`).
    BitNot(Box<FourStateExpr>),
    /// Bitwise AND (`a & b`): `0 & X = 0` (IEEE 1800 Table 11-2 / `sc_lv::operator&`).
    BitAnd(Box<FourStateExpr>, Box<FourStateExpr>),
    /// Bitwise OR (`a | b`): `1 | X = 1` (IEEE 1800 Table 11-2 / `sc_lv::operator|`).
    BitOr(Box<FourStateExpr>, Box<FourStateExpr>),
    /// Bitwise XOR (`a ^ b`): any X/Z bit yields X.
    BitXor(Box<FourStateExpr>, Box<FourStateExpr>),
    /// 4-state arithmetic add (`a + b`): if any bit of either operand is X/Z, entire result is all-X.
    Add(Box<FourStateExpr>, Box<FourStateExpr>),
    /// 4-state ternary mux (`cond ? t : f`) with IEEE 1800 §11.4.11 bitwise X-merge when `cond` is X/Z.
    Mux {
        cond: Box<FourStateExpr>,
        then_e: Box<FourStateExpr>,
        else_e: Box<FourStateExpr>,
    },
    /// 4-state case equality (`a === b`): always returns 2-state 1-bit (`xz = 0`).
    CaseEq(Box<FourStateExpr>, Box<FourStateExpr>),
    /// 2-state collapse (X/Z -> 0), used to test that 2-state optimism is caught vs 4-state.
    Collapse2State(Box<FourStateExpr>),
}

impl FourStateExpr {
    pub fn width(&self) -> u32 {
        match self {
            Self::Var { width, .. } | Self::Const { width, .. } => *width,
            Self::BitNot(a) | Self::Collapse2State(a) => a.width(),
            Self::BitAnd(a, _) | Self::BitOr(a, _) | Self::BitXor(a, _) | Self::Add(a, _) => {
                a.width()
            }
            Self::Mux { then_e, .. } => then_e.width(),
            Self::CaseEq(_, _) => 1,
        }
    }
}

#[derive(Clone, Debug)]
pub struct FourStateEquivReport {
    pub verdict: SmtVerdict,
    pub width: u32,
    pub smtlib2_bytes: usize,
    pub model_summary: Option<String>,
}

fn collect_vars(e: &FourStateExpr, out: &mut std::collections::BTreeMap<String, u32>) {
    match e {
        FourStateExpr::Var { name, width } => {
            out.entry(name.clone()).or_insert(*width);
        }
        FourStateExpr::Const { .. } => {}
        FourStateExpr::BitNot(a) | FourStateExpr::Collapse2State(a) => collect_vars(a, out),
        FourStateExpr::BitAnd(a, b)
        | FourStateExpr::BitOr(a, b)
        | FourStateExpr::BitXor(a, b)
        | FourStateExpr::Add(a, b)
        | FourStateExpr::CaseEq(a, b) => {
            collect_vars(a, out);
            collect_vars(b, out);
        }
        FourStateExpr::Mux {
            cond,
            then_e,
            else_e,
        } => {
            collect_vars(cond, out);
            collect_vars(then_e, out);
            collect_vars(else_e, out);
        }
    }
}

struct Emitter {
    smt: String,
    next_id: u32,
}

impl Emitter {
    fn fresh(&mut self, w: u32, val_expr: &str, xz_expr: &str) -> (String, String) {
        let id = self.next_id;
        self.next_id += 1;
        let vn = format!("v_{id}");
        let xn = format!("x_{id}");
        let _ = writeln!(self.smt, "(define-fun {vn} () (_ BitVec {w}) {val_expr})");
        let _ = writeln!(self.smt, "(define-fun {xn} () (_ BitVec {w}) {xz_expr})");
        (vn, xn)
    }

    /// Emits dual-rail `(val, xz)` SMT-LIB2 terms matching IEEE 1800-2023 & IEEE 1666 `sc_lv<W>`.
    /// Note: any unknown result bit is canonicalized to `X = (v=0, x=1)` as required by IEEE 1800
    /// and `sc_lv` operators (which never produce `Z` from arithmetic/logic operators).
    fn emit(&mut self, e: &FourStateExpr) -> (String, String) {
        let w = e.width();
        let zero = format!("(_ bv0 {w})");
        let ones = format!("(bvnot (_ bv0 {w}))");
        match e {
            FourStateExpr::Var { name, .. } => (format!("{name}_v"), format!("{name}_x")),
            FourStateExpr::Const { val, xz, width } => {
                let mask = if *width >= 64 {
                    u64::MAX
                } else {
                    (1u64 << *width) - 1
                };
                self.fresh(
                    *width,
                    &format!("(_ bv{} {width})", val & mask),
                    &format!("(_ bv{} {width})", xz & mask),
                )
            }
            FourStateExpr::BitNot(a) => {
                let (av, ax) = self.emit(a);
                // ~0=1, ~1=0, ~X=X, ~Z=X  => v' = (~av) & (~ax), x' = ax
                self.fresh(w, &format!("(bvand (bvnot {av}) (bvnot {ax}))"), &ax)
            }
            FourStateExpr::BitAnd(a, b) => {
                let (av, ax) = self.emit(a);
                let (bv, bx) = self.emit(b);
                // Known-0 dominates: k0 = (~av & ~ax) | (~bv & ~bx)
                // Known-1 iff both known-1: v' = (av & ~ax) & (bv & ~bx)
                // Unknown iff neither known-0 and at least one unknown: x' = ~k0 & (ax | bx)
                let a_k0 = format!("(bvand (bvnot {av}) (bvnot {ax}))");
                let b_k0 = format!("(bvand (bvnot {bv}) (bvnot {bx}))");
                let k0 = format!("(bvor {a_k0} {b_k0})");
                let v = format!("(bvand (bvand {av} (bvnot {ax})) (bvand {bv} (bvnot {bx})))");
                let x = format!("(bvand (bvnot {k0}) (bvor {ax} {bx}))");
                self.fresh(w, &v, &x)
            }
            FourStateExpr::BitOr(a, b) => {
                let (av, ax) = self.emit(a);
                let (bv, bx) = self.emit(b);
                // Known-1 dominates: k1 = (av & ~ax) | (bv & ~bx)
                // v' = k1, x' = ~k1 & (ax | bx)
                let a_k1 = format!("(bvand {av} (bvnot {ax}))");
                let b_k1 = format!("(bvand {bv} (bvnot {bx}))");
                let k1 = format!("(bvor {a_k1} {b_k1})");
                let x = format!("(bvand (bvnot {k1}) (bvor {ax} {bx}))");
                self.fresh(w, &k1, &x)
            }
            FourStateExpr::BitXor(a, b) => {
                let (av, ax) = self.emit(a);
                let (bv, bx) = self.emit(b);
                let x = format!("(bvor {ax} {bx})");
                let v = format!("(bvand (bvxor {av} {bv}) (bvnot {x}))");
                self.fresh(w, &v, &x)
            }
            FourStateExpr::Add(a, b) => {
                let (av, ax) = self.emit(a);
                let (bv, bx) = self.emit(b);
                let any_x = format!("(distinct (bvor {ax} {bx}) {zero})");
                let v = format!("(ite {any_x} {zero} (bvadd {av} {bv}))");
                let x = format!("(ite {any_x} {ones} {zero})");
                self.fresh(w, &v, &x)
            }
            FourStateExpr::Mux {
                cond,
                then_e,
                else_e,
            } => {
                let (cv, cx) = self.emit(cond);
                let (tv, tx) = self.emit(then_e);
                let (fv, fx) = self.emit(else_e);
                let cw = cond.width();
                let cz = format!("(_ bv0 {cw})");
                let cond_known_1 = format!("(distinct (bvand {cv} (bvnot {cx})) {cz})");
                let cond_has_x = format!("(distinct {cx} {cz})");
                // IEEE 1800 §11.4.11: when cond is X/Z, bits where then==else and both known stay known, else X.
                let same_known =
                    format!("(bvand (bvand (bvnot {tx}) (bvnot {fx})) (bvnot (bvxor {tv} {fv})))");
                let merge_x = format!("(bvnot {same_known})");
                let merge_v = format!("(bvand {tv} {same_known})");
                let v = format!("(ite {cond_known_1} {tv} (ite {cond_has_x} {merge_v} {fv}))");
                let x = format!("(ite {cond_known_1} {tx} (ite {cond_has_x} {merge_x} {fx}))");
                self.fresh(w, &v, &x)
            }
            FourStateExpr::CaseEq(a, b) => {
                let (av, ax) = self.emit(a);
                let (bv, bx) = self.emit(b);
                let eq = format!("(and (= {av} {bv}) (= {ax} {bx}))");
                self.fresh(1, &format!("(ite {eq} #b1 #b0)"), "#b0")
            }
            FourStateExpr::Collapse2State(a) => {
                let (av, ax) = self.emit(a);
                // X/Z mapped to 0 (2-state collapse)
                self.fresh(w, &format!("(bvand {av} (bvnot {ax}))"), &zero)
            }
        }
    }
}

/// Proves via Z3 `QF_BV` whether two 4-state expressions (`sv_spec` vs `sc_impl`) produce identical
/// `(val, xz)` bitvectors across all `4^N` combinations of `{0, 1, X, Z}` on every input variable.
pub fn prove_four_state_equiv(
    sv_spec: &FourStateExpr,
    sc_impl: &FourStateExpr,
) -> Result<FourStateEquivReport, SvccError> {
    let w = sv_spec.width();
    if w != sc_impl.width() {
        return Err(SvccError::new(
            "svcc-equiv/four-state",
            format!("width mismatch: spec={w}, impl={}", sc_impl.width()),
        ));
    }
    let mut vars = std::collections::BTreeMap::new();
    collect_vars(sv_spec, &mut vars);
    collect_vars(sc_impl, &mut vars);

    let mut em = Emitter {
        smt: String::from("(set-logic QF_BV)\n"),
        next_id: 0,
    };
    for (name, vw) in &vars {
        let _ = writeln!(em.smt, "(declare-const {name}_v (_ BitVec {vw}))");
        let _ = writeln!(em.smt, "(declare-const {name}_x (_ BitVec {vw}))");
    }
    let (sv, sx) = em.emit(sv_spec);
    let (iv, ix) = em.emit(sc_impl);
    let _ = writeln!(
        em.smt,
        "(assert (or (distinct {sv} {iv}) (distinct {sx} {ix})))"
    );
    em.smt.push_str("(check-sat)\n(get-model)\n");

    let bytes = em.smt.len();
    let (verdict, model_out) = run_z3_stdin(&em.smt);
    Ok(FourStateEquivReport {
        verdict,
        width: w,
        smtlib2_bytes: bytes,
        model_summary: (verdict == SmtVerdict::CounterexampleSat).then_some(model_out),
    })
}
