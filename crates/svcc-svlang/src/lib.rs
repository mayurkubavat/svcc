//! Single adapter between `svcc` and the pinned `svlang` SDK (`svlang`, `svlang-model`,
//! `svlang-lint`).
//!
//! This is the only workspace crate whose manifest names an `svlang` crate. Every other crate
//! reaches `svlang` through the items below, so an `svlang` API change is absorbed here.
//!
//! - [`edition`]: table-driven IEEE 1364 / IEEE 1800 edition descriptors and [`edition::EditionPolicy`].
//! - [`source`]: simulator filelists (`-f`, `-F`, `-C`, `+incdir+`, `+define+`, `-timescale`, `-v`, `-y`, `+libext+`, `$VAR`).
//! - [`syntax`]: the parse/semantic types the SV front end walks directly (re-exported).
//! - `model` (feature `model`): the UVM/RAL design model the SV front end lifts (re-exported).
//! - `verify_emitted_sv` (feature `lint`): parse + semantic + `svlang-lint` gate for emitted SV.
//! - [`lower_sv_to_btor2_design`]: elaborate SV RTL into a word-level Btor2 transition system.

pub mod edition;

pub mod source {
    //! Simulator filelist parser (`-f`, `-F`, `-C`, `+incdir+`, `+define+`, `-timescale`, `-v`,
    //! `-y`, `+libext+`, `$VAR`) re-exported from `svlang::source`.

    pub use svlang::source::{
        Diagnostic, Dialect, Env, FileList, Item, Origin, ProcessEnv, Severity, UvmRequest,
    };

    /// Compiles a resolved [`FileList`] into an [`crate::syntax::Compilation`].
    pub fn compile_filelist(list: &FileList) -> Result<crate::syntax::Compilation, String> {
        if list.has_errors() {
            let errs: Vec<String> = list
                .diagnostics
                .iter()
                .filter(|d| d.severity == Severity::Error)
                .map(|d| format!("{}: {}", d.origin, d.message))
                .collect();
            return Err(errs.join("; "));
        }
        let args = list.to_compile_args();
        crate::syntax::Compilation::from_args(&args).map_err(|e| e.to_string())
    }
}

pub mod syntax {
    //! Parse, semantic and elaboration types used by `svcc-front-sv`.
    //!
    //! These are re-exported rather than wrapped: the front end walks the lossless CST
    //! ([`Tree`], [`NodeId`], [`SyntaxKind`]) node by node and reads elaborated symbols, so a
    //! wrapper would duplicate the whole `svlang` tree API.

    /// Constant evaluator for parameter values found in the CST.
    pub use svlang::semantic::oracle::TypeOracle;
    /// Structured macro invocation metadata captured by the preprocessor.
    pub use svlang::syntax::{MacroArg, MacroUse, Options as PreprocessorOptions, Origin};
    /// Root of a parsed + semantically analyzed compilation unit.
    pub use svlang::Compilation;
    /// Driver configuring files, filelists, defines, and include directories.
    pub use svlang::Driver;
    /// Elaborated design, read for parameterized RTL port and signal widths.
    pub use svlang::Elaborated;
    /// Diagnostic stage and severity, used to filter front-end parse errors.
    pub use svlang::{DiagnosticStage, Severity};
    /// Lossless CST walked for constraints, covergroups, SVA and RTL bodies.
    pub use svlang::{NodeId, SyntaxKind, Tree};

    /// Parses `source` as `filename` with `record_unknown_macro_uses` enabled so unexpanded
    /// `` `uvm_field_* `` and `` `uvm_*_utils `` invocations are captured in [`Tree::macro_uses`]
    /// with exact source spans and argument lists.
    pub fn compile_source_with_macro_uses(filename: &str, source: &str) -> Compilation {
        let opts = PreprocessorOptions {
            record_unknown_macro_uses: true,
            ..Default::default()
        };
        let tree = svlang::syntax::parse_source(source, filename, opts);
        Compilation::from_trees(vec![tree])
    }

    /// Validates `source` against `policy` per IEEE 1800-2023 §22.14 before parsing.
    pub fn validate_source_with_policy(
        source: &str,
        policy: crate::edition::EditionPolicy,
    ) -> Result<(), String> {
        policy.validate_source(source)
    }

