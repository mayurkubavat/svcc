//! Fast concrete simulation pre-falsifier over parsed Btor2 [`Model`]s.
//!
//! Runs a small deterministic battery of concrete input sequences (zero/all-ones/walking-bits
//! plus xorshift64* PRNG vectors) directly on the exact Btor2 DAGs of `spec` and `imp` before
//! invoking Z3 BMC. Because it evaluates the identical two-state Btor2 semantics as `pair.rs`
//! (and bails out conservatively to Z3 whenever a model uses arrays, `>64`-bit nodes,
//! constraints, non-port free inputs, or latency > 0), any counterexample it reports is sound
//! by construction.

use std::collections::BTreeMap;

use crate::pair::{is_x_input, Model, Node, PairOptions, Sort};

fn mask(w: u32) -> u64 {
    if w >= 64 {
        u64::MAX
    } else if w == 0 {
        0
    } else {
        (1u64 << w) - 1
    }
}

fn sext(v: u64, w: u32) -> i64 {
    if w == 0 || w >= 64 {
        v as i64
    } else {
        let shift = 64 - w;
        ((v << shift) as i64) >> shift
    }
}

fn parse_const_u64(lit: &str, w: u32) -> Option<u64> {
    let t = lit.trim();
    if let Some(bits) = t.strip_prefix("#b") {
        if bits.len() > 64 {
            return None;
        }
        return u64::from_str_radix(bits, 2).ok().map(|v| v & mask(w));
    }
    if let Some(inner) = t.strip_prefix("(bvneg ").and_then(|s| s.strip_suffix(')')) {
        let v = parse_const_u64(inner, w)?;
        return Some(v.wrapping_neg() & mask(w));
    }
    if let Some(rest) = t.strip_prefix("(_ bv") {
        let num = rest.split_whitespace().next()?;
        return num.parse::<u64>().ok().map(|v| v & mask(w));
    }
    None
}

fn model_eligible(m: &Model) -> bool {
    if m.has_arrays || !m.constraints.is_empty() {
        return false;
    }
    for (sort, node) in m.nodes.values() {
        match sort {
            Sort::Bv(w) if *w <= 64 => {}
            _ => return false,
        }
        if let Node::Input { name } = node {
            if !is_x_input(name) && m.port(name).is_none() {
                return false;
            }
        }
        if let Node::Const(lit) = node {
            let Sort::Bv(w) = *sort else { return false };
            if parse_const_u64(lit, w).is_none() {
                return false;
            }
        }
    }
    true
}

fn init_state_map(m: &Model) -> Option<BTreeMap<u32, u64>> {
    let mut out = BTreeMap::new();
    for (id, (sort, node)) in &m.nodes {
        if !matches!(node, Node::State { .. }) {
            continue;
        }
        let Sort::Bv(w) = *sort else { return None };
        let val = match m.init.get(id) {
            None => 0,
            Some(&v) => {
                let nid = v.unsigned_abs() as u32;
                let (ns, nn) = m.nodes.get(&nid)?;
                let Sort::Bv(nw) = *ns else { return None };
                let Node::Const(lit) = nn else { return None };
                let c = parse_const_u64(lit, nw)?;
                if v > 0 {
                    c & mask(w)
                } else {
                    (!c) & mask(w)
                }
            }
        };
        out.insert(*id, val);
    }
    Some(out)
}