    /// Validates `source` against `policy` and parses it with `record_unknown_macro_uses` enabled.
    pub fn compile_source_with_policy(
        filename: &str,
        source: &str,
        policy: crate::edition::EditionPolicy,
    ) -> Result<Compilation, String> {
        policy.validate_source(source)?;
        Ok(compile_source_with_macro_uses(filename, source))
    }

    /// Maps a preprocessor [`Origin`] to 1-based `(file_path, line, column)` in `tree`.
    pub fn origin_location(tree: &Tree, origin: Origin) -> (String, u32, u32) {
        let file = tree
            .files
            .get(origin.file as usize)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let src_len = tree
            .sources
            .get(origin.file as usize)
            .map_or(0, |s| s.len());
        let off = (origin.offset as usize).min(src_len) as u32;
        let starts = tree.line_starts(origin.file as usize);
        let line = starts.partition_point(|&s| s <= off).max(1);
        let col = off - starts[line - 1] + 1;
        (file, line as u32, col)
    }
}

pub mod elab {
    //! Elaborated design and bound-expression types used by the typed RTL (`hdl`) lowering in
    //! `svcc-front-sv`.
    //!
    //! Re-exported rather than wrapped: the lowering walks per-instance symbols and items and
    //! matches on every bound expression kind, so a wrapper would mirror the whole model.

    /// Subroutine formal extraction from a `FunctionDecl` CST node.
    pub use svlang::semantic::expr::extract_subroutine_formals;
    /// CST child (token or node), for statements whose shape depends on punctuation.
    pub use svlang::syntax::Child;
    /// IEEE 1800-2023 11.6 / 11.8 expression binder and its typed expression arena.
    pub use svlang::{
        BinaryOp, CVal, ExprArena, ExprBinder, ExprId, ExprKind, InsideItem, Loc, LocalBinding,
        LocalId, SysFunc, UnaryOp,
    };
    /// Elaborated instances, symbols and items.
    pub use svlang::{
        ElabItem, ElabItemKind, ElaboratedDesign, InstanceId, PortConn, PortDir, RtlType, SymbolId,
        SymbolKind,
    };

    /// Resolves a macro expansion site `(file, line)` from an elaborated [`Loc`], if any.
    pub fn resolve_loc_expansion(files: &[String], loc: Loc) -> Option<(String, u32)> {
        loc.expansion.map(|(fidx, line)| {
            let f = files.get(fidx as usize).cloned().unwrap_or_default();
            (f, line)
        })
    }
}

#[cfg(feature = "model")]
pub mod model {
    //! UVM/RAL design model used by `svcc-front-sv`.
    //!
    //! Re-exported rather than wrapped: the front end matches on [`UvmKind`] and [`PhaseKind`]
    //! and reads the model's class, property and RAL records field by field.

    /// Extracts `uvm_reg` / `uvm_reg_block` maps from parsed trees.
    pub use svlang_model::ral::extract_ral_blocks;
    /// Class-level UVM design model built from a [`crate::syntax::Compilation`].
    pub use svlang_model::{Design, MacroUse, PhaseKind, UvmKind};
}

/// Why emitted SystemVerilog failed `verify_emitted_sv`.
#[cfg(feature = "lint")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmittedSvError {
    /// A parser, preprocessor or semantic error from `svlang`.
    Diagnostic { line: u32, message: String },
    /// An error-severity finding from the `svlang-lint` `formal-ready` rule set.
    Lint {
        rule: &'static str,
        line: u32,
        message: String,
    },
}

/// Checks SystemVerilog text emitted by `svcc-emit-sv`.
///
/// Stages 1-2: `svlang` parse + semantic errors (unknown `uvm_` macros are ignored, and semantic
/// errors are ignored when `has_uvm_classes` is set). Stage 3: the in-memory `svlang-lint`
/// `formal-ready` gate (`SV-CMP-001` is skipped when `has_uvm_classes` is set). Returns the
/// first error found.
#[cfg(feature = "lint")]
pub fn verify_emitted_sv(
    filename: &str,
    sv_text: &str,
    has_uvm_classes: bool,
) -> Result<(), EmittedSvError> {
    use svlang::{Compilation, DiagnosticStage, Severity};

    let comp = Compilation::from_source(filename, sv_text);
    let errs: Vec<_> = comp
        .diagnostics()
        .into_iter()
        .filter(|d| {
            if d.severity != Severity::Error {
                return false;
            }
            match d.stage {
                DiagnosticStage::Parser => true,
                DiagnosticStage::Preprocessor => {
                    !d.message.contains("unknown macro or directive `uvm_")
                }
                DiagnosticStage::Semantic => !has_uvm_classes,
                _ => false,
            }
        })
        .collect();
    if !errs.is_empty() {
        return Err(EmittedSvError::Diagnostic {
            line: errs[0].line,
            message: errs[0].message.clone(),
        });
    }

    // Stage 3: In-memory `svlang-lint` semantic & formal-ready quality gate
    let design = svlang_model::Design::from_sv(comp.design());
    let session = svlang_lint::Session::new();
    if let Ok(keep) = svlang_lint::rule_selection(Some("formal-ready"), false) {
        let (files, findings) = session.lint_all(&design, comp.trees(), |id| {
            keep(id) && !(has_uvm_classes && id == "SV-CMP-001")
        });
        if let Some(err_f) = findings
            .iter()
            .find(|f| f.severity == svlang_lint::Severity::Error)
        {
            let (_, ln, _) = err_f.position_in(&files);
            return Err(EmittedSvError::Lint {
                rule: err_f.rule,
                line: ln,
                message: err_f.message.clone(),
            });
        }
    }
    Ok(())
}

/// Why [`lower_sv_to_btor2_design`] failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Btor2Error {
    /// Netlist lowering was unsupported or failed; one rendered diagnostic per entry.
    Netlist(Vec<String>),
    /// The Btor2 writer failed; the writer error rendered with `{:?}`.
    Write(String),
}

/// A design as a Btor2 transition system, with where to find its output ports in it.
#[derive(Clone, Debug)]
pub struct Btor2Design {
    pub btor2: String,
    /// `(port name, Btor2 symbol)` for every top-level output. The symbol names an `output`
    /// line, or the `state` or `input` line the port is a plain copy of.
    pub outputs: Vec<(String, String)>,
    /// Model steps per clock cycle (2 when the design uses both edges of its clock).
    pub steps_per_cycle: u32,
    /// Declared root clocks `(input_name, half_period, phase)` when multi-clock/computed-clock
    /// modelling was needed.
    pub clocks: Vec<(String, u32, u32)>,
}

/// Parses `sv_source`, lowers module `top` to an `svlang` netlist with default settings,
/// and writes it as a word-level Btor2 transition system (without compiling user SV `assume`/
/// `assert` properties into Btor2 constraints, so equivalence checking cannot be made vacuous).
pub fn lower_sv_to_btor2_design(
    sv_source: &str,
    filename: &str,
    top: &str,
) -> Result<Btor2Design, Btor2Error> {
    let tree = svlang::syntax::parse_source(sv_source, filename, Default::default());
    lower_trees_to_btor2_design(&[tree], top, &[], &[])
}

/// Like [`lower_sv_to_btor2_design`], with explicit declared clock waveforms `(input, half_period, phase)`.
pub fn lower_sv_to_btor2_design_with_clocks(
    sv_source: &str,
    filename: &str,
    top: &str,
    clocks: &[(String, u32, u32)],
) -> Result<Btor2Design, Btor2Error> {
    let tree = svlang::syntax::parse_source(sv_source, filename, Default::default());
    lower_trees_to_btor2_design(&[tree], top, &[], clocks)
}

/// As [`lower_sv_to_btor2_design`], for a multi-file design given as command-line style
/// arguments (source files, `-f`, `+incdir+`, `+define+`, `-G name=value`). Any `-top` in
/// `args` is ignored; `top` names the module to lower.
pub fn lower_sv_args_to_btor2_design(
    args: &[String],
    top: &str,
) -> Result<Btor2Design, Btor2Error> {
    let comp = svlang::Compilation::from_args(args)
        .map_err(|e| Btor2Error::Netlist(vec![e.to_string()]))?;
    lower_trees_to_btor2_design(comp.trees(), top, comp.params(), &[])
}