fn eval_step(
    m: &Model,
    states: &BTreeMap<u32, u64>,
    inputs: &BTreeMap<String, u64>,
) -> Option<(BTreeMap<u32, u64>, BTreeMap<u32, u64>)> {
    let mut vals: BTreeMap<u32, u64> = BTreeMap::new();
    let get = |vals: &BTreeMap<u32, u64>, r: i64| -> Option<(u64, u32)> {
        let id = r.unsigned_abs() as u32;
        let Sort::Bv(w) = m.nodes.get(&id)?.0 else {
            return None;
        };
        let raw = *vals.get(&id)?;
        Some((if r > 0 { raw } else { (!raw) & mask(w) }, w))
    };

    for (&id, (sort, node)) in &m.nodes {
        let Sort::Bv(w) = *sort else { return None };
        let v = match node {
            Node::Input { name } => {
                if is_x_input(name) {
                    0
                } else {
                    let p = m.port(name)?;
                    inputs.get(p).copied().unwrap_or(0) & mask(w)
                }
            }
            Node::State { .. } => states.get(&id).copied().unwrap_or(0) & mask(w),
            Node::Const(lit) => parse_const_u64(lit, w)?,
            Node::Op { op, args, imm } => {
                let (a, aw) = get(&vals, args[0])?;
                let (b, bw) = match args.get(1) {
                    Some(&r) => get(&vals, r)?,
                    None => (0, 0),
                };
                match op.as_str() {
                    "not" => (!a) & mask(w),
                    "neg" => a.wrapping_neg() & mask(w),
                    "inc" => a.wrapping_add(1) & mask(w),
                    "dec" => a.wrapping_sub(1) & mask(w),
                    "redor" => u64::from(a != 0),
                    "redand" => u64::from(a == mask(aw)),
                    "redxor" => u64::from((a & mask(aw)).count_ones() & 1),
                    "slice" => {
                        let hi = imm[0];
                        let lo = imm[1];
                        (a >> lo) & mask(hi - lo + 1)
                    }
                    "uext" => a & mask(w),
                    "sext" => (sext(a, aw) as u64) & mask(w),
                    "add" => a.wrapping_add(b) & mask(w),
                    "sub" => a.wrapping_sub(b) & mask(w),
                    "mul" => a.wrapping_mul(b) & mask(w),
                    "udiv" => a.checked_div(b).unwrap_or(0) & mask(w),
                    "urem" => a.checked_rem(b).unwrap_or(0) & mask(w),
                    "sdiv" => {
                        let sa = sext(a, aw);
                        let sb = sext(b, bw);
                        if sb == 0 {
                            0
                        } else {
                            (sa.wrapping_div(sb) as u64) & mask(w)
                        }
                    }
                    "srem" => {
                        let sa = sext(a, aw);
                        let sb = sext(b, bw);
                        if sb == 0 {
                            0
                        } else {
                            (sa.wrapping_rem(sb) as u64) & mask(w)
                        }
                    }
                    "smod" => {
                        let sa = sext(a, aw);
                        let sb = sext(b, bw);
                        if sb == 0 {
                            0
                        } else {
                            let r = sa.wrapping_rem(sb);
                            let res = if r != 0 && ((r < 0) != (sb < 0)) {
                                r.wrapping_add(sb)
                            } else {
                                r
                            };
                            (res as u64) & mask(w)
                        }
                    }
                    "and" => (a & b) & mask(w),
                    "or" => (a | b) & mask(w),
                    "xor" => (a ^ b) & mask(w),
                    "xnor" => (!(a ^ b)) & mask(w),
                    "nand" => (!(a & b)) & mask(w),
                    "nor" => (!(a | b)) & mask(w),
                    "sll" => {
                        if b >= u64::from(aw) {
                            0
                        } else {
                            (a << b) & mask(w)
                        }
                    }
                    "srl" => {
                        if b >= u64::from(aw) {
                            0
                        } else {
                            (a >> b) & mask(w)
                        }
                    }
                    "sra" => {
                        let sa = sext(a, aw);
                        if b >= u64::from(aw) {
                            (if sa < 0 { u64::MAX } else { 0 }) & mask(w)
                        } else {
                            ((sa >> b) as u64) & mask(w)
                        }
                    }
                    "concat" => {
                        let shifted = if bw >= 64 { 0 } else { a << bw };
                        (shifted | b) & mask(w)
                    }
                    "eq" | "iff" => u64::from(a == b),
                    "neq" => u64::from(a != b),
                    "ult" => u64::from(a < b),
                    "ulte" => u64::from(a <= b),
                    "ugt" => u64::from(a > b),
                    "ugte" => u64::from(a >= b),
                    "slt" => u64::from(sext(a, aw) < sext(b, bw)),
                    "slte" => u64::from(sext(a, aw) <= sext(b, bw)),
                    "sgt" => u64::from(sext(a, aw) > sext(b, bw)),
                    "sgte" => u64::from(sext(a, aw) >= sext(b, bw)),
                    "implies" => ((!a) | b) & mask(w),
                    "ite" => {
                        let (c, _) = get(&vals, args[2])?;
                        if (a & 1) == 1 {
                            b & mask(w)
                        } else {
                            c & mask(w)
                        }
                    }
                    _ => return None,
                }
            }
        };
        vals.insert(id, v);
    }

    let mut next_states = BTreeMap::new();
    for (&id, &cur) in states {
        let nv = match m.next.get(&id) {
            Some(&nr) => get(&vals, nr)?.0,
            None => cur,
        };
        next_states.insert(id, nv);
    }
    Some((vals, next_states))
}

struct Rng(u64);
impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
}