fn collect_root_clock_inputs(nl: &svlang::netlist::Netlist) -> Vec<String> {
    use std::collections::{BTreeSet, VecDeque};
    use svlang::netlist::{ValueId, ValueKind};

    let mut queue: VecDeque<ValueId> = VecDeque::new();
    let mut visited: BTreeSet<u32> = BTreeSet::new();
    let mut input_indices: BTreeSet<usize> = BTreeSet::new();

    for s in &nl.states {
        if let Some(c) = s.clock {
            queue.push_back(c.signal);
        }
    }
    for m in &nl.memories {
        for w in &m.writes {
            if let Some(c) = w.clock {
                queue.push_back(c.signal);
            }
        }
    }
    while let Some(vid) = queue.pop_front() {
        if !visited.insert(vid.0) {
            continue;
        }
        match &nl.value(vid).kind {
            ValueKind::Input(idx) => {
                if nl.inputs[*idx].width == 1 {
                    input_indices.insert(*idx);
                }
            }
            ValueKind::Op { args, .. } => {
                for &a in args {
                    queue.push_back(a);
                }
            }
            ValueKind::StateOut(sid) => {
                let st = &nl.states[sid.0 as usize];
                if let Some(c) = st.clock {
                    queue.push_back(c.signal);
                }
                if let Some(le) = st.latch_enable {
                    queue.push_back(le);
                }
            }
            _ => {}
        }
    }
    input_indices
        .into_iter()
        .map(|i| nl.inputs[i].name.clone())
        .collect()
}

fn cone_is_two_state_under_2state_inputs(
    nl: &svlang::netlist::Netlist,
    root: svlang::netlist::ValueId,
) -> bool {
    use std::collections::{BTreeSet, VecDeque};
    use svlang::netlist::{NetOp, ValueId, ValueKind};

    let mut queue: VecDeque<ValueId> = VecDeque::new();
    let mut visited: BTreeSet<u32> = BTreeSet::new();
    queue.push_back(root);
    while let Some(vid) = queue.pop_front() {
        if !visited.insert(vid.0) {
            continue;
        }
        match &nl.value(vid).kind {
            ValueKind::Input(_) => {}
            ValueKind::Const(cv) => {
                if !cv.known() {
                    return false;
                }
            }
            ValueKind::StateOut(sid) => {
                let st = &nl.states[sid.0 as usize];
                if st.four_state {
                    let Some(init) = &st.init else {
                        return false;
                    };
                    if !init.known() {
                        return false;
                    }
                    queue.push_back(st.next);
                    if let Some(en) = st.latch_enable {
                        queue.push_back(en);
                    }
                }
            }
            ValueKind::Op { op, args } => {
                if matches!(
                    op,
                    NetOp::UDiv
                        | NetOp::SDiv
                        | NetOp::UMod
                        | NetOp::SMod
                        | NetOp::Pow
                        | NetOp::WildEq { .. }
                        | NetOp::WildNeq { .. }
                        | NetOp::IsUnknown
                        | NetOp::CaseEq
                        | NetOp::CaseNeq
                ) {
                    return false;
                }
                for &a in args {
                    queue.push_back(a);
                }
            }
            _ => return false,
        }
    }
    true
}

fn lower_two_state_case_eq(nl: &mut svlang::netlist::Netlist) {
    use svlang::netlist::{NetOp, ValueId, ValueKind};

    let mut rewrites: Vec<(usize, NetOp)> = Vec::new();
    for (idx, v) in nl.values.iter().enumerate() {
        if let ValueKind::Op {
            op: op @ (NetOp::CaseEq | NetOp::CaseNeq),
            args,
        } = &v.kind
        {
            if args.len() == 2
                && cone_is_two_state_under_2state_inputs(nl, args[0])
                && cone_is_two_state_under_2state_inputs(nl, args[1])
            {
                let replacement = if matches!(op, NetOp::CaseEq) {
                    NetOp::Eq
                } else {
                    NetOp::Neq
                };
                rewrites.push((idx, replacement));
            }
        }
    }
    let _ = ValueId(0);
    for (idx, new_op) in rewrites {
        if let ValueKind::Op { op, .. } = &mut nl.values[idx].kind {
            *op = new_op;
        }
    }
}