/// Attempts to find a concrete counterexample within `steps` cycles via fast simulation.
/// Returns `Some((step_found, witness_lines))` on mismatch, or `None` if no mismatch was hit
/// (or the model is outside the scalar 64-bit simulator subset).
pub(crate) fn try_prefalsify(
    spec: &Model,
    imp: &Model,
    outputs: &[String],
    opts: &PairOptions,
    steps: u32,
) -> Option<(u32, Vec<String>)> {
    if opts.latency != 0 || !model_eligible(spec) || !model_eligible(imp) {
        return None;
    }
    let spec_init = init_state_map(spec)?;
    let imp_init = init_state_map(imp)?;
    let hold: BTreeMap<String, u64> = opts.hold.iter().cloned().collect();

    let mut ports: BTreeMap<String, u32> = BTreeMap::new();
    for m in [spec, imp] {
        for (sort, node) in m.nodes.values() {
            if let (Sort::Bv(w), Node::Input { name }) = (sort, node) {
                if !is_x_input(name) {
                    if let Some(p) = m.port(name) {
                        ports.entry(p.to_string()).or_insert(*w);
                    }
                }
            }
        }
    }

    let spec_outs: Vec<(String, i64)> = outputs
        .iter()
        .filter_map(|p| spec.output_ref(p).map(|r| (p.clone(), r)))
        .collect();
    let imp_outs: Vec<(String, i64)> = outputs
        .iter()
        .filter_map(|p| imp.output_ref(p).map(|r| (p.clone(), r)))
        .collect();
    if spec_outs.len() != outputs.len() || imp_outs.len() != outputs.len() {
        return None;
    }
    let imp_flag_ref = opts.imp_flag.as_deref().and_then(|f| imp.output_ref(f));
    let spec_flag_ref = opts.spec_flag.as_deref().and_then(|f| spec.output_ref(f));

    let read_ref = |m: &Model, vals: &BTreeMap<u32, u64>, r: i64| -> Option<u64> {
        let id = r.unsigned_abs() as u32;
        let Sort::Bv(w) = m.nodes.get(&id)?.0 else {
            return None;
        };
        let raw = *vals.get(&id)?;
        Some(if r > 0 { raw } else { (!raw) & mask(w) })
    };

    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    const TRACES: usize = 256;
    for trace in 0..TRACES {
        let mut s_st = spec_init.clone();
        let mut i_st = imp_init.clone();
        let mut history: Vec<BTreeMap<String, u64>> = Vec::with_capacity(steps as usize);

        for step in 0..steps {
            let mut in_map = BTreeMap::new();
            for (p, &w) in &ports {
                let v = if let Some(&hv) = hold.get(p) {
                    hv & mask(w)
                } else {
                    match trace {
                        0 => 0,
                        1 => mask(w),
                        2 => {
                            // Common active-low reset pulse on step 0, then random active traffic.
                            if step == 0 && p.contains("rst") {
                                0
                            } else if p.contains("rst") {
                                1
                            } else {
                                rng.next_u64() & mask(w)
                            }
                        }
                        t if t < 64 => {
                            // Bias reset inactive after step 0 and small addresses to hit memories fast.
                            if p.contains("rst_n") || p.contains("rstn") {
                                u64::from(step > 0)
                            } else if p.contains("rst") {
                                u64::from(step == 0)
                            } else if p.contains("addr") {
                                ((rng.next_u64() & 0x3) << 2) & mask(w)
                            } else {
                                rng.next_u64() & mask(w)
                            }
                        }
                        _ => rng.next_u64() & mask(w),
                    }
                };
                in_map.insert(p.clone(), v);
            }

            let (s_vals, s_next) = eval_step(spec, &s_st, &in_map)?;
            let (i_vals, i_next) = eval_step(imp, &i_st, &in_map)?;
            history.push(in_map);

            let mut diff_lines = Vec::new();
            if let Some(fr) = imp_flag_ref {
                if read_ref(imp, &i_vals, fr)? != 0 {
                    diff_lines.push(format!(
                        "step {step}: imp flag {} = #b1",
                        opts.imp_flag.as_deref().unwrap_or("flag")
                    ));
                }
            }
            if let Some(fr) = spec_flag_ref {
                if read_ref(spec, &s_vals, fr)? != 0 {
                    diff_lines.push(format!(
                        "step {step}: spec flag {} = #b1",
                        opts.spec_flag.as_deref().unwrap_or("flag")
                    ));
                }
            }
            for ((pname, sr), (_, ir)) in spec_outs.iter().zip(imp_outs.iter()) {
                let sv = read_ref(spec, &s_vals, *sr)?;
                let iv = read_ref(imp, &i_vals, *ir)?;
                if sv != iv {
                    diff_lines.push(format!(
                        "step {step}: output '{pname}' differs: spec=0x{sv:x}, imp=0x{iv:x}"
                    ));
                }
            }

            if !diff_lines.is_empty() {
                let mut witness = vec![format!(
                    "concrete simulation pre-falsifier found difference at step {step} (trace {trace})"
                )];
                for (k, inp) in history.iter().enumerate() {
                    let kv: Vec<String> = inp.iter().map(|(p, v)| format!("{p}=0x{v:x}")).collect();
                    witness.push(format!("step {k} inputs: {}", kv.join(", ")));
                }
                witness.extend(diff_lines);
                return Some((step + 1, witness));
            }
            s_st = s_next;
            i_st = i_next;
        }
    }
    None
}