fn lower_trees_to_btor2_design(
    trees: &[svlang::syntax::Tree],
    top: &str,
    params: &[(String, String)],
    explicit_clocks: &[(String, u32, u32)],
) -> Result<Btor2Design, Btor2Error> {
    use svlang::netlist::{lower_trees, LowerConfig, LowerOutcome, TraceSignal, ValueKind};

    let mut netlist = match lower_trees(trees, &[top.to_string()], params, &LowerConfig::default())
    {
        LowerOutcome::Lowered(nl) => nl,
        LowerOutcome::Unsupported(ds) | LowerOutcome::Error(ds) => {
            return Err(Btor2Error::Netlist(
                ds.iter().map(ToString::to_string).collect(),
            ));
        }
    };
    // Strip immediate `assume`/`assert`/`cover` checks and concurrent SVA properties before
    // Btor2 emission: user SV `assume` / `assume property` statements would otherwise become
    // Btor2 `constraint` lines on `spec` only (while `hdl_lower` skips assumptions on `imp`),
    // allowing unsatisfiable or over-constraining assumptions to make equivalence proofs
    // vacuously `UNSAT`. Only clock-wave constraints from `svlang::btor2` belong in SEC.
    netlist.checks.clear();
    netlist.properties.clear();
    lower_two_state_case_eq(&mut netlist);
    let mut outputs = Vec::new();
    let mut extra = Vec::new();
    for o in &netlist.outputs {
        let full = format!("{top}.{}", o.name);
        let symbol = match &netlist.value(o.value).kind {
            ValueKind::Input(i) => format!("{top}.{}", netlist.inputs[*i].name),
            ValueKind::StateOut(s) if netlist.states[s.0 as usize].latch_enable.is_none() => {
                netlist.states[s.0 as usize].name.clone()
            }
            _ => {
                if !netlist
                    .traces
                    .iter()
                    .any(|t| t.name == full && t.value == o.value)
                {
                    extra.push(TraceSignal {
                        name: full.clone(),
                        width: o.width,
                        signed: o.signed,
                        four_state: o.four_state,
                        value: o.value,
                        loc: o.loc,
                    });
                }
                full
            }
        };
        outputs.push((o.name.clone(), symbol));
    }
    netlist
        .traces
        .retain(|t| !extra.iter().any(|e| e.name == t.name));
    netlist.traces.extend(extra);
    let mut opts = svlang::btor2::Options::default();
    opts.both_edges = true;
    opts.trace_outputs = true;
    opts.clocks = explicit_clocks
        .iter()
        .map(|(input, half_period, phase)| svlang::btor2::Clock {
            input: input.clone(),
            half_period: *half_period,
            phase: *phase,
        })
        .collect();

    let (model, used_clocks) = match svlang::btor2::write(&netlist, &opts) {
        Ok(m) => (m, explicit_clocks.to_vec()),
        Err(svlang::btor2::Fail::Rejected(reason)) if explicit_clocks.is_empty() => {
            let roots = collect_root_clock_inputs(&netlist);
            if roots.is_empty() || !reason.to_ascii_lowercase().contains("clock") {
                return Err(Btor2Error::Write(format!("Rejected({reason:?})")));
            }
            let auto_clocks: Vec<(String, u32, u32)> = roots
                .into_iter()
                .enumerate()
                .map(|(idx, name)| (name, (idx as u32) + 1, 0))
                .collect();
            opts.clocks = auto_clocks
                .iter()
                .map(|(input, half_period, phase)| svlang::btor2::Clock {
                    input: input.clone(),
                    half_period: *half_period,
                    phase: *phase,
                })
                .collect();
            let m = svlang::btor2::write(&netlist, &opts)
                .map_err(|e| Btor2Error::Write(format!("{e:?}")))?;
            (m, auto_clocks)
        }
        Err(e) => return Err(Btor2Error::Write(format!("{e:?}"))),
    };
    Ok(Btor2Design {
        btor2: model.btor2,
        outputs,
        steps_per_cycle: model.steps_per_cycle,
        clocks: used_clocks,
    })
}
