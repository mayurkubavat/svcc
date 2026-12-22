//! Synthesizable SystemVerilog -> typed `svcc_ir::hdl` design lowering.
//!
//! Works on `svlang`'s elaborated design (parameters and generate constructs resolved, one
//! [`Instance`] per elaborated instance) and binds every expression with `svlang`'s
//! IEEE 1800-2023 11.6 / 11.8 [`ExprBinder`], so widths, signedness and all implicit
//! conversions come from the front end instead of being re-derived from text.
//!
//! The lowering is fail-closed: a construct it does not understand is an error with a
//! source location, never a silent omission. The few things skipped on purpose
//! (assertions, `initial` blocks, report tasks) are listed in [`hdl::Design::notes`].

use std::collections::{BTreeMap, HashMap, HashSet};

use svcc_ir::hdl::{
    self, BinOp, CaseArm, Conn, Dir, Edge, Expr, LocalVar, LvBase, LvSel, Lval, Pat, ProcKind,
    Process, Stmt, Ty, UnOp,
};
use svcc_ir::SvccError;
use svcc_svlang::edition::EditionPolicy;
use svcc_svlang::elab::{
    extract_subroutine_formals, resolve_loc_expansion, BinaryOp, CVal, Child, ElabItem,
    ElabItemKind, ElaboratedDesign, ExprArena, ExprBinder, ExprId, ExprKind, InsideItem,
    InstanceId, Loc, LocalBinding, LocalId, PortDir, RtlType, SymbolId, SymbolKind, SysFunc,
    UnaryOp,
};
use svcc_svlang::source::{
    compile_filelist, Dialect, Env, FileList, ProcessEnv, Severity as FileListSeverity,
};
use svcc_svlang::syntax::{Compilation, NodeId, Severity, SyntaxKind, Tree};

const STAGE: &str = "svcc-front-sv/hdl";
/// Errors reported by `svlang` itself (parse, semantic, elaboration) before lowering starts.
const FRONT_STAGE: &str = "svcc-front-sv/svlang";

/// Parses, elaborates and lowers SystemVerilog RTL source into a typed [`hdl::Design`].
///
/// `tops` selects the top modules; when empty, `svlang` picks every uninstantiated module.
pub fn lower_hdl_design(
    filename: &str,
    source: &str,
    tops: &[String],
) -> Result<hdl::Design, SvccError> {
    lower_hdl_design_with_policy(filename, source, tops, EditionPolicy::all())
}

/// Like [`lower_hdl_design`], enforcing an explicit IEEE 1364 / IEEE 1800 [`EditionPolicy`].
pub fn lower_hdl_design_with_policy(
    filename: &str,
    source: &str,
    tops: &[String],
    policy: EditionPolicy,
) -> Result<hdl::Design, SvccError> {
    policy
        .validate_source(source)
        .map_err(|msg| SvccError::new("svcc-front-sv/edition", format!("{filename}: {msg}")))?;
    let comp = if tops.is_empty() {
        Compilation::from_source(filename, source)
    } else {
        let trees = Compilation::from_source(filename, source).into_trees();
        Compilation::from_trees_with_tops(trees, tops.to_vec())
    };
    let (diags, elab) = comp.check();
    let errs: Vec<String> = diags
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| format!("{}:{}:{}: {}", d.file, d.line, d.column, d.message))
        .collect();
    if !errs.is_empty() {
        return Err(SvccError::new(FRONT_STAGE, join_errs(&errs)));
    }
    lower_elaborated(comp.trees(), &elab.design)
}

/// Parses simulator CLI / filelist arguments (`-f`, `-F`, `-C`, `+incdir+`, `+define+`,
/// `-timescale`, `-v`, `-y`, `+libext+`, `-G`, `-top`, `$VAR` expansion) using
/// [`svcc_svlang::source::FileList`].
pub fn parse_filelist_args(args: &[String]) -> Result<FileList, SvccError> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    parse_filelist_args_with_env(args, &cwd, &ProcessEnv)
}

/// Parses simulator CLI / filelist arguments relative to `cwd` using custom `env` variables.
pub fn parse_filelist_args_with_env(
    args: &[String],
    cwd: &std::path::Path,
    env: &dyn Env,
) -> Result<FileList, SvccError> {
    let filtered = args
        .iter()
        .map(String::as_str)
        .filter(|&a| a != "--single-unit" && a != "--separate-units");
    let list = FileList::read_args(filtered, cwd, Dialect::Any, env);
    if let Some(o) = list.ignored.iter().find(|o| o.value.starts_with("--")) {
        return Err(SvccError::new(
            STAGE,
            format!("{}: unknown command line argument '{}'", o.origin, o.value),
        ));
    }
    let errs: Vec<String> = list
        .diagnostics
        .iter()
        .filter(|d| d.severity == FileListSeverity::Error)
        .map(|d| format!("{}: {}", d.origin, d.message))
        .collect();
    if !errs.is_empty() {
        return Err(SvccError::new(STAGE, join_errs(&errs)));
    }
    Ok(list)
}

/// Elaborates and lowers a parsed [`FileList`] into a typed [`hdl::Design`].
pub fn lower_hdl_from_filelist(list: &FileList) -> Result<hdl::Design, SvccError> {
    let comp = compile_filelist(list).map_err(|e| SvccError::new(STAGE, e))?;
    let (diags, elab) = comp.check();
    let errs: Vec<String> = diags
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| format!("{}:{}:{}: {}", d.file, d.line, d.column, d.message))
        .collect();
    if !errs.is_empty() {
        return Err(SvccError::new(FRONT_STAGE, join_errs(&errs)));
    }
    lower_elaborated(comp.trees(), &elab.design)
}

/// As [`lower_hdl_design`], for a design given as command-line style arguments: source files,
/// `-f` / `-F` filelists, `-C <dir>`, `+incdir+<dir>`, `+define+<name>[=<value>]`, `-timescale`,
/// `-v`, `-y`, `+libext+`, `$VAR` expansion, `-G <name>=<value>`, and `-top <module>`.
pub fn lower_hdl_from_args(args: &[String]) -> Result<hdl::Design, SvccError> {
    let _list = parse_filelist_args(args)?;
    let comp = Compilation::from_args(args).map_err(|e| SvccError::new(STAGE, e.to_string()))?;
    let (diags, elab) = comp.check();
    let errs: Vec<String> = diags
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| format!("{}:{}:{}: {}", d.file, d.line, d.column, d.message))
        .collect();
    if !errs.is_empty() {
        return Err(SvccError::new(FRONT_STAGE, join_errs(&errs)));
    }
    lower_elaborated(comp.trees(), &elab.design)
}

/// Lowers an already elaborated design.
pub fn lower_elaborated(
    trees: &[Tree],
    design: &ElaboratedDesign,
) -> Result<hdl::Design, SvccError> {
    let mut lw = Lowerer {
        trees,
        design,
        errs: Vec::new(),
        notes: Vec::new(),
        out: Vec::new(),
        spec_by_key: HashMap::new(),
        used_module_names: HashSet::new(),
        next_local: 0,
        m: ModState::default(),
        pass_through: HashMap::new(),
        clock_ins: HashMap::new(),
        reg_outs: HashMap::new(),
        clock_fns: HashMap::new(),
        comb_deps: HashMap::new(),
        cg_variants: HashMap::new(),
        variant_why: HashMap::new(),
        def_member_roots: HashMap::new(),
    };
    let mut tops = Vec::new();
    for &t in &design.tops {
        let inst = design.instance(t);
        if inst.is_interface || inst.is_checker {
            continue;
        }
        if let Some(name) = lw.lower_instance(t) {
            tops.push(name);
        }
    }
    if !lw.errs.is_empty() {
        return Err(SvccError::new(STAGE, join_errs(&lw.errs)));
    }
    if tops.is_empty() {
        return Err(SvccError::new(STAGE, "no module found to convert"));
    }
    lw.notes.sort();
    lw.notes.dedup();
    Ok(hdl::Design {
        modules: lw.out,
        tops,
        notes: lw.notes,
    })
}

fn join_errs(errs: &[String]) -> String {
    let mut s = errs
        .iter()
        .take(25)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n  ");
    if errs.len() > 25 {
        s.push_str(&format!("\n  ... and {} more", errs.len() - 25));
    }
    s
}

#[derive(Clone)]
struct SigInfo {
    ty: Ty,
    scalar: bool,
    dims: Vec<u32>,
    dim_bounds: Vec<(i128, i128)>,
    is_input: bool,
}

#[derive(Default)]
struct ModState {
    sym_names: HashMap<SymbolId, String>,
    sigs: BTreeMap<String, SigInfo>,
    used: HashSet<String>,
    ports: Vec<hdl::Port>,
    signals: Vec<hdl::Signal>,
    functions: Vec<hdl::Function>,
    processes: Vec<Process>,
    instances: Vec<hdl::Instance>,
    func_names: HashMap<(usize, NodeId, String), String>,
    func_stack: Vec<(usize, NodeId, String)>,
    /// Helper signals created for edges on expressions, by expression.
    edge_glue: HashMap<String, String>,
    /// Scalarize unpacked struct module variables: `(SymbolId, field_path) -> signal name`.
    unpacked_structs: HashMap<(SymbolId, Vec<String>), String>,
    /// The module is a top of the design: its ports are the design's interface.
    is_top: bool,
}

impl ModState {
    fn unique(&mut self, base: &str) -> String {
        let base = sanitize(base);
        if self.used.insert(base.clone()) {
            return base;
        }
        let mut n = 1;
        loop {
            let cand = format!("{base}_{n}");
            if self.used.insert(cand.clone()) {
                return cand;
            }
            n += 1;
        }
    }
}

fn sanitize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' => out.push(ch),
            '.' => out.push_str("__"),
            '[' => out.push('_'),
            ']' => {}
            _ => out.push('_'),
        }
    }
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() {
        out.insert(0, '_');
    }
    out
}

/// Lowering context of one process or function body.
#[derive(Clone)]
struct Ctx {
    inst: InstanceId,
    prefix: String,
    gen_consts: Vec<(String, CVal)>,
    /// Visible local bindings; later entries shadow earlier ones.
    locals: Vec<(String, LocalBinding)>,
    local_names: HashMap<u32, (String, Ty)>,
    /// Explicit `static` procedural locals promoted to module-level signals (`LocalId.0 -> (sig_name, ty)`).
    static_local_sigs: HashMap<u32, (String, Ty)>,
    /// Scalarized local unpacked struct fields (`(LocalId.0, field_path) -> (local_name, ty)`).
    local_unpacked_structs: HashMap<(u32, Vec<String>), (String, Ty)>,
    /// Read-only `foreach` index variables (`LocalId.0`) that cannot be assigned inside the loop body.
    readonly_locals: HashSet<u32>,
    /// True while lowering the `for (...)` loop initializer (where `int i = 0` is implicitly automatic).
    in_for_init: bool,
    decls: Vec<LocalVar>,
    used: HashSet<String>,
    /// Return type when lowering a function body.
    func_ret: Option<Ty>,
    allow_nba: bool,
}

impl Ctx {
    fn new(inst: InstanceId, prefix: &str, gen_consts: &[(String, CVal)]) -> Self {
        Ctx {
            inst,
            prefix: prefix.to_string(),
            gen_consts: gen_consts.to_vec(),
            locals: Vec::new(),
            local_names: HashMap::new(),
            static_local_sigs: HashMap::new(),
            local_unpacked_structs: HashMap::new(),
            readonly_locals: HashSet::new(),
            in_for_init: false,
            decls: Vec::new(),
            used: HashSet::new(),
            func_ret: None,
            allow_nba: false,
        }
    }
}

struct Lowerer<'a> {
    trees: &'a [Tree],
    design: &'a ElaboratedDesign,
    errs: Vec<String>,
    notes: Vec<String>,
    out: Vec<hdl::Module>,
    spec_by_key: HashMap<String, String>,
    used_module_names: HashSet<String>,
    next_local: u32,
    m: ModState,
    /// Per module: output ports that are plain copies of an input port.
    pass_through: HashMap<String, HashMap<String, String>>,
    /// Per module: input ports that clock a register, here or in an instance below.
    clock_ins: HashMap<String, HashSet<String>>,
    /// Per module: output ports driven directly by a register (nonblocking assignments in an
    /// edge-triggered block). Only these, and input ports, may clock a register in a parent.
    reg_outs: HashMap<String, HashSet<String>>,
    /// Per module: for each output port, the input ports it depends on through combinational
    /// logic. A missing entry means unknown.
    comb_deps: HashMap<String, HashMap<String, HashSet<String>>>,
    /// Per module: output ports that carry a clock derived from an input clock by gating
    /// cells, buffers and inverters.
    clock_fns: HashMap<String, HashMap<String, ClockFn>>,
    /// Variants of modules for derived clock ports: (module, port, inverted, gated) ->
    /// (variant, enable port).
    cg_variants: HashMap<VariantKey, Option<(String, Option<String>)>>,
    /// Why a clock variant could not be made: (module, port) -> reason.
    variant_why: HashMap<(String, String), String>,
    /// Per module definition node: leading identifier tokens of `MemberExpr`s in its body,
    /// used to detect upward cross-hierarchy parameter/localparam references in `spec_by_key`.
    def_member_roots: HashMap<(usize, NodeId), HashSet<String>>,
}

/// A clock variant of a module: (module, clock port, inverted, gated).
type VariantKey = (String, String, bool, bool);

fn ity(t: &RtlType) -> Option<Ty> {
    t.integral_shape().map(|(w, s, _)| Ty::new(w, s))
}

/// Flattens a non-union unpacked struct type into leaf `(field_path, rtl_type, ty)` entries.
fn flatten_unpacked_struct(rty: &RtlType) -> Option<Vec<(Vec<String>, RtlType, Ty)>> {
    fn walk(
        rty: &RtlType,
        prefix: &mut Vec<String>,
        out: &mut Vec<(Vec<String>, RtlType, Ty)>,
    ) -> bool {
        match rty {
            RtlType::UnpackedStruct {
                is_union: false,
                fields,
                ..
            } if !fields.is_empty() => {
                for (fname, fty) in fields {
                    prefix.push(fname.clone());
                    let ok = if matches!(
                        fty,
                        RtlType::UnpackedStruct {
                            is_union: false,
                            ..
                        }
                    ) {
                        walk(fty, prefix, out)
                    } else if let Some(ty) = ity(fty) {
                        out.push((prefix.clone(), fty.clone(), ty));
                        true
                    } else {
                        false
                    };
                    prefix.pop();
                    if !ok {
                        return false;
                    }
                }
                true
            }
            _ => false,
        }
    }
    let mut out = Vec::new();
    let mut prefix = Vec::new();
    if walk(rty, &mut prefix, &mut out) && !out.is_empty() {
        Some(out)
    } else {
        None
    }
}

fn own_toks(t: &Tree, node: NodeId) -> Vec<&str> {
    t.node(node)
        .children
        .iter()
        .filter_map(|c| match *c {
            Child::Token(i) if !t.tokens[i as usize].kind.is_trivia() => {
                Some(&*t.tokens[i as usize].text)
            }
            _ => None,
        })
        .collect()
}

fn const_words(cv: &CVal, w: u32) -> Vec<u64> {
    let n = w.div_ceil(64).max(1);
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n {
        let v = cv.v.bits(64 * i, 64).low_i128() as u64;
        let u = cv.u.bits(64 * i, 64).low_i128() as u64;
        let mut word = v & !u;
        let top = w - 64 * i;
        if top < 64 {
            word &= (1u64 << top) - 1;
        }
        out.push(word);
    }
    out
}

fn unknown_words(cv: &CVal, w: u32) -> Vec<u64> {
    let n = w.div_ceil(64).max(1);
    (0..n)
        .map(|i| {
            let mut u = cv.u.bits(64 * i, 64).low_i128() as u64;
            let top = w - 64 * i;
            if top < 64 {
                u &= (1u64 << top) - 1;
            }
            u
        })
        .collect()
}

fn z_words(cv: &CVal, w: u32) -> Vec<u64> {
    // At unknown bits the value bit is 0 for x and 1 for z.
    let n = w.div_ceil(64).max(1);
    (0..n)
        .map(|i| {
            let v = cv.v.bits(64 * i, 64).low_i128() as u64;
            let u = cv.u.bits(64 * i, 64).low_i128() as u64;
            let mut z = v & u;
            let top = w - 64 * i;
            if top < 64 {
                z &= (1u64 << top) - 1;
            }
            z
        })
        .collect()
}

fn ones_words(w: u32) -> Vec<u64> {
    let n = w.div_ceil(64).max(1);
    (0..n)
        .map(|i| {
            let top = w - 64 * i;
            if top < 64 {
                (1u64 << top) - 1
            } else {
                u64::MAX
            }
        })
        .collect()
}

fn const_expr(cv: &CVal, ty: Ty) -> Expr {
    let cv2;
    let cv = if cv.w != ty.w {
        cv2 = cv.cast(ty.w, cv.s);
        &cv2
    } else {
        cv
    };
    Expr::Const {
        ty,
        words: const_words(cv, ty.w),
    }
}

fn get_bit(words: &[u64], i: u32) -> bool {
    words
        .get((i / 64) as usize)
        .is_some_and(|w| (w >> (i % 64)) & 1 == 1)
}

fn set_bit(words: &mut [u64], i: u32) {
    words[(i / 64) as usize] |= 1u64 << (i % 64);
}

/// SystemVerilog assignment-like conversion of `e` to type `to`: extend by the signedness of
/// the source, or truncate, then reinterpret the sign.
fn coerce(e: Expr, to: Ty) -> Expr {
    let from = e.ty();
    if from == to {
        return e;
    }
    if let Expr::Const { words, .. } = &e {
        let mut out = vec![0u64; to.w.div_ceil(64) as usize];
        let neg = from.s && get_bit(words, from.w - 1);
        for i in 0..to.w {
            let b = if i < from.w { get_bit(words, i) } else { neg };
            if b {
                set_bit(&mut out, i);
            }
        }
        return Expr::Const { ty: to, words: out };
    }
    let mut x = e;
    if from.w != to.w {
        x = Expr::Resize {
            arg: Box::new(x),
            ty: Ty::new(to.w, from.s),
        };
    }
    if x.ty().s != to.s {
        x = Expr::Cast {
            arg: Box::new(x),
            ty: to,
        };
    }
    x
}

/// Context-determined coercion per IEEE 1800-2023 §11.8.2: when widening a signed operand into
/// an unsigned context, reinterpret as unsigned first so extension zero-fills instead of
/// sign-extending.
fn coerce_ctx(e: Expr, to: Ty) -> Expr {
    let from = e.ty();
    if from == to {
        return e;
    }
    if to.w > from.w && !to.s && from.s {
        let u_from = coerce(e, Ty::new(from.w, false));
        return coerce(u_from, to);
    }
    coerce(e, to)
}

fn truth(e: Expr) -> Expr {
    let t = e.ty();
    if t.w == 1 {
        coerce(e, Ty::BIT)
    } else {
        Expr::Unary {
            op: UnOp::RedOr,
            arg: Box::new(e),
            ty: Ty::BIT,
        }
    }
}

fn lnot(e: Expr) -> Expr {
    Expr::Unary {
        op: UnOp::LogNot,
        arg: Box::new(e),
        ty: Ty::BIT,
    }
}

fn bin(op: BinOp, l: Expr, r: Expr, ty: Ty) -> Expr {
    Expr::Binary {
        op,
        lhs: Box::new(l),
        rhs: Box::new(r),
        ty,
    }
}

/// Signed integer type wide enough for index arithmetic on `e`.
fn index_ty(e: &Expr) -> Ty {
    if e.ty().w < 32 {
        Ty::INT
    } else {
        Ty::new(64, true)
    }
}

fn add_dyn(a: Option<Expr>, b: Option<Expr>) -> Option<Expr> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some(a), Some(b)) => {
            let ty = if a.ty().w < 32 && b.ty().w < 32 {
                Ty::INT
            } else {
                Ty::new(64, true)
            };
            Some(bin(BinOp::Add, coerce(a, ty), coerce(b, ty), ty))
        }
    }
}

/// Base root of a scalarized unpacked struct variable (module signal or process local).
#[derive(Clone)]
enum UnpackedRoot {
    Sym(SymbolId),
    Local(u32),
}

fn contains_pow_expr(t: &Tree, node: NodeId) -> bool {
    if t.kind(node) == SyntaxKind::BinaryExpr && own_toks(t, node).first() == Some(&"**") {
        return true;
    }
    t.children(node).any(|c| contains_pow_expr(t, c))
}

fn expr_kids_of(t: &Tree, node: NodeId) -> Vec<NodeId> {
    t.children(node)
        .filter(|&c| !matches!(t.kind(c), SyntaxKind::Attribute | SyntaxKind::StmtLabel))
        .collect()
}

/// Position of a selected slice inside its base.
struct Pos {
    lo: u32,
    lo_dyn: Option<Expr>,
}

impl<'a> Lowerer<'a> {
    fn macro_exp(&self, loc: Loc) -> Option<(String, u32)> {
        resolve_loc_expansion(&self.design.files, loc)
    }

    fn err(&mut self, loc: Loc, msg: impl AsRef<str>) {
        let file = self
            .design
            .files
            .get(loc.file as usize)
            .cloned()
            .unwrap_or_default();
        self.errs.push(format!(
            "{}:{}:{}: {}",
            file,
            loc.line,
            loc.column,
            msg.as_ref()
        ));
    }

    fn note(&mut self, loc: Loc, msg: impl AsRef<str>) {
        let file = self
            .design
            .files
            .get(loc.file as usize)
            .cloned()
            .unwrap_or_default();
        self.notes
            .push(format!("{}:{}: {}", file, loc.line, msg.as_ref()));
    }

    /// Runs `f` with an expression binder scoped to `ctx`, collecting its diagnostics.
    fn with_binder<R>(
        &mut self,
        ctx: &Ctx,
        arena: &mut ExprArena,
        f: impl FnOnce(&mut ExprBinder) -> R,
    ) -> R {
        let (res, diags) = {
            let mut b = ExprBinder::new(
                self.trees,
                self.design,
                ctx.inst,
                &ctx.prefix,
                &ctx.gen_consts,
                arena,
            );
            for (n, l) in &ctx.locals {
                b.insert_local(n.clone(), l.clone());
            }
            let r = f(&mut b);
            (r, std::mem::take(&mut b.diags))
        };
        for d in diags {
            self.err(d.loc, d.message);
        }
        res
    }

    fn node_loc(&mut self, ctx: &Ctx, tree: usize, node: NodeId) -> Loc {
        let mut arena = ExprArena::new();
        self.with_binder(ctx, &mut arena, |b| b.loc_of(tree, node))
    }

    // ------------------------------------------------------------------
    // Modules
    // ------------------------------------------------------------------

    fn def_member_roots_of(&mut self, def_node: (usize, NodeId)) -> HashSet<String> {
        if let Some(cached) = self.def_member_roots.get(&def_node) {
            return cached.clone();
        }
        let mut roots = HashSet::new();
        if let Some(tree) = self.trees.get(def_node.0) {
            let mut stack = vec![def_node.1];
            while let Some(n) = stack.pop() {
                if tree.kind(n) == SyntaxKind::MemberExpr {
                    let mut cur = tree.children(n).next();
                    while let Some(c) = cur {
                        match tree.kind(c) {
                            SyntaxKind::NameExpr => {
                                let raw_owned = tree.bare_text(c);
                                let raw = raw_owned.trim();
                                let clean = raw.strip_prefix('\\').unwrap_or(raw);
                                if !clean.is_empty() {
                                    roots.insert(clean.to_string());
                                }
                                break;
                            }
                            SyntaxKind::SelectExpr => {
                                cur = tree.children(c).next();
                            }
                            _ => break,
                        }
                    }
                }
                for ch in tree.children(n) {
                    stack.push(ch);
                }
            }
        }
        self.def_member_roots.insert(def_node, roots.clone());
        roots
    }

    fn specialization_key(&mut self, id: InstanceId, child_modules: &[Option<String>]) -> String {
        use std::fmt::Write as _;
        let inst = self.design.instance(id);
        let def_node = inst.def_node;
        let mut key = format!(
            "{}|{:?}|{:?}",
            inst.definition, inst.params, inst.type_params
        );
        // Include resolved symbol types and constant values (covers localparams, body parameters,
        // generate-scoped localparams, and defparam-dependent widths/initializers).
        key.push('|');
        for &sid in &inst.symbols {
            let sym = self.design.symbol(sid);
            let _ = write!(key, "{}:{:?}:{:?};", sym.rel_path, sym.ty, sym.cval);
        }
        // Include lowered child specializations so multi-level `defparam` overrides targeting
        // descendants (or differing generate-block children) never alias parent modules.
        key.push('|');
        for (&cid, cm) in inst.children.iter().zip(child_modules) {
            let child = self.design.instance(cid);
            let _ = write!(key, "{}={:?};", child.rel_path, cm);
        }
        // If this module body has a `MemberExpr` naming an ancestor module or instance (e.g. an
        // upward cross-hierarchy `localparam` read like `cluster.BIAS`), include that ancestor's
        // resolved parameters in the specialization key.
        if inst.parent.is_some() {
            let roots = self.def_member_roots_of(def_node);
            if !roots.is_empty() {
                let mut cur = self.design.instance(id).parent;
                while let Some(anc_id) = cur {
                    let anc = self.design.instance(anc_id);
                    if roots.contains(&anc.definition) || roots.contains(&anc.name) {
                        let _ = write!(key, "|anc:{}={:?}:", anc.definition, anc.params);
                        for &sid in &anc.symbols {
                            let sym = self.design.symbol(sid);
                            if matches!(sym.kind, SymbolKind::Param { .. }) {
                                let _ = write!(key, "{}={:?},", sym.rel_path, sym.cval);
                            }
                        }
                    }
                    cur = anc.parent;
                }
            }
        }
        key
    }

    fn lower_instance(&mut self, id: InstanceId) -> Option<String> {
        let inst = self.design.instance(id);
        if inst.is_interface || inst.is_checker || inst.is_blackbox_stub {
            self.err(
                inst.loc,
                format!(
                    "instance '{}' of interface, checker or black box '{}' is not supported",
                    inst.path, inst.definition
                ),
            );
            return None;
        }
        // Children first, so modules come out in dependency order and descendant
        // parameter overrides (e.g. multi-level `defparam`) feed the specialization key.
        let mut child_modules = Vec::new();
        for &c in &inst.children {
            child_modules.push(self.lower_instance(c));
        }

        let key = self.specialization_key(id, &child_modules);
        if let Some(n) = self.spec_by_key.get(&key) {
            return Some(n.clone());
        }

        let mut name = sanitize(&inst.definition);
        let mut n = 1;
        while !self.used_module_names.insert(name.clone()) {
            name = format!("{}_p{}", sanitize(&inst.definition), n);
            n += 1;
        }
        self.spec_by_key.insert(key, name.clone());

        let saved = std::mem::take(&mut self.m);
        self.m.used.insert(name.clone());
        let errs_before = self.errs.len();

        // Ports and signals.
        for &sid in &inst.symbols {
            let sym = self.design.symbol(sid);
            match &sym.kind {
                SymbolKind::Port { dir, .. } => {
                    let (elem_ty, dims, dim_bounds): (&RtlType, Vec<u32>, Vec<(i128, i128)>) =
                        match &sym.ty {
                            RtlType::UnpackedArray { elem, dims } => (
                                elem,
                                dims.iter()
                                    .map(|(l, r)| (l.abs_diff(*r) + 1) as u32)
                                    .collect(),
                                dims.clone(),
                            ),
                            other => (other, Vec::new(), Vec::new()),
                        };
                    let Some(ty) = ity(elem_ty) else {
                        self.err(
                            sym.loc,
                            format!(
                                "port '{}' has a type that is not a packed integral type (or an unpacked array of one)",
                                sym.name
                            ),
                        );
                        continue;
                    };
                    let d = match dir {
                        PortDir::Input => Dir::In,
                        PortDir::Output => Dir::Out,
                        _ => {
                            self.err(
                                sym.loc,
                                format!("inout or ref port '{}' is not supported", sym.name),
                            );
                            continue;
                        }
                    };
                    let nm = self.m.unique(&sym.rel_path);
                    let scalar = sym.packed_bounds.is_none() && ty == Ty::BIT;
                    self.m.sym_names.insert(sid, nm.clone());
                    self.m.sigs.insert(
                        nm.clone(),
                        SigInfo {
                            ty,
                            scalar,
                            dims: dims.clone(),
                            dim_bounds,
                            is_input: d == Dir::In,
                        },
                    );
                    self.m.ports.push(hdl::Port {
                        name: nm,
                        dir: d,
                        ty,
                        scalar,
                        dims,
                    });
                }
                SymbolKind::Var | SymbolKind::Net { .. } => {
                    if let RtlType::UnpackedStruct {
                        is_union: false, ..
                    } = &sym.ty
                    {
                        if let Some(leaves) = flatten_unpacked_struct(&sym.ty) {
                            if let SymbolKind::Net { net_type } = &sym.kind {
                                if !matches!(net_type.as_str(), "wire" | "tri" | "uwire") {
                                    self.err(
                                        sym.loc,
                                        format!("net type '{net_type}' is not supported"),
                                    );
                                }
                            }
                            for (path, _frty, fty) in leaves {
                                let base = format!("{}__{}", sym.rel_path, path.join("__"));
                                let nm = self.m.unique(&base);
                                self.m.unpacked_structs.insert((sid, path), nm.clone());
                                self.m.sigs.insert(
                                    nm.clone(),
                                    SigInfo {
                                        ty: fty,
                                        scalar: false,
                                        dims: Vec::new(),
                                        dim_bounds: Vec::new(),
                                        is_input: false,
                                    },
                                );
                                self.m.signals.push(hdl::Signal {
                                    name: nm,
                                    ty: fty,
                                    scalar: false,
                                    dims: Vec::new(),
                                    init: None,
                                });
                            }
                            continue;
                        }
                    }
                    let (ty, dims, dim_bounds) = match &sym.ty {
                        RtlType::UnpackedArray { elem, dims } => {
                            let Some(ty) = ity(elem) else {
                                self.err(
                                    sym.loc,
                                    format!(
                                        "array '{}' has elements that are not packed integral values",
                                        sym.name
                                    ),
                                );
                                continue;
                            };
                            let sizes = dims
                                .iter()
                                .map(|(l, r)| (l.abs_diff(*r) + 1) as u32)
                                .collect();
                            (ty, sizes, dims.clone())
                        }
                        RtlType::Event | RtlType::Interface { .. } => continue,
                        other => {
                            let Some(ty) = ity(other) else {
                                self.err(
                                    sym.loc,
                                    format!("variable '{}' has an unsupported type", sym.name),
                                );
                                continue;
                            };
                            (ty, Vec::new(), Vec::new())
                        }
                    };
                    if let SymbolKind::Net { net_type } = &sym.kind {
                        if !matches!(net_type.as_str(), "wire" | "tri" | "uwire") {
                            self.err(sym.loc, format!("net type '{net_type}' is not supported"));
                        }
                    }
                    let nm = self.m.unique(&sym.rel_path);
                    let scalar = sym.packed_bounds.is_none() && ty == Ty::BIT;
                    let mut init = None;
                    if matches!(sym.kind, SymbolKind::Var) && sym.init_node.is_some() {
                        match (&sym.cval, dims.is_empty()) {
                            (Some(cv), true) => init = Some(const_words(cv, ty.w)),
                            _ => self.err(
                                sym.loc,
                                format!(
                                    "variable '{}' has an initializer that is not a constant packed value",
                                    sym.name
                                ),
                            ),
                        }
                    }
                    self.m.sym_names.insert(sid, nm.clone());
                    self.m.sigs.insert(
                        nm.clone(),
                        SigInfo {
                            ty,
                            scalar,
                            dims: dims.clone(),
                            dim_bounds,
                            is_input: false,
                        },
                    );
                    self.m.signals.push(hdl::Signal {
                        name: nm,
                        ty,
                        scalar,
                        dims,
                        init,
                    });
                }
                SymbolKind::Param { .. } | SymbolKind::Genvar => {}
            }
        }

        // Net declaration assignments (`wire x = expr;`) are continuous assignments. A
        // non-ANSI output port redeclared as `wire x = expr;` is one port symbol that carries
        // the initializer.
        for &sid in &inst.symbols {
            let sym = self.design.symbol(sid);
            let net_like = matches!(sym.kind, SymbolKind::Net { .. })
                || matches!(
                    sym.kind,
                    SymbolKind::Port {
                        dir: PortDir::Output,
                        ..
                    }
                );
            if let (true, Some((tree, node))) = (net_like, sym.init_node) {
                let Some(nm) = self.m.sym_names.get(&sid).cloned() else {
                    continue;
                };
                let Some(ty) = ity(&sym.ty) else { continue };
                let ctx = Ctx::new(id, &sym.init_scope_prefix, &[]);
                let lhs_ty = sym.ty.clone();
                let Some(rhs) = self.lower_expr_assigned(tree, node, &lhs_ty, &ctx) else {
                    continue;
                };
                let pname = self.m.unique(&format!("assign_{nm}"));
                let macro_expansion = self.macro_exp(sym.loc);
                self.m.processes.push(Process {
                    name: pname,
                    kind: ProcKind::Comb,
                    locals: Vec::new(),
                    body: vec![Stmt::Assign {
                        lhs: Lval {
                            base: LvBase::Sig {
                                name: nm.clone(),
                                ty,
                            },
                            sel: None,
                        },
                        rhs: coerce(rhs, ty),
                        nonblocking: false,
                    }],
                    merged_from: 1,
                    line: sym.loc.line,
                    column: sym.loc.column,
                    macro_expansion,
                });
            }
        }

        // Processes.
        for item in &inst.items {
            match item.kind {
                ElabItemKind::ProceduralBlock => self.lower_proc_block(id, item),
                ElabItemKind::ContinuousAssign => self.lower_cont_assign(id, item),
                ElabItemKind::FunctionDecl
                | ElabItemKind::LetDecl
                | ElabItemKind::SequenceDecl
                | ElabItemKind::PropertyDecl
                | ElabItemKind::ModportDecl => {}
                ElabItemKind::AssertStmt
                | ElabItemKind::ConcurrentAssert
                | ElabItemKind::ClockingDecl
                | ElabItemKind::DefaultDisable => {
                    self.note(item.loc, "assertion or clocking construct skipped");
                }
                ElabItemKind::TaskDecl => {}
                ElabItemKind::GateInst
                | ElabItemKind::UdpInst
                | ElabItemKind::NetAlias
                | ElabItemKind::SpecifyBlock => {
                    self.err(
                        item.loc,
                        "gate primitives, UDPs, net aliases and specify blocks are not supported",
                    );
                }
            }
        }

        // Child instances.
        for (ci, &c) in inst.children.iter().enumerate() {
            if let Some(Some(child_mod)) = child_modules.get(ci) {
                let child_mod = child_mod.clone();
                self.lower_child(id, c, &child_mod);
            }
        }

        self.resolve_drivers(inst.loc);
        self.m.is_top = inst.parent.is_none();
        self.follow_clock_aliases(&name, inst.loc);
        // A missing driver is only worth reporting when nothing was rejected before it.
        if self.errs.len() == errs_before {
            self.check_undriven(inst.loc);
        }

        let m = std::mem::replace(&mut self.m, saved);
        let file = self
            .design
            .files
            .get(inst.loc.file as usize)
            .cloned()
            .unwrap_or_default();
        let macro_expansion = self.macro_exp(inst.loc);
        self.out.push(hdl::Module {
            name: name.clone(),
            definition: inst.definition.clone(),
            params: inst
                .params
                .iter()
                .map(|(n, v)| {
                    (
                        n.clone(),
                        v.as_ref().map(|c| c.show()).unwrap_or_else(|| "?".into()),
                    )
                })
                .collect(),
            ports: m.ports,
            signals: m.signals,
            functions: m.functions,
            processes: m.processes,
            instances: m.instances,
            file,
            line: inst.loc.line,
            column: inst.loc.column,
            macro_expansion,
        });
        Some(name)
    }

    fn add_glue(&mut self, base: &str, ty: Ty, scalar: bool) -> String {
        let nm = self.m.unique(base);
        self.m.sigs.insert(
            nm.clone(),
            SigInfo {
                ty,
                scalar,
                dims: Vec::new(),
                dim_bounds: Vec::new(),
                is_input: false,
            },
        );
        self.m.signals.push(hdl::Signal {
            name: nm.clone(),
            ty,
            scalar,
            dims: Vec::new(),
            init: None,
        });
        nm
    }

    fn add_array_glue(
        &mut self,
        base: &str,
        ty: Ty,
        scalar: bool,
        dims: Vec<u32>,
        dim_bounds: Vec<(i128, i128)>,
    ) -> String {
        let nm = self.m.unique(base);
        self.m.sigs.insert(
            nm.clone(),
            SigInfo {
                ty,
                scalar,
                dims: dims.clone(),
                dim_bounds,
                is_input: false,
            },
        );
        self.m.signals.push(hdl::Signal {
            name: nm.clone(),
            ty,
            scalar,
            dims,
            init: None,
        });
        nm
    }

    /// Marks a glue signal as deliberately constant 0 (an unconnected input).
    fn tie_off(&mut self, name: &str, ty: Ty) {
        if let Some(s) = self.m.signals.iter_mut().find(|s| s.name == name) {
            s.init = Some(vec![0; ty.w.div_ceil(64) as usize]);
        }
    }

    fn lower_child(&mut self, parent: InstanceId, child_id: InstanceId, child_mod: &str) {
        let child = self.design.instance(child_id);
        // A member may not carry the name of a class used in the same scope.
        self.m.used.insert(sanitize(child_mod));
        let inst_name = self.m.unique(&child.rel_path);
        let mut conns: Vec<Conn> = Vec::new();
        let mut done: HashSet<SymbolId> = HashSet::new();
        let child_ports: Vec<SymbolId> = child.ports.clone();

        // Resolve each connection to its port. A `.*` connection stands for every port that
        // is not connected explicitly, each bound to the parent signal of the same name.
        let mut plan: Vec<(SymbolId, &svcc_svlang::elab::PortConn)> = Vec::new();
        let mut wildcard = None;
        for pc in &child.port_conns {
            if pc.wildcard {
                wildcard = Some(pc);
                continue;
            }
            let port_sid = match &pc.port_name {
                Some(n) => child_ports
                    .iter()
                    .copied()
                    .find(|s| self.design.symbol(*s).name == *n),
                None => child_ports.get(pc.arg_index).copied(),
            };
            match port_sid {
                Some(p) => plan.push((p, pc)),
                None => self.err(pc.loc, "port connection does not match a port"),
            }
        }
        if let Some(w) = wildcard {
            for &ps in &child_ports {
                if !plan.iter().any(|(p, _)| *p == ps) {
                    plan.push((ps, w));
                }
            }
        }
        for (port_sid, pc) in plan {
            let psym = self.design.symbol(port_sid);
            if let RtlType::UnpackedArray { elem, dims } = &psym.ty {
                // An array port binds to a whole array of the same shape and element type.
                done.insert(port_sid);
                let pdims: Vec<u32> = dims
                    .iter()
                    .map(|(l, r)| (l.abs_diff(*r) + 1) as u32)
                    .collect();
                let ctx = Ctx::new(parent, &pc.scope_prefix, &pc.gen_consts);
                let mut arena = ExprArena::new();
                let bound = match pc.expr {
                    Some((tree, node)) => {
                        self.with_binder(&ctx, &mut arena, |b| b.bind_self(tree, node))
                    }
                    None => self
                        .design
                        .instance(parent)
                        .resolve_lexical(&pc.scope_prefix, &psym.name)
                        .map(|sid| {
                            let st = self.design.symbol(sid).ty.clone();
                            arena.alloc(ExprKind::Symbol(sid), st, None, pc.loc)
                        }),
                };
                let target = bound.and_then(|b| match &arena.get(b).kind {
                    ExprKind::Symbol(sid) => self.sym_name(*sid, &ctx, pc.loc),
                    _ => None,
                });
                let sinfo = target.as_ref().and_then(|n| self.m.sigs.get(n)).cloned();
                let ok = sinfo.as_ref().is_some_and(|i| {
                    i.dims == pdims
                        && Some(i.ty) == ity(elem)
                        && i.scalar == (psym.packed_bounds.is_none() && i.ty == Ty::BIT)
                });
                match (target, sinfo, ok) {
                    (Some(sig), Some(info), true) => {
                        let same_dirs = info.dim_bounds.len() == dims.len()
                            && info
                                .dim_bounds
                                .iter()
                                .zip(dims.iter())
                                .all(|(&(al, ar), &(pl, pr))| (al > ar) == (pl > pr));
                        if same_dirs {
                            conns.push(Conn {
                                port: sanitize(&psym.name),
                                sig,
                                elem: Vec::new(),
                            });
                        } else {
                            // IEEE 1800-2023 §23.3.3.6: unpacked array port connections map
                            // elements left-to-right in declared index order. Reorder mixed-
                            // direction dimensions through a glue array signal.
                            let is_in = matches!(
                                psym.kind,
                                SymbolKind::Port {
                                    dir: PortDir::Input,
                                    ..
                                }
                            );
                            let glue = self.add_array_glue(
                                &format!("{inst_name}_{}_rev", sanitize(&psym.name)),
                                info.ty,
                                info.scalar,
                                pdims.clone(),
                                dims.clone(),
                            );
                            let (dst_sig, src_sig) = if is_in {
                                (glue.clone(), sig)
                            } else {
                                (sig, glue.clone())
                            };
                            let mut locals = Vec::new();
                            let mut loop_vars = Vec::with_capacity(pdims.len());
                            let mut proc_used: HashSet<String> = self.m.used.clone();
                            let mut dst_idx = Vec::new();
                            let mut src_idx = Vec::new();
                            for (k, (&len, (&(al, ar), &(pl, pr)))) in pdims
                                .iter()
                                .zip(info.dim_bounds.iter().zip(dims.iter()))
                                .enumerate()
                            {
                                let base = format!("_i{k}");
                                let mut vname = base.clone();
                                let mut n = 2usize;
                                while !proc_used.insert(vname.clone()) {
                                    vname = format!("{base}_{n}");
                                    n += 1;
                                }
                                loop_vars.push(vname.clone());
                                locals.push(LocalVar {
                                    name: vname.clone(),
                                    ty: Ty::INT,
                                });
                                let var = Expr::Local {
                                    name: vname,
                                    ty: Ty::INT,
                                };
                                dst_idx.push(var.clone());
                                if (al > ar) == (pl > pr) {
                                    src_idx.push(var);
                                } else {
                                    src_idx.push(bin(
                                        BinOp::Sub,
                                        Expr::konst(Ty::INT, (len - 1) as u64),
                                        var,
                                        Ty::INT,
                                    ));
                                }
                            }
                            let mut body = vec![Stmt::Assign {
                                lhs: Lval {
                                    base: LvBase::Elem {
                                        name: dst_sig,
                                        idx: dst_idx,
                                        ty: info.ty,
                                    },
                                    sel: None,
                                },
                                rhs: Expr::Elem {
                                    name: src_sig,
                                    idx: src_idx,
                                    ty: info.ty,
                                },
                                nonblocking: false,
                            }];
                            for (&len, vname) in pdims.iter().zip(loop_vars.iter()).rev() {
                                let var = || Expr::Local {
                                    name: vname.clone(),
                                    ty: Ty::INT,
                                };
                                let set = |rhs: Expr| Stmt::Assign {
                                    lhs: Lval {
                                        base: LvBase::Local {
                                            name: vname.clone(),
                                            ty: Ty::INT,
                                        },
                                        sel: None,
                                    },
                                    rhs,
                                    nonblocking: false,
                                };
                                body = vec![Stmt::For {
                                    init: vec![set(Expr::konst(Ty::INT, 0))],
                                    cond: bin(
                                        BinOp::Lt,
                                        var(),
                                        Expr::konst(Ty::INT, len as u64),
                                        Ty::BIT,
                                    ),
                                    step: vec![set(bin(
                                        BinOp::Add,
                                        var(),
                                        Expr::konst(Ty::INT, 1),
                                        Ty::INT,
                                    ))],
                                    body,
                                }];
                            }
                            let pname = self
                                .m
                                .unique(&format!("arr_port_{inst_name}_{}", sanitize(&psym.name)));
                            let macro_expansion = self.macro_exp(pc.loc);
                            self.m.processes.push(Process {
                                name: pname,
                                kind: ProcKind::Comb,
                                locals,
                                body,
                                merged_from: 1,
                                line: pc.loc.line,
                                column: pc.loc.column,
                                macro_expansion,
                            });
                            conns.push(Conn {
                                port: sanitize(&psym.name),
                                sig: glue,
                                elem: Vec::new(),
                            });
                        }
                    }
                    _ => self.err(
                        pc.loc,
                        format!(
                            "array port '{}' must be connected to a whole array of the same shape and element type",
                            psym.name
                        ),
                    ),
                }
                continue;
            }
            let Some(pty) = ity(&psym.ty) else { continue };
            let pscalar = psym.packed_bounds.is_none() && pty == Ty::BIT;
            let is_in = matches!(
                psym.kind,
                SymbolKind::Port {
                    dir: PortDir::Input,
                    ..
                }
            );
            done.insert(port_sid);
            let pname = sanitize(&psym.name);
            let ctx = Ctx::new(parent, &pc.scope_prefix, &pc.gen_consts);

            // Resolve the actual: an expression node, or the same-named parent signal for
            // `.name` and `.*` connections.
            let mut arena = ExprArena::new();
            let bound: Option<ExprId> = match pc.expr {
                Some((tree, node)) => {
                    if is_in {
                        let pt = psym.ty.clone();
                        self.with_binder(&ctx, &mut arena, |b| b.bind_assigned(tree, node, &pt))
                    } else {
                        self.with_binder(&ctx, &mut arena, |b| b.bind_self(tree, node))
                    }
                }
                None => {
                    if pc.implicit_named || pc.wildcard {
                        let pinst = self.design.instance(parent);
                        match pinst.resolve_lexical(&pc.scope_prefix, &psym.name) {
                            Some(sid) => {
                                let s = self.design.symbol(sid);
                                Some(arena.alloc(ExprKind::Symbol(sid), s.ty.clone(), None, pc.loc))
                            }
                            None => {
                                if pc.implicit_named {
                                    self.err(
                                        pc.loc,
                                        format!(
                                            "implicit connection '.{}' has no matching signal",
                                            psym.name
                                        ),
                                    );
                                }
                                None
                            }
                        }
                    } else {
                        None
                    }
                }
            };
            let Some(bound) = bound else {
                // Unconnected: inputs read 0, outputs are left open.
                let g = self.add_glue(&format!("{inst_name}_{pname}"), pty, pscalar);
                self.tie_off(&g, pty);
                conns.push(Conn {
                    port: pname,
                    sig: g,
                    elem: Vec::new(),
                });
                continue;
            };

            if is_in {
                let Some(e) = self.conv(&arena, bound, &ctx) else {
                    continue;
                };
                let e = coerce(e, pty);
                if let Some(c) = self.direct_conn(&e, pty, pscalar, &pname) {
                    conns.push(c);
                    continue;
                }
                let g = self.add_glue(&format!("{inst_name}_{pname}"), pty, pscalar);
                let proc_name = self.m.unique(&format!("drive_{g}"));
                let macro_expansion = self.macro_exp(pc.loc);
                self.m.processes.push(Process {
                    name: proc_name,
                    kind: ProcKind::Comb,
                    locals: Vec::new(),
                    body: vec![Stmt::Assign {
                        lhs: Lval {
                            base: LvBase::Sig {
                                name: g.clone(),
                                ty: pty,
                            },
                            sel: None,
                        },
                        rhs: e,
                        nonblocking: false,
                    }],
                    merged_from: 1,
                    line: pc.loc.line,
                    column: pc.loc.column,
                    macro_expansion,
                });
                conns.push(Conn {
                    port: pname,
                    sig: g,
                    elem: Vec::new(),
                });
            } else {
                let Some(lvs) = self.lvals(&arena, bound, &ctx) else {
                    continue;
                };
                if lvs.len() == 1 && lvs[0].sel.is_none() {
                    let as_expr = match &lvs[0].base {
                        LvBase::Sig { name, ty } => Some(Expr::Sig {
                            name: name.clone(),
                            ty: *ty,
                        }),
                        LvBase::Elem { name, idx, ty } => Some(Expr::Elem {
                            name: name.clone(),
                            idx: idx.clone(),
                            ty: *ty,
                        }),
                        LvBase::Local { .. } => None,
                    };
                    if let Some(c) =
                        as_expr.and_then(|e| self.direct_conn(&e, pty, pscalar, &pname))
                    {
                        conns.push(c);
                        continue;
                    }
                }
                let g = self.add_glue(&format!("{inst_name}_{pname}"), pty, pscalar);
                let mut body = Vec::new();
                self.assign_lvals(
                    lvs,
                    Expr::Sig {
                        name: g.clone(),
                        ty: pty,
                    },
                    false,
                    &mut body,
                    None,
                );
                let proc_name = self.m.unique(&format!("sink_{g}"));
                let macro_expansion = self.macro_exp(pc.loc);
                self.m.processes.push(Process {
                    name: proc_name,
                    kind: ProcKind::Comb,
                    locals: Vec::new(),
                    body,
                    merged_from: 1,
                    line: pc.loc.line,
                    column: pc.loc.column,
                    macro_expansion,
                });
                conns.push(Conn {
                    port: pname,
                    sig: g,
                    elem: Vec::new(),
                });
            }
        }

        for &ps in &child_ports {
            if done.contains(&ps) {
                continue;
            }
            let psym = self.design.symbol(ps);
            let Some(pty) = ity(&psym.ty) else {
                self.err(
                    child.loc,
                    format!("array port '{}' is left unconnected", psym.name),
                );
                continue;
            };
            let pscalar = psym.packed_bounds.is_none() && pty == Ty::BIT;
            let pname = sanitize(&psym.name);
            let g = self.add_glue(&format!("{inst_name}_{pname}"), pty, pscalar);
            self.tie_off(&g, pty);
            conns.push(Conn {
                port: pname,
                sig: g,
                elem: Vec::new(),
            });
        }

        self.m.instances.push(hdl::Instance {
            name: inst_name,
            module: child_mod.to_string(),
            conns,
        });
    }

    /// A port can bind straight to a parent signal when the actual is a whole signal (or one
    /// constant array element) of exactly the port's type.
    fn direct_conn(&self, e: &Expr, pty: Ty, pscalar: bool, port: &str) -> Option<Conn> {
        match e {
            Expr::Sig { name, ty } => {
                let info = self.m.sigs.get(name)?;
                (*ty == pty && info.scalar == pscalar && info.dims.is_empty()).then(|| Conn {
                    port: port.to_string(),
                    sig: name.clone(),
                    elem: Vec::new(),
                })
            }
            Expr::Elem { name, idx, ty } => {
                let info = self.m.sigs.get(name)?;
                if *ty != pty || info.scalar != pscalar {
                    return None;
                }
                let mut elem = Vec::new();
                for (i, e) in idx.iter().enumerate() {
                    let v = e.as_u64()?;
                    if v >= *info.dims.get(i)? as u64 {
                        return None;
                    }
                    elem.push(v as u32);
                }
                Some(Conn {
                    port: port.to_string(),
                    sig: name.clone(),
                    elem,
                })
            }
            _ => None,
        }
    }

    /// Edge sensitivities on a signal that is only a copy of another signal (`assign gclk =
    /// clk;`, or the output of a buffer instance) are moved to the source signal.
    ///
    /// A signal write takes one delta cycle, so a register clocked by the copy would run one
    /// delta after the registers on the source clock and sample their new values. In
    /// SystemVerilog the copy settles before nonblocking updates, so both sample old values.
    fn follow_clock_aliases(&mut self, module_name: &str, loc: Loc) {
        // sig -> the signal it is a plain copy of.
        let mut alias: HashMap<String, String> = HashMap::new();
        for p in &self.m.processes {
            if let (
                ProcKind::Comb,
                [Stmt::Assign {
                    lhs:
                        Lval {
                            base: LvBase::Sig { name, ty },
                            sel: None,
                        },
                    rhs: Expr::Sig { name: src, ty: sty },
                    ..
                }],
            ) = (&p.kind, p.body.as_slice())
            {
                if ty == sty && p.merged_from == 1 {
                    alias.insert(name.clone(), src.clone());
                }
            }
        }
        for inst in &self.m.instances {
            let Some(pass) = self.pass_through.get(&inst.module) else {
                continue;
            };
            for c in &inst.conns {
                if let Some(src_port) = pass.get(&c.port) {
                    if let Some(src) = inst.conns.iter().find(|x| x.port == *src_port) {
                        if c.elem.is_empty() && src.elem.is_empty() {
                            alias.insert(c.sig.clone(), src.sig.clone());
                        }
                    }
                }
            }
        }
        let resolve = |start: &str| -> String {
            let mut cur = start.to_string();
            for _ in 0..32 {
                match alias.get(&cur) {
                    Some(n) => cur = n.clone(),
                    None => break,
                }
            }
            cur
        };
        for p in &mut self.m.processes {
            if let ProcKind::Seq { edges } = &mut p.kind {
                for e in edges {
                    let target = resolve(&e.sig);
                    if self
                        .m
                        .sigs
                        .get(&target)
                        .is_some_and(|i| i.scalar && i.ty == Ty::BIT)
                    {
                        e.sig = target;
                    }
                }
            }
        }
        // Output ports of this module that are plain copies of an input port.
        let mut pass = HashMap::new();
        for port in self.m.ports.iter().filter(|p| p.dir == Dir::Out) {
            let src = resolve(&port.name);
            if src != port.name
                && self
                    .m
                    .ports
                    .iter()
                    .any(|p| p.name == src && p.dir == Dir::In)
            {
                pass.insert(port.name.clone(), src);
            }
        }
        self.pass_through.insert(module_name.to_string(), pass);
        self.apply_clock_gating(module_name);
        self.check_clock_sources(module_name, loc, &resolve);
    }

    /// Fail-closed check: a register may only be clocked by an input port (through plain
    /// copies) or by a signal that is itself a register output.
    ///
    /// A signal write takes one delta cycle. A clock produced by combinational logic (a
    /// clock-gating cell, an edge on an expression) or by a blocking assignment in an
    /// edge-triggered block therefore reaches its registers one delta after the registers on
    /// the source clock, which have already been updated; in SystemVerilog the derived clock
    /// settles before any nonblocking update. The converted design would sample different
    /// values without any diagnostic, so it is rejected. A clock driven by a nonblocking
    /// assignment (a divider register) changes after the update in both languages and is
    /// accepted. Asynchronous set and reset edges are not checked: the block reads their
    /// level, so a delta of delay does not change the value the register settles to.
    fn check_clock_sources(
        &mut self,
        module_name: &str,
        loc: Loc,
        resolve: &dyn Fn(&str) -> String,
    ) {
        // Helper signals for edges on expressions, with the signals their expression reads.
        let glue: HashSet<&String> = self.m.edge_glue.values().collect();
        let mut glue_reads: HashMap<String, HashSet<String>> = HashMap::new();
        for p in &self.m.processes {
            if matches!(p.kind, ProcKind::Comb) {
                for k in driver_keys(&p.body) {
                    if glue.contains(&k) {
                        glue_reads.insert(k, read_sigs(&p.body));
                    }
                }
            }
        }
        // Every use of a signal as a clock: (signal, where).
        let mut uses: Vec<(String, String)> = Vec::new();
        for p in &self.m.processes {
            let ProcKind::Seq { edges } = &p.kind else {
                continue;
            };
            let reads = read_sigs(&p.body);
            let is_ctrl = |e: &hdl::Edge| {
                e.is_async_ctrl
                    || glue_reads
                        .get(&e.sig)
                        .is_some_and(|r| !r.is_empty() && r.is_subset(&reads))
            };
            let all_ctrl = edges.iter().all(is_ctrl);
            for e in edges {
                if all_ctrl || !is_ctrl(e) {
                    uses.push((resolve(&e.sig), format!("the block at line {}", p.line)));
                }
            }
        }
        for inst in &self.m.instances {
            let Some(clk_ports) = self.clock_ins.get(&inst.module) else {
                continue;
            };
            for c in inst.conns.iter().filter(|c| clk_ports.contains(&c.port)) {
                let why = self
                    .variant_why
                    .get(&(inst.module.clone(), c.port.clone()))
                    .map(|w| format!(" (it cannot be converted to an enable because {w})"))
                    .unwrap_or_default();
                uses.push((
                    resolve(&c.sig),
                    format!("port '{}' of instance '{}'{why}", c.port, inst.name),
                ));
            }
        }

        // What drives a signal, as far as clocking is concerned.
        // Signals used as clocks here: a clock derived from one of them, or from an input
        // (which may be a clock in a parent), runs a delta late. A clock whose combinational
        // logic only reads register outputs changes after the nonblocking update in both
        // languages, like a divider register, and is accepted.
        let clock_sigs: HashSet<String> = uses.iter().map(|(s, _)| resolve(s)).collect();
        let register_only = |start: &str| -> bool {
            let mut seen: HashSet<String> = HashSet::new();
            let mut todo = vec![resolve(start)];
            let mut first = true;
            while let Some(sig) = todo.pop() {
                if !seen.insert(sig.clone()) {
                    continue;
                }
                if !first && clock_sigs.contains(&sig) {
                    return false;
                }
                first = false;
                if self
                    .m
                    .ports
                    .iter()
                    .any(|p| p.name == sig && p.dir == Dir::In)
                {
                    return false;
                }
                let mut driven = false;
                for p in &self.m.processes {
                    let drives = driver_keys(&p.body)
                        .iter()
                        .any(|k| k.split('[').next().unwrap_or(k) == sig);
                    if !drives {
                        continue;
                    }
                    driven = true;
                    match &p.kind {
                        ProcKind::Comb => todo.extend(read_sigs(&p.body)),
                        ProcKind::Seq { .. } => {
                            // A register written with blocking assignments changes before
                            // the nonblocking update; leave it to the check below.
                            let mut blocking = false;
                            walk_stmts(&p.body, &mut |st| {
                                if let Stmt::Assign {
                                    lhs,
                                    nonblocking: false,
                                    ..
                                } = st
                                {
                                    blocking |= lhs.base.name() == sig;
                                }
                            });
                            if blocking {
                                return false;
                            }
                        }
                    }
                }
                for inst in &self.m.instances {
                    for c in inst.conns.iter().filter(|c| c.sig == sig) {
                        let child = self.out.iter().find(|m| m.name == inst.module);
                        let is_out = child
                            .and_then(|m| m.ports.iter().find(|p| p.name == c.port))
                            .is_some_and(|p| p.dir == Dir::Out);
                        if !is_out {
                            continue;
                        }
                        driven = true;
                        let Some(deps) = self
                            .comb_deps
                            .get(&inst.module)
                            .and_then(|t| t.get(&c.port))
                        else {
                            return false;
                        };
                        for d in deps {
                            match inst.conns.iter().find(|x| x.port == *d) {
                                Some(x) => todo.push(x.sig.clone()),
                                None => return false,
                            }
                        }
                    }
                }
                if !driven {
                    return false;
                }
            }
            true
        };
        let classify = |sig: &str| -> Result<bool, String> {
            // Ok(true): an input port. Ok(false): a register output, or no driver here.
            if self
                .m
                .ports
                .iter()
                .any(|p| p.name == sig && p.dir == Dir::In)
            {
                return Ok(true);
            }
            for p in &self.m.processes {
                let drives = driver_keys(&p.body)
                    .iter()
                    .any(|k| k.split('[').next().unwrap_or(k) == sig);
                if !drives {
                    continue;
                }
                if matches!(p.kind, ProcKind::Comb) && !register_only(sig) {
                    return Err(
                        "is driven by combinational logic (a gated or derived clock, \
                                or an edge on an expression)"
                            .into(),
                    );
                }
                let mut blocking = false;
                walk_stmts(&p.body, &mut |s| {
                    if let Stmt::Assign {
                        lhs,
                        nonblocking: false,
                        ..
                    } = s
                    {
                        if let LvBase::Sig { name, .. } | LvBase::Elem { name, .. } = &lhs.base {
                            blocking |= name == sig;
                        }
                    }
                });
                if blocking {
                    return Err(
                        "is written with a blocking assignment in an edge-triggered block".into(),
                    );
                }
            }
            for inst in &self.m.instances {
                for c in inst.conns.iter().filter(|c| c.sig == sig) {
                    let child = self.out.iter().find(|m| m.name == inst.module);
                    let is_out = child
                        .and_then(|m| m.ports.iter().find(|p| p.name == c.port))
                        .is_some_and(|p| p.dir == Dir::Out);
                    let is_reg = self
                        .reg_outs
                        .get(&inst.module)
                        .is_some_and(|r| r.contains(&c.port));
                    if is_out && !is_reg && !register_only(sig) {
                        return Err(format!(
                            "is driven by output '{}' of instance '{}', which is not a \
                             register output",
                            c.port, inst.name
                        ));
                    }
                }
            }
            Ok(false)
        };

        let mut clock_ins: HashSet<String> = HashSet::new();
        let mut errors: Vec<String> = Vec::new();
        for (sig, place) in &uses {
            match classify(sig) {
                Ok(true) => {
                    clock_ins.insert(sig.clone());
                }
                Ok(false) => {}
                Err(why) => {
                    let msg = format!(
                        "clock '{sig}' of {place} {why}; registers on it would run one delta \
                         cycle after registers on the source clock, which is not supported"
                    );
                    if !errors.contains(&msg) {
                        errors.push(msg);
                    }
                }
            }
        }
        let mut reg_outs: HashSet<String> = HashSet::new();
        for port in self.m.ports.iter().filter(|p| p.dir == Dir::Out) {
            let src = resolve(&port.name);
            let has_driver = self.m.processes.iter().any(|p| {
                driver_keys(&p.body)
                    .iter()
                    .any(|k| k.split('[').next().unwrap_or(k) == src)
            }) || self
                .m
                .instances
                .iter()
                .any(|i| i.conns.iter().any(|c| c.sig == src));
            if has_driver && classify(&src) == Ok(false) {
                reg_outs.insert(port.name.clone());
            }
        }
        self.clock_ins.insert(module_name.to_string(), clock_ins);
        self.reg_outs.insert(module_name.to_string(), reg_outs);
        self.record_comb_deps(module_name, resolve);
        for e in errors {
            self.err(loc, e);
        }
    }

    /// Records, for each output port of this module, the input ports it depends on through
    /// combinational logic (stopping at registers), for the clock check in parents.
    fn record_comb_deps(&mut self, module_name: &str, resolve: &dyn Fn(&str) -> String) {
        let mut table = HashMap::new();
        for port in self.m.ports.iter().filter(|p| p.dir == Dir::Out) {
            let mut seen: HashSet<String> = HashSet::new();
            let mut ins: HashSet<String> = HashSet::new();
            let mut todo = vec![resolve(&port.name)];
            let mut ok = true;
            while let Some(sig) = todo.pop() {
                if !seen.insert(sig.clone()) || seen.len() > 20_000 {
                    continue;
                }
                if self
                    .m
                    .ports
                    .iter()
                    .any(|p| p.name == sig && p.dir == Dir::In)
                {
                    ins.insert(sig);
                    continue;
                }
                for p in &self.m.processes {
                    if matches!(p.kind, ProcKind::Comb)
                        && driver_keys(&p.body)
                            .iter()
                            .any(|k| k.split('[').next().unwrap_or(k) == sig)
                    {
                        todo.extend(read_sigs(&p.body));
                    }
                }
                for inst in &self.m.instances {
                    for c in inst.conns.iter().filter(|c| c.sig == sig) {
                        let is_out = self
                            .out
                            .iter()
                            .find(|m| m.name == inst.module)
                            .and_then(|m| m.ports.iter().find(|p| p.name == c.port))
                            .is_some_and(|p| p.dir == Dir::Out);
                        if !is_out {
                            continue;
                        }
                        match self
                            .comb_deps
                            .get(&inst.module)
                            .and_then(|t| t.get(&c.port))
                        {
                            Some(deps) => {
                                for d in deps {
                                    if let Some(x) = inst.conns.iter().find(|x| x.port == *d) {
                                        todo.push(x.sig.clone());
                                    }
                                }
                            }
                            None => ok = false,
                        }
                    }
                }
            }
            if ok {
                table.insert(port.name.clone(), ins);
            }
        }
        self.comb_deps.insert(module_name.to_string(), table);
    }

    /// Fail-closed check: a signal that is read, or an output port, with no driver at all.
    /// In a two-state model it would silently read 0, and in practice it means a construct
    /// that should have driven it was not elaborated (for example a generate block whose
    /// condition the front end could not evaluate).
    fn check_undriven(&mut self, loc: Loc) {
        let mut driven: HashSet<String> = HashSet::new();
        let mut read: HashSet<String> = HashSet::new();
        for p in &self.m.processes {
            for k in driver_keys(&p.body) {
                driven.insert(k.split('[').next().unwrap_or(&k).to_string());
            }
            read.extend(read_sigs(&p.body));
            if let ProcKind::Seq { edges } = &p.kind {
                read.extend(edges.iter().map(|e| e.sig.clone()));
            }
        }
        for f in &self.m.functions {
            read.extend(read_sigs(&f.body));
        }
        for inst in &self.m.instances {
            let child = self.out.iter().find(|m| m.name == inst.module);
            for c in &inst.conns {
                let is_out = child
                    .and_then(|m| m.ports.iter().find(|p| p.name == c.port))
                    .is_some_and(|p| p.dir == Dir::Out);
                if is_out {
                    driven.insert(c.sig.clone());
                } else {
                    read.insert(c.sig.clone());
                }
            }
        }
        let mut missing: Vec<String> = Vec::new();
        for s in &self.m.signals {
            if s.init.is_none() && read.contains(&s.name) && !driven.contains(&s.name) {
                missing.push(format!("signal '{}' is read but never driven", s.name));
            }
        }
        for p in &self.m.ports {
            if p.dir == Dir::Out && !driven.contains(&p.name) {
                missing.push(format!("output port '{}' is never driven", p.name));
            }
        }
        for m in missing {
            self.err(loc, m);
        }
    }

    // ------------------------------------------------------------------
    // Driver analysis: several blocks driving parts of one signal are merged
    // into one process, because a SystemC signal has a single writer.
    // ------------------------------------------------------------------

    fn resolve_drivers(&mut self, loc: Loc) {
        // Turn directly bound instance outputs into glue when the signal has other drivers.
        loop {
            let proc_keys: Vec<HashSet<String>> = self
                .m
                .processes
                .iter()
                .map(|p| driver_keys(&p.body))
                .collect();
            let mut changed = false;
            let child_out: Vec<(usize, usize, String)> = self
                .m
                .instances
                .iter()
                .enumerate()
                .flat_map(|(ii, inst)| {
                    let out = &self.out;
                    let sigs = &self.m.sigs;
                    inst.conns
                        .iter()
                        .enumerate()
                        .filter(move |(_, c)| {
                            out.iter()
                                .find(|m| m.name == inst.module)
                                .and_then(|m| m.ports.iter().find(|p| p.name == c.port))
                                .is_some_and(|p| p.dir == Dir::Out)
                        })
                        .map(move |(ci, c)| {
                            let whole_array = c.elem.is_empty()
                                && sigs.get(&c.sig).is_some_and(|i| !i.dims.is_empty());
                            let key = if whole_array {
                                format!("{}[*]", c.sig)
                            } else {
                                conn_key(c)
                            };
                            (ii, ci, key)
                        })
                })
                .collect();
            for (n, (ii, ci, key)) in child_out.iter().enumerate() {
                let base = key.split('[').next().unwrap_or(key).to_string();
                let clash_proc = proc_keys
                    .iter()
                    .any(|ks| ks.iter().any(|k| keys_overlap(k, key)));
                let clash_inst = child_out
                    .iter()
                    .enumerate()
                    .any(|(m2, (_, _, k2))| m2 != n && keys_overlap(k2, key));
                if !(clash_proc || clash_inst) {
                    continue;
                }
                let Some(info) = self.m.sigs.get(&base).cloned() else {
                    continue;
                };
                let conn = self.m.instances[*ii].conns[*ci].clone();
                if conn.elem.is_empty() && !info.dims.is_empty() {
                    self.err(
                        loc,
                        format!(
                            "array '{}' is driven by an instance array port and by something else",
                            conn.sig
                        ),
                    );
                    break;
                }
                let iname = self.m.instances[*ii].name.clone();
                let g = self.add_glue(&format!("{iname}_{}", conn.port), info.ty, info.scalar);
                let lhs_base = if conn.elem.is_empty() {
                    LvBase::Sig {
                        name: conn.sig.clone(),
                        ty: info.ty,
                    }
                } else {
                    LvBase::Elem {
                        name: conn.sig.clone(),
                        idx: conn
                            .elem
                            .iter()
                            .map(|i| Expr::konst(Ty::INT, *i as u64))
                            .collect(),
                        ty: info.ty,
                    }
                };
                let pname = self.m.unique(&format!("sink_{g}"));
                self.m.processes.push(Process {
                    name: pname,
                    kind: ProcKind::Comb,
                    locals: Vec::new(),
                    body: vec![Stmt::Assign {
                        lhs: Lval {
                            base: lhs_base,
                            sel: None,
                        },
                        rhs: Expr::Sig {
                            name: g.clone(),
                            ty: info.ty,
                        },
                        nonblocking: false,
                    }],
                    merged_from: 1,
                    line: 0,
                    column: 0,
                    macro_expansion: None,
                });
                self.m.instances[*ii].conns[*ci] = Conn {
                    port: conn.port,
                    sig: g,
                    elem: Vec::new(),
                };
                changed = true;
                break;
            }
            if !changed {
                break;
            }
        }

        // Union processes that share a driven signal.
        let n = self.m.processes.len();
        let keys: Vec<HashSet<String>> = self
            .m
            .processes
            .iter()
            .map(|p| driver_keys(&p.body))
            .collect();
        let mut parent: Vec<usize> = (0..n).collect();
        fn find(p: &mut [usize], i: usize) -> usize {
            let mut r = i;
            while p[r] != r {
                r = p[r];
            }
            let mut c = i;
            while p[c] != r {
                let nx = p[c];
                p[c] = r;
                c = nx;
            }
            r
        }
        for i in 0..n {
            for j in (i + 1)..n {
                let overlap = keys[i]
                    .iter()
                    .any(|a| keys[j].iter().any(|b| keys_overlap(a, b)));
                if overlap {
                    let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                    if ri != rj {
                        parent[rj.max(ri)] = ri.min(rj);
                    }
                }
            }
        }
        let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for i in 0..n {
            let r = find(&mut parent, i);
            groups.entry(r).or_default().push(i);
        }
        if groups.len() == n {
            return;
        }
        let old = std::mem::take(&mut self.m.processes);
        let mut slots: Vec<Option<Process>> = old.into_iter().map(Some).collect();
        let mut merged: Vec<Process> = Vec::new();
        for (_, members) in groups {
            if members.len() == 1 {
                merged.push(slots[members[0]].take().expect("process"));
                continue;
            }
            let procs: Vec<Process> = members
                .iter()
                .map(|&i| slots[i].take().expect("process"))
                .collect();
            let kind = procs[0].kind.clone();
            if procs.iter().any(|p| p.kind != kind) {
                let shared: Vec<String> = procs.iter().map(|p| p.name.clone()).collect();
                self.err(
                    loc,
                    format!(
                        "a signal is driven by processes with different triggers ({}); this needs a single process in SystemC",
                        shared.join(", ")
                    ),
                );
                merged.extend(procs);
                continue;
            }
            let mut targets: Vec<String> = procs
                .iter()
                .flat_map(|p| driver_keys(&p.body))
                .map(|k| k.split('[').next().unwrap_or("").to_string())
                .collect();
            targets.sort();
            targets.dedup();
            let base = match kind {
                ProcKind::Comb => format!("comb_{}", targets.join("_")),
                ProcKind::Seq { .. } => format!("ff_{}", targets.join("_")),
            };
            let base: String = base.chars().take(48).collect();
            let name = self.m.unique(&base);
            let (line, column, macro_expansion) = procs
                .iter()
                .find(|p| p.line != 0)
                .map(|p| (p.line, p.column, p.macro_expansion.clone()))
                .unwrap_or((0, 0, None));
            let count = procs.iter().map(|p| p.merged_from).sum();
            let body = procs
                .into_iter()
                .map(|p| Stmt::Block {
                    locals: p.locals,
                    body: p.body,
                })
                .collect();
            merged.push(Process {
                name,
                kind,
                locals: Vec::new(),
                body,
                merged_from: count,
                line,
                column,
                macro_expansion,
            });
        }
        self.m.processes = merged;
    }

    // ------------------------------------------------------------------
    // Processes
    // ------------------------------------------------------------------

    fn lower_cont_assign(&mut self, inst: InstanceId, item: &ElabItem) {
        let t = &self.trees[item.tree];
        // `assign a = x, b = y;` is a list of independent continuous assignments: each one
        // becomes its own process. One process for the whole list would run them in written
        // order, so a target read before it is assigned (`assign y = t, t = ~a;`) would see
        // its old value, and the process would not wake when it changes.
        let kids: Vec<NodeId> = t.children(item.node).collect();
        for ch in kids {
            let t = &self.trees[item.tree];
            if t.kind(ch) == SyntaxKind::BinaryExpr {
                let parts: Vec<NodeId> = t
                    .children(ch)
                    .filter(|&c| t.kind(c) != SyntaxKind::Attribute)
                    .collect();
                if parts.len() == 2 && own_toks(t, ch).first() == Some(&"=") {
                    let mut ctx = Ctx::new(inst, &item.scope_prefix, &item.gen_consts);
                    let mut body = Vec::new();
                    self.assignment(
                        item.tree,
                        parts[0],
                        "=",
                        Some(parts[1]),
                        &mut ctx,
                        &mut body,
                    );
                    if body.is_empty() {
                        continue;
                    }
                    let target = first_target(&body).unwrap_or_else(|| "net".into());
                    let name = self.m.unique(&format!("assign_{target}"));
                    let macro_expansion = self.macro_exp(item.loc);
                    self.m.processes.push(Process {
                        name,
                        kind: ProcKind::Comb,
                        locals: ctx.decls,
                        body,
                        merged_from: 1,
                        line: item.loc.line,
                        column: item.loc.column,
                        macro_expansion,
                    });
                    continue;
                }
            }
            if !matches!(t.kind(ch), SyntaxKind::Attribute) {
                self.err(
                    item.loc,
                    "continuous assignment with drive strength or delay is not supported",
                );
            }
        }
    }

    fn lower_proc_block(&mut self, inst: InstanceId, item: &ElabItem) {
        let t = &self.trees[item.tree];
        let kw = own_toks(t, item.node).first().copied().unwrap_or("");
        let first = t
            .children(item.node)
            .find(|&c| t.kind(c) != SyntaxKind::Attribute);
        let Some(first) = first else { return };
        let mut ctx = Ctx::new(inst, &item.scope_prefix, &item.gen_consts);
        match kw {
            "initial" | "final" => {
                self.note(
                    item.loc,
                    format!("'{kw}' block skipped (not part of the synthesizable design)"),
                );
            }
            "always_comb" | "always_latch" => {
                // Nonblocking assignments are allowed for latch outputs (e.g. `always_latch`),
                // provided the NBA target is not also read in the same combinational block.
                ctx.allow_nba = true;
                let mut body = Vec::new();
                self.stmt(item.tree, first, &mut ctx, &mut body);
                let nba = nba_write_sigs(&body);
                if !nba.is_empty() {
                    let reads = read_sigs(&body);
                    let mut clash: Vec<String> = nba.intersection(&reads).cloned().collect();
                    clash.sort();
                    if let Some(sig) = clash.first() {
                        self.err(
                            item.loc,
                            format!(
                                "nonblocking assignment to '{sig}' that is also read in the same combinational block is not supported"
                            ),
                        );
                        return;
                    }
                }
                self.push_proc(item, ProcKind::Comb, ctx, body, "comb");
            }
            "always_ff" | "always" => {
                if t.kind(first) != SyntaxKind::TimedStmt {
                    self.err(
                        item.loc,
                        "always block without an event control is not synthesizable",
                    );
                    return;
                }
                let Some(tc) = t.child(first, SyntaxKind::TimingControl) else {
                    self.err(item.loc, "always block needs an @(...) event control");
                    return;
                };
                let events: Vec<NodeId> = t
                    .children(tc)
                    .filter(|&c| t.kind(c) == SyntaxKind::EventExpr)
                    .collect();
                let mut flat = Vec::new();
                for ev in events {
                    flatten_events(t, ev, &mut flat);
                }
                let has_edge = flat.iter().any(|&ev| {
                    own_toks(t, ev)
                        .iter()
                        .any(|k| matches!(*k, "posedge" | "negedge" | "edge"))
                });
                let Some(body_node) = t.children(first).find(|&c| {
                    !matches!(t.kind(c), SyntaxKind::Attribute | SyntaxKind::TimingControl)
                }) else {
                    return;
                };
                if !has_edge {
                    if kw == "always_ff" {
                        self.err(item.loc, "always_ff needs an edge event control");
                        return;
                    }
                    // `always @*` or a level-sensitive list: combinational. The complete
                    // read set is used as sensitivity, as synthesis does.
                    ctx.allow_nba = true;
                    let mut body = Vec::new();
                    self.stmt(item.tree, body_node, &mut ctx, &mut body);
                    let nba = nba_write_sigs(&body);
                    if !nba.is_empty() {
                        let reads = read_sigs(&body);
                        let mut clash: Vec<String> = nba.intersection(&reads).cloned().collect();
                        clash.sort();
                        if let Some(sig) = clash.first() {
                            self.err(
                                item.loc,
                                format!(
                                    "nonblocking assignment to '{sig}' that is also read in the same combinational block is not supported"
                                ),
                            );
                            return;
                        }
                    }
                    self.push_proc(item, ProcKind::Comb, ctx, body, "comb");
                    return;
                }
                let mut edges = Vec::new();
                let mut edge_sources: Vec<HashSet<String>> = Vec::new();
                for ev in flat {
                    let toks = own_toks(t, ev);
                    let pos = if toks.contains(&"posedge") {
                        true
                    } else if toks.contains(&"negedge") {
                        false
                    } else {
                        self.err(
                            item.loc,
                            "event control mixes edge and level terms, or uses 'edge'",
                        );
                        return;
                    };
                    let Some(sig) = t.children(ev).find(|&c| t.kind(c) != SyntaxKind::Attribute)
                    else {
                        continue;
                    };
                    let mut arena = ExprArena::new();
                    let b = self.with_binder(&ctx, &mut arena, |b| b.bind_self(item.tree, sig));
                    let Some(e) = b.and_then(|e| self.conv(&arena, e, &ctx)) else {
                        continue;
                    };
                    match e {
                        Expr::Sig { name, ty }
                            if ty == Ty::BIT
                                && self.m.sigs.get(&name).is_some_and(|i| i.scalar) =>
                        {
                            let mut srcs = HashSet::new();
                            srcs.insert(name.clone());
                            edge_sources.push(srcs);
                            edges.push(Edge {
                                sig: name,
                                posedge: pos,
                                is_async_ctrl: false,
                            });
                        }
                        other => {
                            // An edge on an expression (a struct member, one bit of a
                            // vector, `[0:0]` vector, `~rst_n`, ...): drive a 1-bit `bool`
                            // helper signal with it and trigger on that. A wider expression
                            // triggers on its bit 0.
                            let bit = if other.ty().w == 1 {
                                coerce(other, Ty::BIT)
                            } else {
                                Expr::Slice {
                                    base: Box::new(other),
                                    lo: 0,
                                    lo_dyn: None,
                                    ty: Ty::BIT,
                                }
                            };
                            let mut srcs = HashSet::new();
                            bit.walk(&mut |x| {
                                if let Expr::Sig { name, .. } | Expr::Elem { name, .. } = x {
                                    srcs.insert(name.clone());
                                }
                            });
                            edge_sources.push(srcs);
                            // One helper per distinct expression, so blocks triggered by
                            // the same expression share a trigger and can be merged.
                            let key = format!("{bit:?}");
                            if let Some(g) = self.m.edge_glue.get(&key) {
                                edges.push(Edge {
                                    sig: g.clone(),
                                    posedge: pos,
                                    is_async_ctrl: false,
                                });
                                continue;
                            }
                            let g = self.add_glue(
                                &format!("edge_L{}_{}", item.loc.line, edges.len()),
                                Ty::BIT,
                                true,
                            );
                            self.m.edge_glue.insert(key, g.clone());
                            let pname = self.m.unique(&format!("drive_{g}"));
                            let macro_expansion = self.macro_exp(item.loc);
                            self.m.processes.push(Process {
                                name: pname,
                                kind: ProcKind::Comb,
                                locals: Vec::new(),
                                body: vec![Stmt::Assign {
                                    lhs: Lval {
                                        base: LvBase::Sig {
                                            name: g.clone(),
                                            ty: Ty::BIT,
                                        },
                                        sel: None,
                                    },
                                    rhs: bit,
                                    nonblocking: false,
                                }],
                                merged_from: 1,
                                line: item.loc.line,
                                column: item.loc.column,
                                macro_expansion,
                            });
                            edges.push(Edge {
                                sig: g,
                                posedge: pos,
                                is_async_ctrl: false,
                            });
                        }
                    }
                }
                ctx.allow_nba = true;
                let mut body = Vec::new();
                self.stmt(item.tree, body_node, &mut ctx, &mut body);
                let reads = read_sigs(&body);
                for (e, srcs) in edges.iter_mut().zip(edge_sources.iter()) {
                    e.is_async_ctrl =
                        reads.contains(&e.sig) || srcs.iter().any(|s| reads.contains(s));
                }
                self.push_proc(item, ProcKind::Seq { edges }, ctx, body, "ff");
            }
            other => self.err(item.loc, format!("unsupported procedural block '{other}'")),
        }
    }

    fn push_proc(
        &mut self,
        item: &ElabItem,
        kind: ProcKind,
        ctx: Ctx,
        body: Vec<Stmt>,
        prefix: &str,
    ) {
        if body.is_empty() {
            return;
        }
        let base = match first_target(&body) {
            Some(tg) => format!("{prefix}_{tg}"),
            None => format!("{prefix}_L{}", item.loc.line),
        };
        let name = self.m.unique(&base);
        let macro_expansion = self.macro_exp(item.loc);
        self.m.processes.push(Process {
            name,
            kind,
            locals: ctx.decls,
            body,
            merged_from: 1,
            line: item.loc.line,
            column: item.loc.column,
            macro_expansion,
        });
    }

    // ------------------------------------------------------------------
    // Statements
    // ------------------------------------------------------------------

    fn stmt(&mut self, tree: usize, node: NodeId, ctx: &mut Ctx, out: &mut Vec<Stmt>) {
        let t = &self.trees[tree];
        match t.kind(node) {
            SyntaxKind::EmptyStmt
            | SyntaxKind::ImportDecl
            | SyntaxKind::EndLabel
            | SyntaxKind::Attribute
            | SyntaxKind::StmtLabel
            | SyntaxKind::Name
            | SyntaxKind::TypedefDecl => {}
            SyntaxKind::AssertStmt | SyntaxKind::ConcurrentAssert => {
                let loc = self.node_loc(ctx, tree, node);
                self.note(loc, "assertion skipped");
            }
            SyntaxKind::SeqBlock => {
                let saved = ctx.locals.len();
                let decls_before = ctx.decls.len();
                let mut block_body = Vec::new();
                for ch in t.children(node) {
                    self.stmt(tree, ch, ctx, &mut block_body);
                }
                ctx.locals.truncate(saved);
                let block_locals: Vec<LocalVar> = ctx.decls.drain(decls_before..).collect();
                if block_locals.is_empty() {
                    out.extend(block_body);
                } else {
                    out.push(Stmt::Block {
                        locals: block_locals,
                        body: block_body,
                    });
                }
            }
            SyntaxKind::DataDecl | SyntaxKind::ParamDecl => self.local_decl(tree, node, ctx, out),
            SyntaxKind::IfStmt => {
                let kids: Vec<NodeId> = t
                    .children(node)
                    .filter(|&c| {
                        !matches!(t.kind(c), SyntaxKind::Attribute | SyntaxKind::StmtLabel)
                    })
                    .collect();
                let (Some(&cond_n), Some(&then_n)) = (kids.first(), kids.get(1)) else {
                    return;
                };
                let else_n = match t.child(node, SyntaxKind::ElseClause) {
                    Some(ec) => t.children(ec).find(|&c| t.kind(c) != SyntaxKind::Attribute),
                    None => kids
                        .get(2)
                        .copied()
                        .filter(|&c| t.kind(c) != SyntaxKind::ElseClause),
                };
                let Some(cond) = self.cond(tree, cond_n, ctx) else {
                    return;
                };
                let mut then_s = Vec::new();
                let saved = ctx.locals.len();
                self.stmt(tree, then_n, ctx, &mut then_s);
                ctx.locals.truncate(saved);
                let mut else_s = Vec::new();
                if let Some(e) = else_n {
                    self.stmt(tree, e, ctx, &mut else_s);
                    ctx.locals.truncate(saved);
                }
                match cond.as_u64() {
                    Some(0) => out.extend(else_s),
                    Some(_) => out.extend(then_s),
                    None => out.push(Stmt::If {
                        cond,
                        then_s,
                        else_s,
                    }),
                }
            }
            SyntaxKind::CaseStmt => self.case_stmt(tree, node, ctx, out),
            SyntaxKind::LoopStmt | SyntaxKind::DoWhileStmt => self.loop_stmt(tree, node, ctx, out),
            SyntaxKind::ExprStmt => {
                if let Some(e) = t
                    .children(node)
                    .find(|&c| !matches!(t.kind(c), SyntaxKind::Attribute | SyntaxKind::StmtLabel))
                {
                    self.expr_stmt(tree, e, ctx, out);
                }
            }
            SyntaxKind::ReturnStmt => {
                let Some(ret) = ctx.func_ret else {
                    let loc = self.node_loc(ctx, tree, node);
                    self.err(loc, "'return' outside a function");
                    return;
                };
                let val = t
                    .children(node)
                    .find(|&c| t.kind(c) != SyntaxKind::Attribute);
                let e = match val {
                    Some(v) => {
                        let rt = RtlType::Integral {
                            width: ret.w,
                            signed: ret.s,
                            four_state: true,
                        };
                        let Some(e) = self.lower_expr_assigned(tree, v, &rt, ctx) else {
                            return;
                        };
                        coerce(e, ret)
                    }
                    None => Expr::Local {
                        name: "_ret".into(),
                        ty: ret,
                    },
                };
                out.push(Stmt::Return(e));
            }
            other => {
                let loc = self.node_loc(ctx, tree, node);
                self.err(
                    loc,
                    format!("statement kind {other:?} is not in the synthesizable subset"),
                );
            }
        }
    }

    fn cond(&mut self, tree: usize, node: NodeId, ctx: &Ctx) -> Option<Expr> {
        let mut arena = ExprArena::new();
        let b = self.with_binder(ctx, &mut arena, |b| b.bind_condition(tree, node))?;
        Some(truth(self.conv(&arena, b, ctx)?))
    }

    fn new_local(&mut self, ctx: &mut Ctx, name: &str, rty: RtlType, ty: Ty) -> String {
        let id = LocalId(self.next_local);
        self.next_local += 1;
        let mut cname = sanitize(name);
        let mut n = 1;
        while !ctx.used.insert(cname.clone()) || self.m.used.contains(&cname) {
            cname = format!("{}_{}", sanitize(name), n);
            n += 1;
        }
        ctx.locals.push((
            name.to_string(),
            LocalBinding {
                id,
                ty: rty,
                packed_bounds: None,
                cval: None,
            },
        ));
        ctx.local_names.insert(id.0, (cname.clone(), ty));
        ctx.decls.push(LocalVar {
            name: cname.clone(),
            ty,
        });
        cname
    }

    fn local_decl(&mut self, tree: usize, node: NodeId, ctx: &mut Ctx, out: &mut Vec<Stmt>) {
        let t = &self.trees[tree];
        let own = own_toks(t, node);
        if own
            .first()
            .is_some_and(|k| matches!(*k, "input" | "output" | "inout" | "ref"))
        {
            return;
        }
        let dt = t.child(node, SyntaxKind::DataType);
        let decls: Vec<NodeId> = t
            .children(node)
            .filter(|&c| t.kind(c) == SyntaxKind::Declarator)
            .collect();
        for d in decls {
            let Some(name) = t
                .child(d, SyntaxKind::Name)
                .map(|n| t.bare_text(n).trim().to_string())
            else {
                continue;
            };
            let loc = self.node_loc(ctx, tree, d);
            let (inst, prefix) = (ctx.inst, ctx.prefix.clone());
            let mut arena = ExprArena::new();
            let rty = self.with_binder(ctx, &mut arena, |b| {
                b.resolve_subroutine_dtype(tree, dt, Some(d), Some(inst), &prefix)
            });
            let Some(rty) = rty else { continue };
            let init = t.children(d).find(|&c| {
                !matches!(
                    t.kind(c),
                    SyntaxKind::Name | SyntaxKind::Dim | SyntaxKind::Attribute
                )
            });
            let is_explicit_static = own.contains(&"static");
            let is_explicit_auto = own.contains(&"automatic");
            if let RtlType::UnpackedStruct {
                is_union: false, ..
            } = &rty
            {
                if let Some(leaves) = flatten_unpacked_struct(&rty) {
                    if init.is_some()
                        && !is_explicit_static
                        && !is_explicit_auto
                        && !ctx.in_for_init
                        && ctx.func_ret.is_none()
                    {
                        self.err(
                            loc,
                            format!(
                                "implicitly static procedural variable '{name}' with an inline initializer requires explicit 'static' or 'automatic' lifetime (IEEE 1800-2023 §6.21)"
                            ),
                        );
                        continue;
                    }
                    let id = LocalId(self.next_local);
                    self.next_local += 1;
                    for (path, _frty, fty) in &leaves {
                        let base = format!("{}_{}", sanitize(&name), path.join("_"));
                        let mut cname = base.clone();
                        let mut n = 1;
                        while !ctx.used.insert(cname.clone()) || self.m.used.contains(&cname) {
                            cname = format!("{base}_{n}");
                            n += 1;
                        }
                        ctx.local_unpacked_structs
                            .insert((id.0, path.clone()), (cname.clone(), *fty));
                        ctx.decls.push(LocalVar {
                            name: cname,
                            ty: *fty,
                        });
                    }
                    ctx.locals.push((
                        name.to_string(),
                        LocalBinding {
                            id,
                            ty: rty.clone(),
                            packed_bounds: None,
                            cval: None,
                        },
                    ));
                    if let Some(init_n) = init {
                        let mut a2 = ExprArena::new();
                        if let Some(rb) =
                            self.with_binder(ctx, &mut a2, |b| b.bind_assigned(tree, init_n, &rty))
                        {
                            self.assign_unpacked_struct_rhs(
                                &a2,
                                &UnpackedRoot::Local(id.0),
                                &[],
                                &rty,
                                rb,
                                false,
                                ctx,
                                out,
                                loc,
                            );
                        }
                    }
                    continue;
                }
            }
            let Some(ty) = ity(&rty) else {
                self.err(
                    loc,
                    format!("local variable '{name}' must have a packed integral type"),
                );
                continue;
            };
            // IEEE 1800-2023 §6.21: a procedural local variable with an inline initializer in a
            // static procedural block (outside `for` loop headers and functions) must specify an
            // explicit `static` or `automatic` lifetime qualifier.
            if init.is_some()
                && !is_explicit_static
                && !is_explicit_auto
                && !ctx.in_for_init
                && ctx.func_ret.is_none()
            {
                self.err(
                    loc,
                    format!(
                        "implicitly static procedural variable '{name}' with an inline initializer requires explicit 'static' or 'automatic' lifetime (IEEE 1800-2023 §6.21)"
                    ),
                );
                continue;
            }
            if is_explicit_static && ctx.func_ret.is_none() {
                // Promote explicit `static` procedural local to module-level state so its value
                // persists across procedural activations in emitted SystemC (`SV-6.21-IMPLICIT-STATIC-INIT`).
                let init_words = match init {
                    Some(n) => {
                        let mut a2 = ExprArena::new();
                        let b = self.with_binder(ctx, &mut a2, |b| b.bind_assigned(tree, n, &rty));
                        match b.and_then(|e| a2.get(e).cval.clone()) {
                            Some(cv) => Some(const_words(&cv, ty.w)),
                            None => {
                                self.err(
                                    loc,
                                    format!("static procedural variable '{name}' initializer must be constant"),
                                );
                                continue;
                            }
                        }
                    }
                    None => None,
                };
                let id = LocalId(self.next_local);
                self.next_local += 1;
                let mut sname = format!("static_{}", sanitize(&name));
                let mut n = 1;
                while !self.m.used.insert(sname.clone()) {
                    sname = format!("static_{}_{}", sanitize(&name), n);
                    n += 1;
                }
                let scalar = matches!(rty, RtlType::Integral { width: 1, .. });
                self.m.sigs.insert(
                    sname.clone(),
                    SigInfo {
                        ty,
                        scalar,
                        dims: Vec::new(),
                        dim_bounds: Vec::new(),
                        is_input: false,
                    },
                );
                self.m.signals.push(hdl::Signal {
                    name: sname.clone(),
                    ty,
                    scalar,
                    dims: Vec::new(),
                    init: init_words,
                });
                ctx.locals.push((
                    name.to_string(),
                    LocalBinding {
                        id,
                        ty: rty,
                        packed_bounds: None,
                        cval: None,
                    },
                ));
                ctx.static_local_sigs.insert(id.0, (sname, ty));
                continue;
            }
            // The initializer is bound before the new name becomes visible.
            let init_e = match init {
                Some(n) => self.lower_expr_assigned(tree, n, &rty, ctx),
                None => None,
            };
            let cname = self.new_local(ctx, &name, rty, ty);
            if let Some(e) = init_e {
                out.push(Stmt::Assign {
                    lhs: Lval {
                        base: LvBase::Local { name: cname, ty },
                        sel: None,
                    },
                    rhs: coerce(e, ty),
                    nonblocking: false,
                });
            }
        }
    }

    fn case_stmt(&mut self, tree: usize, node: NodeId, ctx: &mut Ctx, out: &mut Vec<Stmt>) {
        let t = &self.trees[tree];
        let own = own_toks(t, node);
        let loc = self.node_loc(ctx, tree, node);
        if own.contains(&"randcase") || own.contains(&"matches") {
            self.err(loc, "pattern-matching case and randcase are not supported");
            return;
        }
        let is_inside = own.contains(&"inside");
        let is_z = own.contains(&"casez");
        // `case inside` compares with `==?`: x and z bits of an item are wildcards.
        let is_x = own.contains(&"casex") || is_inside;

        // Split children into selector, item patterns and bodies.
        let mut sel_node = None;
        let mut branches: Vec<(Vec<NodeId>, NodeId)> = Vec::new();
        let mut default_stmt = None;
        let mut cur: Vec<NodeId> = Vec::new();
        let (mut in_default, mut after_colon) = (false, false);
        for ch in &t.node(node).children {
            match *ch {
                Child::Token(ti) => {
                    let tok = &t.tokens[ti as usize];
                    if tok.kind.is_trivia() {
                        continue;
                    }
                    match &*tok.text {
                        "default" => {
                            in_default = true;
                            after_colon = true;
                        }
                        ":" => after_colon = true,
                        _ => {}
                    }
                }
                Child::Node(n) => {
                    if matches!(t.kind(n), SyntaxKind::Attribute | SyntaxKind::StmtLabel) {
                        continue;
                    }
                    if sel_node.is_none() {
                        sel_node = Some(n);
                    } else if after_colon {
                        if in_default {
                            default_stmt = Some(n);
                        } else {
                            branches.push((std::mem::take(&mut cur), n));
                        }
                        in_default = false;
                        after_colon = false;
                    } else {
                        cur.push(n);
                    }
                }
            }
        }
        let Some(sel_node) = sel_node else { return };

        // IEEE 1800-2023 12.5: selector and all item expressions are sized to the widest,
        // and are signed only when all of them are.
        let mut arena = ExprArena::new();
        let shape = self.with_binder(ctx, &mut arena, |b| {
            let (mut w, mut s, _) = b.peek_self_shape(tree, sel_node)?;
            for (pats, _) in &branches {
                for &p in pats {
                    if t.kind(p) == SyntaxKind::OpenRange {
                        for q in t.children(p) {
                            if let Some((pw, ps, _)) = b.peek_self_shape(tree, q) {
                                w = w.max(pw);
                                s = s && ps;
                            }
                        }
                    } else if let Some((pw, ps, _)) = b.peek_self_shape(tree, p) {
                        w = w.max(pw);
                        s = s && ps;
                    }
                }
            }
            Some((w, s))
        });
        let Some((cw, cs)) = shape else {
            self.err(loc, "case selector must be a packed integral expression");
            return;
        };
        let cty = Ty::new(cw, cs);
        let sel_b = self.with_binder(ctx, &mut arena, |b| {
            b.bind_with_context(tree, sel_node, cw, cs)
        });
        let Some(sel) = sel_b.and_then(|e| self.conv(&arena, e, ctx)) else {
            return;
        };
        let sel = coerce(sel, cty);

        let mut arms = Vec::new();
        for (pats, body_n) in branches {
            let mut ps = Vec::new();
            for p in pats {
                if t.kind(p) == SyntaxKind::OpenRange {
                    let ends: Vec<NodeId> = t
                        .children(p)
                        .filter(|&c| t.kind(c) != SyntaxKind::Attribute)
                        .collect();
                    if ends.len() != 2 || cs {
                        self.err(
                            loc,
                            "range item in 'case inside' needs two bounds and an unsigned selector",
                        );
                        continue;
                    }
                    let bound = |lw: &mut Self, n: NodeId| {
                        let mut a3 = ExprArena::new();
                        let b =
                            lw.with_binder(ctx, &mut a3, |b| b.bind_with_context(tree, n, cw, cs));
                        b.and_then(|e| lw.conv(&a3, e, ctx)).map(|e| coerce(e, cty))
                    };
                    if let (Some(lo), Some(hi)) = (bound(self, ends[0]), bound(self, ends[1])) {
                        ps.push(Pat::Range(lo, hi));
                    }
                    continue;
                }
                let mut a2 = ExprArena::new();
                let pb = self.with_binder(ctx, &mut a2, |b| b.bind_with_context(tree, p, cw, cs));
                let Some(pb) = pb else { continue };
                if let Some(cv) = a2.get(pb).cval.clone() {
                    let cv = if cv.w != cw { cv.cast(cw, cv.s) } else { cv };
                    let unk = unknown_words(&cv, cw);
                    let z = z_words(&cv, cw);
                    let wild: Vec<u64> = if is_x {
                        unk.clone()
                    } else if is_z {
                        z.clone()
                    } else {
                        vec![0; unk.len()]
                    };
                    // An unknown bit that is not a wildcard can never match a two-state value.
                    if unk.iter().zip(&wild).any(|(u, w)| u & !w != 0) {
                        continue;
                    }
                    let care: Vec<u64> = ones_words(cw)
                        .iter()
                        .zip(&wild)
                        .map(|(o, w)| o & !w)
                        .collect();
                    let value: Vec<u64> = const_words(&cv, cw)
                        .iter()
                        .zip(&care)
                        .map(|(v, c)| v & c)
                        .collect();
                    ps.push(Pat::Const { value, care });
                } else if let Some(e) = self.conv(&a2, pb, ctx) {
                    ps.push(Pat::Expr(coerce(e, cty)));
                }
            }
            let mut body = Vec::new();
            let saved = ctx.locals.len();
            self.stmt(tree, body_n, ctx, &mut body);
            ctx.locals.truncate(saved);
            if !ps.is_empty() {
                arms.push(CaseArm { pats: ps, body });
            }
        }
        let default = default_stmt.map(|d| {
            let mut body = Vec::new();
            let saved = ctx.locals.len();
            self.stmt(tree, d, ctx, &mut body);
            ctx.locals.truncate(saved);
            body
        });
        out.push(Stmt::Case { sel, arms, default });
    }

    fn loop_stmt(&mut self, tree: usize, node: NodeId, ctx: &mut Ctx, out: &mut Vec<Stmt>) {
        let t = &self.trees[tree];
        let own = own_toks(t, node);
        let kw = own.first().copied().unwrap_or("");
        let loc = self.node_loc(ctx, tree, node);
        let saved = ctx.locals.len();
        match kw {
            "for" => {
                let mut inits = Vec::new();
                let mut cond = None;
                let mut steps = Vec::new();
                let mut body = None;
                let (mut semis, mut depth, mut past) = (0usize, 0i32, false);
                for ch in &t.node(node).children {
                    match *ch {
                        Child::Token(ti) => {
                            let tok = &t.tokens[ti as usize];
                            if tok.kind.is_trivia() {
                                continue;
                            }
                            match &*tok.text {
                                "(" => depth += 1,
                                ")" => {
                                    depth -= 1;
                                    if depth <= 0 {
                                        past = true;
                                    }
                                }
                                ";" if !past => semis += 1,
                                _ => {}
                            }
                        }
                        Child::Node(n) => {
                            if matches!(t.kind(n), SyntaxKind::Attribute | SyntaxKind::StmtLabel) {
                                continue;
                            }
                            if past {
                                body = Some(n);
                            } else if semis == 0 {
                                inits.push(n);
                            } else if semis == 1 {
                                cond = Some(n);
                            } else {
                                steps.push(n);
                            }
                        }
                    }
                }
                let mut init_s = Vec::new();
                let prev_for = ctx.in_for_init;
                ctx.in_for_init = true;
                for i in inits {
                    if matches!(t.kind(i), SyntaxKind::DataDecl | SyntaxKind::ParamDecl) {
                        self.local_decl(tree, i, ctx, &mut init_s);
                    } else {
                        self.expr_stmt(tree, i, ctx, &mut init_s);
                    }
                }
                ctx.in_for_init = prev_for;
                let cond_e = match cond {
                    Some(c) => self.cond(tree, c, ctx),
                    None => Some(Expr::konst(Ty::BIT, 1)),
                };
                let mut step_s = Vec::new();
                for s in steps {
                    self.expr_stmt(tree, s, ctx, &mut step_s);
                }
                let mut body_s = Vec::new();
                if let Some(b) = body {
                    self.stmt(tree, b, ctx, &mut body_s);
                }
                if let Some(cond) = cond_e {
                    out.push(Stmt::For {
                        init: init_s,
                        cond,
                        step: step_s,
                        body: body_s,
                    });
                }
            }
            "while" => {
                let kids: Vec<NodeId> = t
                    .children(node)
                    .filter(|&c| {
                        !matches!(t.kind(c), SyntaxKind::Attribute | SyntaxKind::StmtLabel)
                    })
                    .collect();
                let (Some(&c), Some(&b)) = (kids.first(), kids.get(1)) else {
                    return;
                };
                let Some(cond) = self.cond(tree, c, ctx) else {
                    return;
                };
                let mut body_s = Vec::new();
                self.stmt(tree, b, ctx, &mut body_s);
                out.push(Stmt::For {
                    init: Vec::new(),
                    cond,
                    step: Vec::new(),
                    body: body_s,
                });
            }
            "foreach" => {
                self.foreach_stmt(tree, node, ctx, out, loc);
            }
            _ => self.err(
                loc,
                format!(
                    "loop kind '{kw}' is not supported (use a 'for' or 'foreach' loop with constant bounds)"
                ),
            ),
        }
        ctx.locals.truncate(saved);
    }

    /// IEEE 1800-2023 §12.7.3: lower `foreach (arr[v0, v1, ...]) body` to nested `Stmt::For`
    /// loops over the array's unpacked and packed dimensions, rejecting duplicate loop variables,
    /// excess loop variables, and writes to loop variables inside the body.
    fn foreach_stmt(
        &mut self,
        tree: usize,
        node: NodeId,
        ctx: &mut Ctx,
        out: &mut Vec<Stmt>,
        loc: Loc,
    ) {
        let t = &self.trees[tree];
        let Some((arr_name, vars)) = parse_foreach_header(t, node) else {
            self.err(loc, "malformed 'foreach' header");
            return;
        };
        let Some(body_n) = t.children(node).find(|&c| {
            !matches!(
                t.kind(c),
                SyntaxKind::Attribute | SyntaxKind::StmtLabel | SyntaxKind::Name
            )
        }) else {
            return;
        };

        // Check duplicate loop variable names (§12.7.3).
        let mut seen_vars = HashSet::new();
        for v in vars.iter().flatten() {
            if !seen_vars.insert(v.clone()) {
                self.err(loc, format!("duplicate foreach loop variable '{v}'"));
                return;
            }
        }

        // Resolve the target array's type & packed bounds (supports direct symbols, locals,
        // and hierarchical/struct/indexed prefixes like `arr[0].sub`).
        let lookup_direct = |name: &str| -> Option<(RtlType, Option<(i128, i128)>)> {
            if let Some((_, lb)) = ctx.locals.iter().rev().find(|(n, _)| n == name) {
                return Some((lb.ty.clone(), lb.packed_bounds));
            }
            if let Some(sid) = self
                .design
                .instance(ctx.inst)
                .resolve_lexical(&ctx.prefix, name)
            {
                let sym = self.design.symbol(sid);
                return Some((sym.ty.clone(), sym.packed_bounds));
            }
            if let Some(sid) = self
                .design
                .resolve_hierarchical(ctx.inst, &ctx.prefix, name)
            {
                let sym = self.design.symbol(sid);
                return Some((sym.ty.clone(), sym.packed_bounds));
            }
            None
        };
        let resolved = lookup_direct(&arr_name).or_else(|| {
            let bytes = arr_name.as_bytes();
            let mut pos = 0usize;
            while pos < bytes.len() && bytes[pos] != b'.' && bytes[pos] != b'[' {
                pos += 1;
            }
            let (mut cur_ty, mut cur_pb) = lookup_direct(&arr_name[..pos])?;
            while pos < bytes.len() {
                if bytes[pos] == b'.' {
                    pos += 1;
                    let start = pos;
                    while pos < bytes.len() && bytes[pos] != b'.' && bytes[pos] != b'[' {
                        pos += 1;
                    }
                    let field = &arr_name[start..pos];
                    cur_pb = None;
                    cur_ty = match cur_ty {
                        RtlType::UnpackedStruct { fields, .. } => {
                            fields.into_iter().find(|(n, _)| n == field)?.1
                        }
                        RtlType::PackedStruct { fields, .. }
                        | RtlType::PackedUnion { fields, .. } => {
                            let pf = fields.into_iter().find(|f| f.name == field)?;
                            cur_pb = pf.bounds;
                            pf.ty
                        }
                        _ => return None,
                    };
                } else if bytes[pos] == b'[' {
                    let mut depth = 0usize;
                    while pos < bytes.len() {
                        match bytes[pos] {
                            b'[' => depth += 1,
                            b']' => {
                                depth -= 1;
                                pos += 1;
                                if depth == 0 {
                                    break;
                                }
                                continue;
                            }
                            _ => {}
                        }
                        pos += 1;
                    }
                    cur_ty = match cur_ty {
                        RtlType::UnpackedArray { elem, dims } if dims.len() > 1 => {
                            RtlType::UnpackedArray {
                                elem,
                                dims: dims[1..].to_vec(),
                            }
                        }
                        RtlType::UnpackedArray { elem, .. } => *elem,
                        RtlType::PackedArray { elem, .. } => {
                            cur_pb = None;
                            *elem
                        }
                        RtlType::Integral { four_state, .. } => {
                            cur_pb = None;
                            RtlType::Integral {
                                width: 1,
                                signed: false,
                                four_state,
                            }
                        }
                        _ => return None,
                    };
                } else {
                    return None;
                }
            }
            Some((cur_ty, cur_pb))
        });

        let Some((ty, packed_1d)) = resolved else {
            self.err(
                loc,
                format!("undeclared array '{arr_name}' in foreach loop"),
            );
            return;
        };

        let mut all_dims = Vec::new();
        collect_foreach_dims(&ty, packed_1d, &mut all_dims);
        if all_dims.len() < vars.len() {
            self.err(
                loc,
                format!(
                    "foreach specifies {} loop variables, but '{arr_name}' has {} dimension(s)",
                    vars.len(),
                    all_dims.len()
                ),
            );
            return;
        }

        // Allocate read-only 32-bit signed loop locals for each non-omitted dimension.
        let int_rty = RtlType::Integral {
            width: 32,
            signed: true,
            four_state: false,
        };
        let mut loop_specs: Vec<(String, i128, i128)> = Vec::new();
        let mut added_ro: Vec<u32> = Vec::new();
        for (opt_v, &(left, right)) in vars.iter().zip(all_dims.iter()) {
            if let Some(vname) = opt_v {
                let cname = self.new_local(ctx, vname, int_rty.clone(), Ty::INT);
                if let Some((_, lb)) = ctx.locals.last() {
                    ctx.readonly_locals.insert(lb.id.0);
                    added_ro.push(lb.id.0);
                }
                loop_specs.push((cname, left, right));
            }
        }

        let mut inner_body = Vec::new();
        self.stmt(tree, body_n, ctx, &mut inner_body);
        for id in added_ro {
            ctx.readonly_locals.remove(&id);
        }

        // Wrap body in nested `Stmt::For` loops from innermost to outermost.
        let mut cur_stmts = inner_body;
        for (cname, left, right) in loop_specs.into_iter().rev() {
            let var_e = Expr::Local {
                name: cname.clone(),
                ty: Ty::INT,
            };
            let lv = Lval {
                base: LvBase::Local {
                    name: cname,
                    ty: Ty::INT,
                },
                sel: None,
            };
            let init_v = Expr::konst(Ty::INT, left as i32 as u32 as u64);
            let end_v = Expr::konst(Ty::INT, right as i32 as u32 as u64);
            let one = Expr::konst(Ty::INT, 1);
            let (cmp_op, step_op) = if left <= right {
                (BinOp::Le, BinOp::Add)
            } else {
                (BinOp::Ge, BinOp::Sub)
            };
            let loop_s = Stmt::For {
                init: vec![Stmt::Assign {
                    lhs: lv.clone(),
                    rhs: init_v,
                    nonblocking: false,
                }],
                cond: Expr::Binary {
                    op: cmp_op,
                    lhs: Box::new(var_e.clone()),
                    rhs: Box::new(end_v),
                    ty: Ty::BIT,
                },
                step: vec![Stmt::Assign {
                    lhs: lv,
                    rhs: Expr::Binary {
                        op: step_op,
                        lhs: Box::new(var_e),
                        rhs: Box::new(one),
                        ty: Ty::INT,
                    },
                    nonblocking: false,
                }],
                body: cur_stmts,
            };
            cur_stmts = vec![loop_s];
        }
        out.extend(cur_stmts);
    }

    fn expr_stmt(&mut self, tree: usize, e: NodeId, ctx: &mut Ctx, out: &mut Vec<Stmt>) {
        let t = &self.trees[tree];
        let op = own_toks(t, e).first().copied().unwrap_or("");
        match t.kind(e) {
            SyntaxKind::BinaryExpr => {
                let kids: Vec<NodeId> = t
                    .children(e)
                    .filter(|&c| t.kind(c) != SyntaxKind::Attribute)
                    .collect();
                if kids.len() == 2 && is_assign_op(op) {
                    self.assignment(tree, kids[0], op, Some(kids[1]), ctx, out);
                    return;
                }
            }
            SyntaxKind::PrefixExpr | SyntaxKind::PostfixExpr if matches!(op, "++" | "--") => {
                if let Some(target) = t.children(e).find(|&c| t.kind(c) != SyntaxKind::Attribute) {
                    let aop = if op == "++" { "+=" } else { "-=" };
                    self.assignment(tree, target, aop, None, ctx, out);
                    return;
                }
            }
            SyntaxKind::CallExpr => {
                let txt = t.bare_text(e);
                if txt.trim_start().starts_with('$') {
                    let loc = self.node_loc(ctx, tree, e);
                    self.note(loc, "system task call skipped");
                    return;
                }
            }
            _ => {}
        }
        let loc = self.node_loc(ctx, tree, e);
        self.err(
            loc,
            "expression statement is not an assignment (task calls are not supported)",
        );
    }

    fn assignment(
        &mut self,
        tree: usize,
        lhs_n: NodeId,
        op: &str,
        rhs_n: Option<NodeId>,
        ctx: &mut Ctx,
        out: &mut Vec<Stmt>,
    ) {
        let loc = self.node_loc(ctx, tree, lhs_n);
        let nb = op == "<=";
        if nb && !ctx.allow_nba {
            self.err(
                loc,
                "nonblocking assignment outside an edge-triggered block",
            );
            return;
        }
        let mut arena = ExprArena::new();
        // IEEE 1800-2023 §11.4.14: LHS streaming unpack `{>>{a, b}} = rhs;` / `{<<8{a, b}} = rhs;`
        let lhs_txt = self.trees[tree].bare_text(lhs_n);
        let lhs_trim = lhs_txt.trim_start();
        let is_stream_lhs = lhs_trim.strip_prefix('{').is_some_and(|rest| {
            let r = rest.trim_start();
            r.starts_with(">>") || r.starts_with("<<")
        });
        if is_stream_lhs && (op == "=" || op == "<=") {
            let Some(rn) = rhs_n else { return };
            let slhs = self.with_binder(ctx, &mut arena, |b| b.bind_streaming_lhs(tree, lhs_n));
            let Some(slhs) = slhs else { return };
            let total_ty = Ty::unsigned(slhs.total_width);
            let rb = self.with_binder(ctx, &mut arena, |b| b.bind_self(tree, rn));
            let Some(rhs_raw) = rb.and_then(|e| self.conv(&arena, e, ctx)) else {
                return;
            };
            let rhs_w = rhs_raw.ty().w;
            if rhs_w < slhs.total_width {
                self.err(
                    loc,
                    format!(
                        "cannot unpack {rhs_w}-bit value into wider {}-bit streaming target",
                        slhs.total_width
                    ),
                );
                return;
            }
            // §11.4.14.3: streaming unpack consumes the MSBs of the source bitstream.
            let mut rhs = if rhs_w > slhs.total_width {
                Expr::Slice {
                    base: Box::new(rhs_raw),
                    lo: rhs_w - slhs.total_width,
                    lo_dyn: None,
                    ty: total_ty,
                }
            } else {
                coerce(rhs_raw, total_ty)
            };
            if let Some(block) = slhs.reverse_block {
                if block < slhs.total_width {
                    let b = block.max(1);
                    let mut chunks = Vec::new();
                    let mut hi_rem = slhs.total_width;
                    while hi_rem > 0 {
                        let cw = b.min(hi_rem);
                        let lo = hi_rem - cw;
                        chunks.push(Expr::Slice {
                            base: Box::new(rhs.clone()),
                            lo,
                            lo_dyn: None,
                            ty: Ty::unsigned(cw),
                        });
                        hi_rem = lo;
                    }
                    chunks.reverse();
                    if chunks.len() > 1 {
                        rhs = Expr::Concat {
                            parts: chunks,
                            ty: total_ty,
                        };
                    }
                }
            }
            let mut lvs = Vec::new();
            for p in &slhs.parts {
                let Some(mut plvs) = self.lvals(&arena, *p, ctx) else {
                    return;
                };
                lvs.append(&mut plvs);
            }
            self.assign_lvals(lvs, rhs, nb, out, Some(ctx));
            return;
        }
        let Some(lhs_b) = self.with_binder(ctx, &mut arena, |b| b.bind_self(tree, lhs_n)) else {
            return;
        };
        let lhs_rty = arena.get(lhs_b).ty.clone();
        if matches!(lhs_rty, RtlType::UnpackedArray { .. }) && (op == "=" || op == "<=") {
            if let Some(rn) = rhs_n {
                self.array_assignment(tree, &arena, lhs_b, rn, nb, ctx, out, loc);
            }
            return;
        }
        if matches!(
            lhs_rty,
            RtlType::UnpackedStruct {
                is_union: false,
                ..
            }
        ) && (op == "=" || op == "<=")
        {
            if let Some(rn) = rhs_n {
                self.struct_assignment(tree, &arena, lhs_b, rn, nb, ctx, out, loc);
            }
            return;
        }
        let Some(lty) = ity(&lhs_rty) else {
            self.err(
                loc,
                "assignment target must be a packed integral value (unpacked struct assignments are not supported)",
            );
            return;
        };
        let Some(lvs) = self.lvals(&arena, lhs_b, ctx) else {
            return;
        };

        let rhs = if op == "=" || op == "<=" {
            let Some(rn) = rhs_n else { return };
            let Some(e) = self.lower_expr_assigned(tree, rn, &lhs_rty, ctx) else {
                return;
            };
            coerce(e, lty)
        } else {
            // Compound assignment `a op= b` is `a = a op b`.
            if lvs.len() != 1 {
                self.err(loc, "compound assignment to a concatenation");
                return;
            }
            let Some(cur) = self.conv(&arena, lhs_b, ctx) else {
                return;
            };
            let bop = match op {
                "+=" => BinOp::Add,
                "-=" => BinOp::Sub,
                "*=" => BinOp::Mul,
                "/=" => BinOp::Div,
                "%=" => BinOp::Mod,
                "&=" => BinOp::BitAnd,
                "|=" => BinOp::BitOr,
                "^=" => BinOp::BitXor,
                "<<=" | "<<<=" => BinOp::Shl,
                ">>=" => BinOp::LShr,
                ">>>=" => BinOp::AShr,
                _ => {
                    self.err(loc, format!("assignment operator '{op}' is not supported"));
                    return;
                }
            };
            match rhs_n {
                None => {
                    let one = Expr::konst(lty, 1);
                    bin(bop, cur, one, lty)
                }
                Some(rn) if matches!(bop, BinOp::Shl | BinOp::LShr | BinOp::AShr) => {
                    let b = self.with_binder(ctx, &mut arena, |b| b.bind_self(tree, rn));
                    let Some(r) = b.and_then(|e| self.conv(&arena, e, ctx)) else {
                        return;
                    };
                    let rt = r.ty();
                    bin(bop, cur, coerce(r, Ty::unsigned(rt.w)), lty)
                }
                Some(rn) => {
                    let shape = self.with_binder(ctx, &mut arena, |b| b.peek_self_shape(tree, rn));
                    let Some((rw, rs, _)) = shape else { return };
                    let cty = Ty::new(lty.w.max(rw), lty.s && rs);
                    let b = self.with_binder(ctx, &mut arena, |b| {
                        b.bind_with_context(tree, rn, cty.w, cty.s)
                    });
                    let Some(r) = b.and_then(|e| self.conv(&arena, e, ctx)) else {
                        return;
                    };
                    coerce(bin(bop, coerce_ctx(cur, cty), coerce_ctx(r, cty), cty), lty)
                }
            }
        };
        self.assign_lvals(lvs, rhs, nb, out, Some(ctx));
    }

    /// Whole unpacked array assignment: a copy from another array of the same shape, or an
    /// assignment pattern over a one-dimensional array.
    #[allow(clippy::too_many_arguments)]
    fn array_assignment(
        &mut self,
        tree: usize,
        arena: &ExprArena,
        lhs_b: ExprId,
        rhs_n: NodeId,
        nb: bool,
        ctx: &mut Ctx,
        out: &mut Vec<Stmt>,
        loc: Loc,
    ) {
        let ExprKind::Symbol(lsid) = &arena.get(lhs_b).kind else {
            self.err(
                loc,
                "assignment to part of a multi-dimensional array is not supported",
            );
            return;
        };
        let Some(lname) = self.sym_name(*lsid, ctx, loc) else {
            return;
        };
        let Some(linfo) = self.m.sigs.get(&lname).cloned() else {
            return;
        };
        if linfo.is_input {
            self.err(loc, format!("assignment to input port '{lname}'"));
            return;
        }
        let lhs_rty = arena.get(lhs_b).ty.clone();
        let mut a2 = ExprArena::new();
        let Some(rb) = self.with_binder(ctx, &mut a2, |b| b.bind_assigned(tree, rhs_n, &lhs_rty))
        else {
            return;
        };
        let elem = |name: &str, idx: Vec<Expr>, ty: Ty| Lval {
            base: LvBase::Elem {
                name: name.to_string(),
                idx,
                ty,
            },
            sel: None,
        };
        match a2.get(rb).kind.clone() {
            ExprKind::Symbol(rsid) => {
                let Some(rname) = self.sym_name(rsid, ctx, loc) else {
                    return;
                };
                let Some(rinfo) = self.m.sigs.get(&rname).cloned() else {
                    return;
                };
                if rinfo.dims != linfo.dims {
                    self.err(loc, "array assignment between arrays of different shapes");
                    return;
                }
                // One loop per dimension.
                let mut names = Vec::new();
                for _ in &linfo.dims {
                    let n = self.new_local(
                        ctx,
                        "_i",
                        RtlType::Integral {
                            width: 32,
                            signed: true,
                            four_state: false,
                        },
                        Ty::INT,
                    );
                    ctx.locals.pop();
                    names.push(n);
                }
                let lhs_idx: Vec<Expr> = names
                    .iter()
                    .map(|n| Expr::Local {
                        name: n.clone(),
                        ty: Ty::INT,
                    })
                    .collect();
                // IEEE 1800-2023 §7.6: unpacked array assignment maps elements left-to-right in
                // declared index order. When a dimension's ascending/descending direction differs
                // between LHS and RHS, reverse the normalized flat index `i -> (len - 1) - i`.
                let rhs_idx: Vec<Expr> = names
                    .iter()
                    .enumerate()
                    .map(|(k, n)| {
                        let var = Expr::Local {
                            name: n.clone(),
                            ty: Ty::INT,
                        };
                        let l_desc = linfo
                            .dim_bounds
                            .get(k)
                            .is_some_and(|&(l, r)| l > r);
                        let r_desc = rinfo
                            .dim_bounds
                            .get(k)
                            .is_some_and(|&(l, r)| l > r);
                        if l_desc == r_desc {
                            var
                        } else {
                            bin(
                                BinOp::Sub,
                                Expr::konst(Ty::INT, (linfo.dims[k] - 1) as u64),
                                var,
                                Ty::INT,
                            )
                        }
                    })
                    .collect();
                let mut body = vec![Stmt::Assign {
                    lhs: elem(&lname, lhs_idx, linfo.ty),
                    rhs: coerce(
                        Expr::Elem {
                            name: rname,
                            idx: rhs_idx,
                            ty: rinfo.ty,
                        },
                        linfo.ty,
                    ),
                    nonblocking: nb,
                }];
                for (k, n) in names.iter().enumerate().rev() {
                    let var = || Expr::Local {
                        name: n.clone(),
                        ty: Ty::INT,
                    };
                    let set = |rhs: Expr| Stmt::Assign {
                        lhs: Lval {
                            base: LvBase::Local {
                                name: n.clone(),
                                ty: Ty::INT,
                            },
                            sel: None,
                        },
                        rhs,
                        nonblocking: false,
                    };
                    body = vec![Stmt::For {
                        init: vec![set(Expr::konst(Ty::INT, 0))],
                        cond: bin(
                            BinOp::Lt,
                            var(),
                            Expr::konst(Ty::INT, linfo.dims[k] as u64),
                            Ty::BIT,
                        ),
                        step: vec![set(bin(
                            BinOp::Add,
                            var(),
                            Expr::konst(Ty::INT, 1),
                            Ty::INT,
                        ))],
                        body,
                    }];
                }
                out.extend(body);
            }
            ExprKind::AssignPattern(items) if linfo.dims.len() == 1 => {
                let n = linfo.dims[0] as usize;
                let default = items
                    .iter()
                    .find(|(k, _)| k.as_deref() == Some("default"))
                    .map(|(_, e)| *e);
                let positional: Vec<ExprId> = items
                    .iter()
                    .filter(|(k, _)| k.is_none())
                    .map(|(_, e)| *e)
                    .collect();
                if items.iter().any(|(k, _)| k.as_ref().is_some_and(|k| k != "default"))
                    || (default.is_none() && positional.len() != n)
                    || (default.is_some() && !positional.is_empty())
                {
                    self.err(
                        loc,
                        "array assignment pattern must list every element or use only 'default'",
                    );
                    return;
                }
                if n > 4096 {
                    self.err(loc, "array assignment pattern over more than 4096 elements");
                    return;
                }
                let sources: Vec<ExprId> = match default {
                    Some(d) => vec![d; n],
                    None => positional,
                };
                let descending = linfo
                    .dim_bounds
                    .first()
                    .is_some_and(|&(left, right)| left > right);
                for (k, &src) in sources.iter().enumerate() {
                    let Some(v) = self.conv(&a2, src, ctx) else {
                        return;
                    };
                    let flat = if descending { n - 1 - k } else { k };
                    out.push(Stmt::Assign {
                        lhs: elem(&lname, vec![Expr::konst(Ty::INT, flat as u64)], linfo.ty),
                        rhs: coerce(v, linfo.ty),
                        nonblocking: nb,
                    });
                }
            }
            _ => self.err(
                loc,
                "array assignment needs a whole array of the same shape or an assignment pattern on the right",
            ),
        }
    }

    /// Walks nested unpacked struct `Member` nodes down to the root `Symbol` or `Local`.
    fn resolve_unpacked_root(
        &mut self,
        a: &ExprArena,
        id: ExprId,
        ctx: &Ctx,
        loc: Loc,
    ) -> Option<(UnpackedRoot, Vec<String>)> {
        let mut path = Vec::new();
        let mut cur = id;
        loop {
            match &a.get(cur).kind {
                ExprKind::Member {
                    base,
                    field,
                    packed_slice: None,
                } => {
                    path.push(field.clone());
                    cur = *base;
                }
                ExprKind::Symbol(sid) => {
                    let sym = self.design.symbol(*sid);
                    if sym.instance != ctx.inst {
                        self.err(
                            loc,
                            format!(
                                "hierarchical reference to '{}' is not supported",
                                sym.full_path
                            ),
                        );
                        return None;
                    }
                    path.reverse();
                    return Some((UnpackedRoot::Sym(*sid), path));
                }
                ExprKind::Local(lid) => {
                    path.reverse();
                    return Some((UnpackedRoot::Local(lid.0), path));
                }
                _ => return None,
            }
        }
    }

    /// Resolves an unpacked struct leaf field expression to its scalarized `LvBase`.
    fn resolve_unpacked_leaf(
        &mut self,
        a: &ExprArena,
        id: ExprId,
        ctx: &Ctx,
        for_write: bool,
    ) -> Option<LvBase> {
        let loc = a.get(id).loc;
        let Some((root, path)) = self.resolve_unpacked_root(a, id, ctx, loc) else {
            self.err(loc, "unpacked struct members are not supported here");
            return None;
        };
        match root {
            UnpackedRoot::Sym(sid) => {
                let Some(name) = self.m.unpacked_structs.get(&(sid, path)).cloned() else {
                    self.err(loc, "unknown unpacked struct field");
                    return None;
                };
                let info = self.m.sigs.get(&name)?.clone();
                if for_write && info.is_input {
                    self.err(loc, format!("assignment to input port '{name}'"));
                    return None;
                }
                Some(LvBase::Sig { name, ty: info.ty })
            }
            UnpackedRoot::Local(lid) => {
                if for_write && ctx.readonly_locals.contains(&lid) {
                    self.err(
                        loc,
                        "cannot assign to a read-only 'foreach' loop index variable (IEEE 1800-2023 §12.7.3)",
                    );
                    return None;
                }
                let Some((name, ty)) = ctx.local_unpacked_structs.get(&(lid, path)).cloned() else {
                    self.err(loc, "unknown local unpacked struct field");
                    return None;
                };
                Some(LvBase::Local { name, ty })
            }
        }
    }

    /// Whole or sub-struct unpacked struct assignment: copy from another unpacked struct,
    /// conditional expression, or assignment pattern.
    #[allow(clippy::too_many_arguments)]
    fn struct_assignment(
        &mut self,
        tree: usize,
        arena: &ExprArena,
        lhs_b: ExprId,
        rhs_n: NodeId,
        nb: bool,
        ctx: &mut Ctx,
        out: &mut Vec<Stmt>,
        loc: Loc,
    ) {
        let Some((root, prefix)) = self.resolve_unpacked_root(arena, lhs_b, ctx, loc) else {
            self.err(loc, "unsupported unpacked struct assignment target");
            return;
        };
        let lhs_rty = arena.get(lhs_b).ty.clone();
        let mut a2 = ExprArena::new();
        let rb_try = {
            let mut b = ExprBinder::new(
                self.trees,
                self.design,
                ctx.inst,
                &ctx.prefix,
                &ctx.gen_consts,
                &mut a2,
            );
            for (n, l) in &ctx.locals {
                b.insert_local(n.clone(), l.clone());
            }
            let r = b.bind_assigned(tree, rhs_n, &lhs_rty);
            if b.diags.is_empty() {
                r
            } else {
                None
            }
        };
        let rb = match rb_try {
            Some(r) => r,
            None => {
                // Fallback for structurally identical unpacked structs when a local typedef
                // drops its nominal name in `resolve_subroutine_dtype`.
                a2 = ExprArena::new();
                let Some(r) = self.with_binder(ctx, &mut a2, |b| b.bind_self(tree, rhs_n)) else {
                    return;
                };
                let rhs_rty = &a2.get(r).ty;
                let compat = match (
                    flatten_unpacked_struct(&lhs_rty),
                    flatten_unpacked_struct(rhs_rty),
                ) {
                    (Some(lf), Some(rf)) => {
                        lf.len() == rf.len()
                            && lf
                                .iter()
                                .zip(rf.iter())
                                .all(|((lp, _, lt), (rp, _, rt))| lp == rp && lt.w == rt.w)
                    }
                    _ => false,
                };
                if !compat {
                    self.err(loc, "incompatible types in unpacked aggregate assignment");
                    return;
                }
                r
            }
        };
        self.assign_unpacked_struct_rhs(&a2, &root, &prefix, &lhs_rty, rb, nb, ctx, out, loc);
    }

    /// Expands an assignment of bound `rhs_id` (type `rty`) into all leaf signals/locals under
    /// `(root, prefix)`.
    #[allow(clippy::too_many_arguments)]
    fn assign_unpacked_struct_rhs(
        &mut self,
        a: &ExprArena,
        root: &UnpackedRoot,
        prefix: &[String],
        rty: &RtlType,
        rhs_id: ExprId,
        nb: bool,
        ctx: &mut Ctx,
        out: &mut Vec<Stmt>,
        loc: Loc,
    ) {
        let make_lhs = |lw: &mut Self, full_path: Vec<String>| -> Option<Lval> {
            match root {
                UnpackedRoot::Sym(sid) => {
                    let name = lw.m.unpacked_structs.get(&(*sid, full_path)).cloned()?;
                    let info = lw.m.sigs.get(&name)?;
                    Some(Lval {
                        base: LvBase::Sig { name, ty: info.ty },
                        sel: None,
                    })
                }
                UnpackedRoot::Local(lid) => {
                    let (name, ty) = ctx
                        .local_unpacked_structs
                        .get(&(*lid, full_path))
                        .cloned()?;
                    Some(Lval {
                        base: LvBase::Local { name, ty },
                        sel: None,
                    })
                }
            }
        };

        if let Some(lty) = ity(rty) {
            let Some(lv) = make_lhs(self, prefix.to_vec()) else {
                self.err(loc, "unknown unpacked struct leaf field");
                return;
            };
            let Some(val) = self.conv(a, rhs_id, ctx) else {
                return;
            };
            let nonblocking = nb && !matches!(lv.base, LvBase::Local { .. });
            out.push(Stmt::Assign {
                lhs: lv,
                rhs: coerce(val, lty),
                nonblocking,
            });
            return;
        }

        let RtlType::UnpackedStruct {
            is_union: false,
            fields,
            ..
        } = rty
        else {
            self.err(loc, "unsupported unpacked struct type in assignment");
            return;
        };

        match &a.get(rhs_id).kind.clone() {
            ExprKind::Cond {
                cond,
                then_val,
                else_val,
            } => {
                let Some(c) = self.conv(a, *cond, ctx).map(truth) else {
                    return;
                };
                let mut then_s = Vec::new();
                let mut else_s = Vec::new();
                self.assign_unpacked_struct_rhs(
                    a,
                    root,
                    prefix,
                    rty,
                    *then_val,
                    nb,
                    ctx,
                    &mut then_s,
                    loc,
                );
                self.assign_unpacked_struct_rhs(
                    a,
                    root,
                    prefix,
                    rty,
                    *else_val,
                    nb,
                    ctx,
                    &mut else_s,
                    loc,
                );
                out.push(Stmt::If {
                    cond: c,
                    then_s,
                    else_s,
                });
            }
            ExprKind::AssignPattern(items) => {
                let default = items
                    .iter()
                    .find(|(k, _)| k.as_deref() == Some("default"))
                    .map(|(_, e)| *e);
                let has_named = items
                    .iter()
                    .any(|(k, _)| k.as_deref().is_some_and(|k| k != "default"));
                let positional: Vec<ExprId> = items
                    .iter()
                    .filter(|(k, _)| k.is_none())
                    .map(|(_, e)| *e)
                    .collect();
                for (idx, (fname, fty)) in fields.iter().enumerate() {
                    let field_rhs = if has_named {
                        items
                            .iter()
                            .find(|(k, _)| k.as_deref() == Some(fname.as_str()))
                            .map(|(_, e)| *e)
                            .or(default)
                    } else {
                        positional.get(idx).copied().or(default)
                    };
                    let Some(frhs) = field_rhs else {
                        self.err(
                            loc,
                            format!(
                                "missing field '{fname}' in unpacked struct assignment pattern"
                            ),
                        );
                        return;
                    };
                    let mut sub_prefix = prefix.to_vec();
                    sub_prefix.push(fname.clone());
                    self.assign_unpacked_struct_rhs(
                        a,
                        root,
                        &sub_prefix,
                        fty,
                        frhs,
                        nb,
                        ctx,
                        out,
                        loc,
                    );
                }
            }
            ExprKind::Symbol(_)
            | ExprKind::Local(_)
            | ExprKind::Member {
                packed_slice: None, ..
            } => {
                let Some((src_root, src_prefix)) = self.resolve_unpacked_root(a, rhs_id, ctx, loc)
                else {
                    self.err(loc, "unsupported unpacked struct source expression");
                    return;
                };
                let Some(leaves) = flatten_unpacked_struct(rty) else {
                    self.err(loc, "unsupported unpacked struct type in assignment");
                    return;
                };
                for (rel_path, _frty, fty) in leaves {
                    let mut dst_path = prefix.to_vec();
                    dst_path.extend(rel_path.iter().cloned());
                    let mut src_path = src_prefix.clone();
                    src_path.extend(rel_path);
                    let Some(lv) = make_lhs(self, dst_path) else {
                        self.err(loc, "unknown unpacked struct target field");
                        return;
                    };
                    let src_expr = match &src_root {
                        UnpackedRoot::Sym(sid) => {
                            let Some(sname) =
                                self.m.unpacked_structs.get(&(*sid, src_path)).cloned()
                            else {
                                self.err(loc, "unknown unpacked struct source field");
                                return;
                            };
                            let sty = self.m.sigs.get(&sname).map(|s| s.ty).unwrap_or(fty);
                            Expr::Sig {
                                name: sname,
                                ty: sty,
                            }
                        }
                        UnpackedRoot::Local(lid) => {
                            let Some((sname, sty)) =
                                ctx.local_unpacked_structs.get(&(*lid, src_path)).cloned()
                            else {
                                self.err(loc, "unknown local unpacked struct source field");
                                return;
                            };
                            Expr::Local {
                                name: sname,
                                ty: sty,
                            }
                        }
                    };
                    let nonblocking = nb && !matches!(lv.base, LvBase::Local { .. });
                    out.push(Stmt::Assign {
                        lhs: lv,
                        rhs: coerce(src_expr, fty),
                        nonblocking,
                    });
                }
            }
            _ => {
                self.err(
                    loc,
                    "unpacked struct assignment needs a struct value, ternary, or assignment pattern on the right",
                );
            }
        }
    }

    /// Lowers an RHS expression assigned to `lhs_rty`, handling both standard `svlang` binding
    /// and runtime `**` (exponentiation with non-constant exponent per IEEE 1800-2023 §11.4.3).
    fn lower_expr_assigned(
        &mut self,
        tree: usize,
        rn: NodeId,
        lhs_rty: &RtlType,
        ctx: &Ctx,
    ) -> Option<Expr> {
        if !contains_pow_expr(&self.trees[tree], rn) {
            let mut arena = ExprArena::new();
            let b = self.with_binder(ctx, &mut arena, |b| b.bind_assigned(tree, rn, lhs_rty))?;
            return self.conv(&arena, b, ctx);
        }
        // Try standard svlang binding silently first (handles constant-folded `**` and `2**u`).
        let mut arena = ExprArena::new();
        let tried = {
            let mut b = ExprBinder::new(
                self.trees,
                self.design,
                ctx.inst,
                &ctx.prefix,
                &ctx.gen_consts,
                &mut arena,
            );
            for (n, l) in &ctx.locals {
                b.insert_local(n.clone(), l.clone());
            }
            let r = b.bind_assigned(tree, rn, lhs_rty);
            if b.diags.is_empty() {
                r
            } else {
                None
            }
        };
        if let Some(e) = tried {
            return self.conv(&arena, e, ctx);
        }
        let lty = ity(lhs_rty)?;
        let self_ty = self.peek_pow_self_shape(tree, rn, ctx)?;
        let rhs_ctx = Ty::new(lty.w.max(self_ty.w), self_ty.s);
        let e = self.lower_pow_node(tree, rn, Some(rhs_ctx), ctx)?;
        Some(coerce(e, lty))
    }

    /// Computes self-determined `(width, signed)` for an expression tree that may contain `**`.
    fn peek_pow_self_shape(&mut self, tree: usize, mut node: NodeId, ctx: &Ctx) -> Option<Ty> {
        let t = &self.trees[tree];
        while t.kind(node) == SyntaxKind::ParenExpr {
            let kids = expr_kids_of(t, node);
            node = *kids.first()?;
        }
        if !contains_pow_expr(t, node) {
            let mut arena = ExprArena::new();
            let (w, s, _) = self.with_binder(ctx, &mut arena, |b| b.peek_self_shape(tree, node))?;
            return Some(Ty::new(w, s));
        }
        let kids = expr_kids_of(t, node);
        match t.kind(node) {
            SyntaxKind::BinaryExpr => {
                let op = own_toks(t, node).first().copied()?;
                let (ln, rn) = (*kids.first()?, *kids.get(1)?);
                match op {
                    "**" | "<<" | "<<<" | ">>" | ">>>" => self.peek_pow_self_shape(tree, ln, ctx),
                    "==" | "!=" | "===" | "!==" | "==?" | "!=?" | "<" | "<=" | ">" | ">="
                    | "&&" | "||" | "->" | "<->" => Some(Ty::BIT),
                    _ => {
                        let lt = self.peek_pow_self_shape(tree, ln, ctx)?;
                        let rt = self.peek_pow_self_shape(tree, rn, ctx)?;
                        Some(Ty::new(lt.w.max(rt.w), lt.s && rt.s))
                    }
                }
            }
            SyntaxKind::PrefixExpr => {
                let op = own_toks(t, node).first().copied()?;
                let an = *kids.first()?;
                match op {
                    "!" | "&" | "~&" | "|" | "~|" | "^" | "~^" | "^~" => Some(Ty::BIT),
                    _ => self.peek_pow_self_shape(tree, an, ctx),
                }
            }
            SyntaxKind::CondExpr => {
                let (tn, en) = (*kids.get(1)?, *kids.get(2)?);
                let tt = self.peek_pow_self_shape(tree, tn, ctx)?;
                let et = self.peek_pow_self_shape(tree, en, ctx)?;
                Some(Ty::new(tt.w.max(et.w), tt.s && et.s))
            }
            SyntaxKind::ConcatExpr => {
                let mut total = 0u32;
                for k in kids {
                    total += self.peek_pow_self_shape(tree, k, ctx)?.w;
                }
                Some(Ty::unsigned(total.max(1)))
            }
            _ => None,
        }
    }

    /// Recursively lowers a CST expression containing runtime `**` using IEEE 1800-2023 width
    /// and signedness rules (`lhs` context-determined, `rhs` of `**` strictly self-determined).
    fn lower_pow_node(
        &mut self,
        tree: usize,
        mut node: NodeId,
        ctx_ty: Option<Ty>,
        ctx: &Ctx,
    ) -> Option<Expr> {
        let t = &self.trees[tree];
        while t.kind(node) == SyntaxKind::ParenExpr {
            let kids = expr_kids_of(t, node);
            node = *kids.first()?;
        }
        if !contains_pow_expr(t, node) {
            let mut arena = ExprArena::new();
            let b = match ctx_ty {
                Some(ct) => self.with_binder(ctx, &mut arena, |b| {
                    b.bind_with_context(tree, node, ct.w, ct.s)
                }),
                None => self.with_binder(ctx, &mut arena, |b| b.bind_self(tree, node)),
            }?;
            let e = self.conv(&arena, b, ctx)?;
            return Some(match ctx_ty {
                Some(ct) => coerce_ctx(e, ct),
                None => e,
            });
        }
        let loc = self.node_loc(ctx, tree, node);
        let t = &self.trees[tree];
        let kids = expr_kids_of(t, node);
        match t.kind(node) {
            SyntaxKind::BinaryExpr => {
                let op = own_toks(t, node).first().copied()?;
                let (ln, rn) = (*kids.first()?, *kids.get(1)?);
                match op {
                    "**" => {
                        let ls = self.peek_pow_self_shape(tree, ln, ctx)?;
                        let target = ctx_ty.unwrap_or(ls);
                        let l = self.lower_pow_node(tree, ln, Some(target), ctx)?;
                        let r = self.lower_pow_node(tree, rn, None, ctx)?;
                        Some(bin(BinOp::Pow, coerce_ctx(l, target), r, target))
                    }
                    "<<" | "<<<" | ">>" | ">>>" => {
                        let ls = self.peek_pow_self_shape(tree, ln, ctx)?;
                        let target = ctx_ty.unwrap_or(ls);
                        let l = self.lower_pow_node(tree, ln, Some(target), ctx)?;
                        let r = self.lower_pow_node(tree, rn, None, ctx)?;
                        let rt = r.ty();
                        let bop = match op {
                            "<<" | "<<<" => BinOp::Shl,
                            ">>" => BinOp::LShr,
                            _ if target.s => BinOp::AShr,
                            _ => BinOp::LShr,
                        };
                        Some(bin(
                            bop,
                            coerce_ctx(l, target),
                            coerce(r, Ty::unsigned(rt.w)),
                            target,
                        ))
                    }
                    "+" | "-" | "*" | "/" | "%" | "&" | "|" | "^" | "~^" | "^~" => {
                        let ls = self.peek_pow_self_shape(tree, ln, ctx)?;
                        let rs = self.peek_pow_self_shape(tree, rn, ctx)?;
                        let own = Ty::new(ls.w.max(rs.w), ls.s && rs.s);
                        let target = match ctx_ty {
                            Some(ct) => Ty::new(ct.w.max(own.w), ct.s),
                            None => own,
                        };
                        let l = self.lower_pow_node(tree, ln, Some(target), ctx)?;
                        let r = self.lower_pow_node(tree, rn, Some(target), ctx)?;
                        let bop = match op {
                            "+" => BinOp::Add,
                            "-" => BinOp::Sub,
                            "*" => BinOp::Mul,
                            "/" => BinOp::Div,
                            "%" => BinOp::Mod,
                            "&" => BinOp::BitAnd,
                            "|" => BinOp::BitOr,
                            "^" => BinOp::BitXor,
                            _ => BinOp::BitXnor,
                        };
                        let out = bin(bop, coerce_ctx(l, target), coerce_ctx(r, target), target);
                        Some(match ctx_ty {
                            Some(ct) => coerce_ctx(out, ct),
                            None => out,
                        })
                    }
                    "==" | "!=" | "===" | "!==" | "<" | "<=" | ">" | ">=" => {
                        let ls = self.peek_pow_self_shape(tree, ln, ctx)?;
                        let rs = self.peek_pow_self_shape(tree, rn, ctx)?;
                        let op_ctx = Ty::new(ls.w.max(rs.w), ls.s && rs.s);
                        let l = self.lower_pow_node(tree, ln, Some(op_ctx), ctx)?;
                        let r = self.lower_pow_node(tree, rn, Some(op_ctx), ctx)?;
                        let bop = match op {
                            "==" | "===" => BinOp::Eq,
                            "!=" | "!==" => BinOp::Ne,
                            "<" => BinOp::Lt,
                            "<=" => BinOp::Le,
                            ">" => BinOp::Gt,
                            _ => BinOp::Ge,
                        };
                        let cmp = bin(bop, coerce_ctx(l, op_ctx), coerce_ctx(r, op_ctx), Ty::BIT);
                        Some(match ctx_ty {
                            Some(ct) => coerce_ctx(cmp, ct),
                            None => cmp,
                        })
                    }
                    _ => {
                        self.err(loc, format!("unsupported operator '{op}' around '**'"));
                        None
                    }
                }
            }
            SyntaxKind::PrefixExpr => {
                let op = own_toks(t, node).first().copied()?;
                let an = *kids.first()?;
                let s = self.peek_pow_self_shape(tree, an, ctx)?;
                let target = ctx_ty.unwrap_or(s);
                let e = match op {
                    "+" => coerce_ctx(self.lower_pow_node(tree, an, Some(target), ctx)?, target),
                    "-" => Expr::Unary {
                        op: UnOp::Neg,
                        arg: Box::new(coerce_ctx(
                            self.lower_pow_node(tree, an, Some(target), ctx)?,
                            target,
                        )),
                        ty: target,
                    },
                    "~" => Expr::Unary {
                        op: UnOp::BitNot,
                        arg: Box::new(coerce_ctx(
                            self.lower_pow_node(tree, an, Some(target), ctx)?,
                            target,
                        )),
                        ty: target,
                    },
                    "!" => lnot(truth(self.lower_pow_node(tree, an, None, ctx)?)),
                    _ => {
                        self.err(
                            loc,
                            format!("unsupported unary operator '{op}' around '**'"),
                        );
                        return None;
                    }
                };
                Some(match ctx_ty {
                    Some(ct) => coerce_ctx(e, ct),
                    None => e,
                })
            }
            SyntaxKind::CondExpr => {
                let (cn, tn, en) = (*kids.first()?, *kids.get(1)?, *kids.get(2)?);
                let c = truth(self.lower_pow_node(tree, cn, None, ctx)?);
                let ts = self.peek_pow_self_shape(tree, tn, ctx)?;
                let es = self.peek_pow_self_shape(tree, en, ctx)?;
                let own = Ty::new(ts.w.max(es.w), ts.s && es.s);
                let target = match ctx_ty {
                    Some(ct) => Ty::new(ct.w.max(own.w), ct.s),
                    None => own,
                };
                let t_e = self.lower_pow_node(tree, tn, Some(target), ctx)?;
                let e_e = self.lower_pow_node(tree, en, Some(target), ctx)?;
                let out = Expr::Cond {
                    cond: Box::new(c),
                    then_e: Box::new(coerce_ctx(t_e, target)),
                    else_e: Box::new(coerce_ctx(e_e, target)),
                    ty: target,
                };
                Some(match ctx_ty {
                    Some(ct) => coerce_ctx(out, ct),
                    None => out,
                })
            }
            SyntaxKind::ConcatExpr => {
                let mut ps = Vec::new();
                for k in kids {
                    ps.push(self.lower_pow_node(tree, k, None, ctx)?);
                }
                let total: u32 = ps.iter().map(|p| p.ty().w).sum();
                let out = if ps.len() == 1 {
                    coerce(ps.pop().expect("one part"), Ty::unsigned(total))
                } else {
                    Expr::Concat {
                        parts: ps,
                        ty: Ty::unsigned(total),
                    }
                };
                Some(match ctx_ty {
                    Some(ct) => coerce_ctx(out, ct),
                    None => out,
                })
            }
            _ => {
                self.err(loc, "unsupported expression form around '**'");
                None
            }
        }
    }

    /// Emits the assignment of `rhs` to one target, or to the parts of a concatenation.
    fn assign_lvals(
        &mut self,
        lvs: Vec<Lval>,
        rhs: Expr,
        nb: bool,
        out: &mut Vec<Stmt>,
        ctx: Option<&mut Ctx>,
    ) {
        let width = |lv: &Lval| lv.sel.as_ref().map(|s| s.w).unwrap_or(lv.base.ty().w);
        let target_ty = |lv: &Lval| match &lv.sel {
            Some(s) => Ty::unsigned(s.w),
            None => lv.base.ty(),
        };
        if lvs.len() == 1 {
            let lv = lvs.into_iter().next().expect("one lvalue");
            let tt = target_ty(&lv);
            let nonblocking = nb && !matches!(lv.base, LvBase::Local { .. });
            out.push(Stmt::Assign {
                rhs: coerce(rhs, tt),
                lhs: lv,
                nonblocking,
            });
            return;
        }
        let total: u32 = lvs.iter().map(width).sum();
        let tty = Ty::unsigned(total);
        let rhs = coerce(rhs, tty);
        // Evaluate the right-hand side once, then distribute its slices.
        let src = match (&rhs, ctx) {
            (Expr::Sig { .. } | Expr::Local { .. } | Expr::Const { .. }, _) | (_, None) => rhs,
            (_, Some(ctx)) => {
                let rty = RtlType::Integral {
                    width: total,
                    signed: false,
                    four_state: true,
                };
                let name = self.new_local(ctx, "_cat", rty, tty);
                // The temporary is not a source-level name.
                ctx.locals.pop();
                out.push(Stmt::Assign {
                    lhs: Lval {
                        base: LvBase::Local {
                            name: name.clone(),
                            ty: tty,
                        },
                        sel: None,
                    },
                    rhs,
                    nonblocking: false,
                });
                Expr::Local { name, ty: tty }
            }
        };
        let mut hi = total;
        for lv in lvs {
            let w = width(&lv);
            let lo = hi - w;
            let part = Expr::Slice {
                base: Box::new(src.clone()),
                lo,
                lo_dyn: None,
                ty: Ty::unsigned(w),
            };
            let tt = target_ty(&lv);
            let nonblocking = nb && !matches!(lv.base, LvBase::Local { .. });
            out.push(Stmt::Assign {
                rhs: coerce(part, tt),
                lhs: lv,
                nonblocking,
            });
            hi = lo;
        }
    }

    // ------------------------------------------------------------------
    // Lvalues
    // ------------------------------------------------------------------

    fn lvals(&mut self, a: &ExprArena, id: ExprId, ctx: &Ctx) -> Option<Vec<Lval>> {
        if let ExprKind::Concat(parts) = &a.get(id).kind {
            let mut out = Vec::new();
            for p in parts {
                out.extend(self.lvals(a, *p, ctx)?);
            }
            return Some(out);
        }
        Some(vec![self.lval(a, id, ctx)?])
    }

    fn lval(&mut self, a: &ExprArena, id: ExprId, ctx: &Ctx) -> Option<Lval> {
        let node = a.get(id);
        let loc = node.loc;
        match &node.kind {
            ExprKind::Symbol(sid) => {
                let name = self.sym_name(*sid, ctx, loc)?;
                let info = self.m.sigs.get(&name)?.clone();
                if info.is_input {
                    self.err(loc, format!("assignment to input port '{name}'"));
                    return None;
                }
                if !info.dims.is_empty() {
                    self.err(
                        loc,
                        format!("assignment to the whole array '{name}' is not supported"),
                    );
                    return None;
                }
                Some(Lval {
                    base: LvBase::Sig { name, ty: info.ty },
                    sel: None,
                })
            }
            ExprKind::Local(lid) => {
                if ctx.readonly_locals.contains(&lid.0) {
                    self.err(
                        loc,
                        "cannot assign to a read-only 'foreach' loop index variable (IEEE 1800-2023 §12.7.3)",
                    );
                    return None;
                }
                if let Some((sname, ty)) = ctx.static_local_sigs.get(&lid.0).cloned() {
                    return Some(Lval {
                        base: LvBase::Sig { name: sname, ty },
                        sel: None,
                    });
                }
                let (name, ty) = ctx.local_names.get(&lid.0).cloned().or_else(|| {
                    self.err(loc, "assignment to an unknown local variable");
                    None
                })?;
                Some(Lval {
                    base: LvBase::Local { name, ty },
                    sel: None,
                })
            }
            ExprKind::ArrayIndex { .. } => {
                let (name, idx, ty) = self.array_elem(a, id, ctx)?;
                Some(Lval {
                    base: LvBase::Elem { name, idx, ty },
                    sel: None,
                })
            }
            ExprKind::BitSelect {
                base,
                index,
                bounds,
                elem_width,
            } => {
                let p = self.lval(a, *base, ctx)?;
                let pw = a.get(*base).ty.bit_width().unwrap_or(1);
                let pos = self.norm_index(a, *index, *bounds, *elem_width, 0, pw, ctx)?;
                match pos {
                    Some(pos) => Some(compose(p, pos, *elem_width)),
                    None => {
                        self.err(loc, "constant index is out of range");
                        None
                    }
                }
            }
            ExprKind::PartSelect {
                base,
                lsb,
                bounds,
                elem_width,
                ..
            } => {
                let p = self.lval(a, *base, ctx)?;
                let w = node.ty.bit_width().unwrap_or(1);
                let pw = a.get(*base).ty.bit_width().unwrap_or(1);
                let Some(lo) = const_offset(*lsb, *bounds, *elem_width).filter(|lo| lo + w <= pw)
                else {
                    self.err(loc, "part select is out of range");
                    return None;
                };
                Some(compose(p, Pos { lo, lo_dyn: None }, w))
            }
            ExprKind::IndexedPartSelect {
                base,
                base_idx,
                width,
                ascending,
                bounds,
                elem_width,
            } => {
                let p = self.lval(a, *base, ctx)?;
                let pw = a.get(*base).ty.bit_width().unwrap_or(1);
                let adj = indexed_adjust(*bounds, *width, *ascending);
                let w = width * elem_width;
                let pos = self.norm_index(a, *base_idx, *bounds, *elem_width, adj, pw, ctx)?;
                match pos {
                    Some(pos) => Some(compose(p, pos, w)),
                    None => {
                        self.err(loc, "constant part select is out of range");
                        None
                    }
                }
            }
            ExprKind::Member {
                base,
                packed_slice: Some((lo, w)),
                ..
            } => {
                let p = self.lval(a, *base, ctx)?;
                Some(compose(
                    p,
                    Pos {
                        lo: *lo,
                        lo_dyn: None,
                    },
                    *w,
                ))
            }
            ExprKind::Member {
                packed_slice: None, ..
            } => {
                let base = self.resolve_unpacked_leaf(a, id, ctx, true)?;
                Some(Lval { base, sel: None })
            }
            ExprKind::CastFourState { arg, .. } => self.lval(a, *arg, ctx),
            _ => {
                self.err(loc, "unsupported assignment target");
                None
            }
        }
    }

    fn sym_name(&mut self, sid: SymbolId, ctx: &Ctx, loc: Loc) -> Option<String> {
        let sym = self.design.symbol(sid);
        if sym.instance != ctx.inst {
            self.err(
                loc,
                format!(
                    "hierarchical reference to '{}' is not supported",
                    sym.full_path
                ),
            );
            return None;
        }
        match self.m.sym_names.get(&sid) {
            Some(n) => Some(n.clone()),
            None => {
                self.err(
                    loc,
                    format!("'{}' is not a signal that can be used here", sym.name),
                );
                None
            }
        }
    }

    /// Resolves an unpacked array element reference to `(array name, element offsets, element type)`.
    fn array_elem(
        &mut self,
        a: &ExprArena,
        id: ExprId,
        ctx: &Ctx,
    ) -> Option<(String, Vec<Expr>, Ty)> {
        let loc = a.get(id).loc;
        let mut chain = Vec::new();
        let mut cur = id;
        let sid = loop {
            match &a.get(cur).kind {
                ExprKind::ArrayIndex { base, index, dim } => {
                    chain.push((*index, *dim));
                    cur = *base;
                }
                ExprKind::Symbol(s) => break *s,
                _ => {
                    self.err(
                        loc,
                        "indexing of local or nested unpacked arrays is not supported",
                    );
                    return None;
                }
            }
        };
        chain.reverse();
        let name = self.sym_name(sid, ctx, loc)?;
        let info = self.m.sigs.get(&name)?.clone();
        if chain.len() != info.dims.len() {
            self.err(
                loc,
                format!("array '{name}' must be indexed down to one element"),
            );
            return None;
        }
        let mut idx = Vec::new();
        for (ix, (l, r)) in chain {
            let low = l.min(r);
            let e = self.conv(a, ix, ctx)?;
            let off = if let Some(cv) = &a.get(ix).cval {
                let v = cv.i() - low;
                Expr::konst(Ty::INT, v.clamp(-1, i32::MAX as i128) as u64)
            } else if low == 0 {
                e
            } else {
                let it = index_ty(&e);
                bin(BinOp::Sub, coerce(e, it), Expr::konst(it, low as u64), it)
            };
            idx.push(off);
        }
        Some((name, idx, info.ty))
    }

    /// Normalizes a bit or element index to a zero-based bit position inside the base.
    /// Outer `None` is an error; inner `None` means a constant index outside the base.
    #[allow(clippy::too_many_arguments)]
    fn norm_index(
        &mut self,
        a: &ExprArena,
        index: ExprId,
        bounds: (i128, i128),
        elem_w: u32,
        adj: i128,
        base_w: u32,
        ctx: &Ctx,
    ) -> Option<Option<Pos>> {
        let (left, right) = bounds;
        let desc = left >= right;
        if let Some(cv) = &a.get(index).cval {
            if !cv.known() {
                return Some(None);
            }
            let i = cv.i() + adj;
            let rel = if desc { i - right } else { right - i };
            if rel < 0 {
                return Some(None);
            }
            let lo = rel * elem_w as i128;
            if lo + elem_w as i128 > base_w as i128 {
                return Some(None);
            }
            return Some(Some(Pos {
                lo: lo as u32,
                lo_dyn: None,
            }));
        }
        let e = self.conv(a, index, ctx)?;
        let c = if desc { adj - right } else { right - adj };
        let dynamic = if desc && c == 0 && elem_w == 1 {
            e
        } else {
            let it = index_ty(&e);
            let i = coerce(e, it);
            let k = |v: i128| Expr::konst(it, v as u64);
            let rel = if desc {
                if c == 0 {
                    i
                } else {
                    bin(BinOp::Add, i, k(c), it)
                }
            } else {
                bin(BinOp::Sub, k(c), i, it)
            };
            if elem_w == 1 {
                rel
            } else {
                bin(BinOp::Mul, rel, k(elem_w as i128), it)
            }
        };
        Some(Some(Pos {
            lo: 0,
            lo_dyn: Some(dynamic),
        }))
    }

    // ------------------------------------------------------------------
    // Expressions
    // ------------------------------------------------------------------

    fn conv(&mut self, a: &ExprArena, id: ExprId, ctx: &Ctx) -> Option<Expr> {
        let node = a.get(id);
        let loc = node.loc;
        if matches!(node.ty, RtlType::UnpackedArray { .. }) {
            self.err(loc, "whole unpacked arrays cannot be used in an expression");
            return None;
        }
        let Some(ty) = ity(&node.ty) else {
            self.err(loc, "expression is not a packed integral value");
            return None;
        };
        if let Some(cv) = &node.cval {
            if !matches!(node.kind, ExprKind::UnbasedUnsized(_)) {
                return Some(const_expr(cv, ty));
            }
        }
        match &node.kind {
            ExprKind::Const(cv) => Some(const_expr(cv, ty)),
            ExprKind::UnbasedUnsized(_) => {
                self.err(loc, "unsized literal in a context without a width");
                None
            }
            ExprKind::Symbol(sid) => {
                let sym = self.design.symbol(*sid);
                if matches!(sym.kind, SymbolKind::Param { .. } | SymbolKind::Genvar) {
                    self.err(
                        loc,
                        format!("parameter '{}' has no constant value here", sym.name),
                    );
                    return None;
                }
                let name = self.sym_name(*sid, ctx, loc)?;
                Some(Expr::Sig { name, ty })
            }
            ExprKind::Local(lid) => {
                if let Some((sname, sty)) = ctx.static_local_sigs.get(&lid.0) {
                    return Some(coerce(
                        Expr::Sig {
                            name: sname.clone(),
                            ty: *sty,
                        },
                        ty,
                    ));
                }
                match ctx.local_names.get(&lid.0) {
                    Some((name, lty)) => Some(coerce(
                        Expr::Local {
                            name: name.clone(),
                            ty: *lty,
                        },
                        ty,
                    )),
                    None => {
                        self.err(loc, "reference to an unknown local variable");
                        None
                    }
                }
            }
            ExprKind::Unary { op, arg } => {
                let x = self.conv(a, *arg, ctx)?;
                let un = |op, x: Expr, ty| Expr::Unary {
                    op,
                    arg: Box::new(x),
                    ty,
                };
                Some(match op {
                    UnaryOp::Plus => coerce(x, ty),
                    UnaryOp::Neg => un(UnOp::Neg, coerce(x, ty), ty),
                    UnaryOp::BitNot => un(UnOp::BitNot, coerce(x, ty), ty),
                    UnaryOp::LogNot => coerce(lnot(truth(x)), ty),
                    UnaryOp::RedAnd => coerce(un(UnOp::RedAnd, x, Ty::BIT), ty),
                    UnaryOp::RedOr => coerce(un(UnOp::RedOr, x, Ty::BIT), ty),
                    UnaryOp::RedXor => coerce(un(UnOp::RedXor, x, Ty::BIT), ty),
                    UnaryOp::RedNand => coerce(lnot(un(UnOp::RedAnd, x, Ty::BIT)), ty),
                    UnaryOp::RedNor => coerce(lnot(un(UnOp::RedOr, x, Ty::BIT)), ty),
                    UnaryOp::RedXnor => coerce(lnot(un(UnOp::RedXor, x, Ty::BIT)), ty),
                })
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let l = self.conv(a, *lhs, ctx)?;
                let r = self.conv(a, *rhs, ctx)?;
                use BinaryOp as B;
                Some(match op {
                    B::Add
                    | B::Sub
                    | B::Mul
                    | B::Div
                    | B::Mod
                    | B::BitAnd
                    | B::BitOr
                    | B::BitXor
                    | B::BitXnor => {
                        let o = match op {
                            B::Add => BinOp::Add,
                            B::Sub => BinOp::Sub,
                            B::Mul => BinOp::Mul,
                            B::Div => BinOp::Div,
                            B::Mod => BinOp::Mod,
                            B::BitAnd => BinOp::BitAnd,
                            B::BitOr => BinOp::BitOr,
                            B::BitXor => BinOp::BitXor,
                            _ => BinOp::BitXnor,
                        };
                        bin(o, coerce_ctx(l, ty), coerce_ctx(r, ty), ty)
                    }
                    B::Shl | B::LShr | B::AShr => {
                        let o = match op {
                            B::Shl => BinOp::Shl,
                            B::LShr => BinOp::LShr,
                            _ => BinOp::AShr,
                        };
                        let rt = r.ty();
                        bin(o, coerce_ctx(l, ty), coerce(r, Ty::unsigned(rt.w)), ty)
                    }
                    B::Eq
                    | B::Neq
                    | B::CaseEq
                    | B::CaseNeq
                    | B::WildEq
                    | B::WildNeq
                    | B::Lt
                    | B::Le
                    | B::Gt
                    | B::Ge => {
                        if matches!(op, B::CaseEq | B::CaseNeq) {
                            let lhs_st = expr_unknown_status(a, *lhs);
                            let rhs_st = expr_unknown_status(a, *rhs);
                            match (lhs_st, rhs_st) {
                                (UnknownStatus::Known2State, UnknownStatus::Known2State) => {}
                                (UnknownStatus::DefiniteUnknown, UnknownStatus::Known2State)
                                | (UnknownStatus::Known2State, UnknownStatus::DefiniteUnknown) => {
                                    // In 2-state lowering, a 2-state expression can never
                                    // case-equal an expression guaranteed to contain literal x/z
                                    // bits (IEEE 1800-2023 §11.4.6).
                                    let v = if matches!(op, B::CaseNeq) { 1 } else { 0 };
                                    return Some(Expr::konst(ty, v));
                                }
                                _ => {
                                    self.err(
                                        loc,
                                        "4-state case equality with ambiguous or dual-sided x/z bits is not supported in 2-state lowering",
                                    );
                                    return None;
                                }
                            }
                        }
                        let (lt, rt) = (l.ty(), r.ty());
                        let ct = Ty::new(lt.w.max(rt.w), lt.s && rt.s);
                        let negate = matches!(op, B::WildNeq);
                        let o = match op {
                            B::Eq | B::CaseEq | B::WildEq | B::WildNeq => BinOp::Eq,
                            B::Neq | B::CaseNeq => BinOp::Ne,
                            B::Lt => BinOp::Lt,
                            B::Le => BinOp::Le,
                            B::Gt => BinOp::Gt,
                            _ => BinOp::Ge,
                        };
                        let mut lhs_e = coerce_ctx(l, ct);
                        let mut rhs_e = coerce_ctx(r, ct);
                        if matches!(op, B::WildEq | B::WildNeq) {
                            (lhs_e, rhs_e) =
                                apply_wild_care_mask(lhs_e, rhs_e, a.get(*rhs).cval.as_ref(), ct);
                        }
                        let cmp = bin(o, lhs_e, rhs_e, Ty::BIT);
                        coerce(if negate { lnot(cmp) } else { cmp }, ty)
                    }
                    B::LogAnd => coerce(bin(BinOp::LogAnd, truth(l), truth(r), Ty::BIT), ty),
                    B::LogOr => coerce(bin(BinOp::LogOr, truth(l), truth(r), Ty::BIT), ty),
                    B::LogImp => coerce(bin(BinOp::LogOr, lnot(truth(l)), truth(r), Ty::BIT), ty),
                    B::LogEqv => coerce(bin(BinOp::Eq, truth(l), truth(r), Ty::BIT), ty),
                    B::Pow => bin(BinOp::Pow, coerce_ctx(l, ty), r, ty),
                })
            }
            ExprKind::Cond {
                cond,
                then_val,
                else_val,
            } => {
                let c = truth(self.conv(a, *cond, ctx)?);
                let t = coerce(self.conv(a, *then_val, ctx)?, ty);
                let e = coerce(self.conv(a, *else_val, ctx)?, ty);
                Some(Expr::Cond {
                    cond: Box::new(c),
                    then_e: Box::new(t),
                    else_e: Box::new(e),
                    ty,
                })
            }
            ExprKind::Inside { expr, items } => {
                let x = self.conv(a, *expr, ctx)?;
                let mut acc: Option<Expr> = None;
                for it in items {
                    let term = match it {
                        InsideItem::Single(i) => {
                            let v = self.conv(a, *i, ctx)?;
                            let ct = Ty::new(x.ty().w.max(v.ty().w), x.ty().s && v.ty().s);
                            let (lhs_e, rhs_e) = apply_wild_care_mask(
                                coerce_ctx(x.clone(), ct),
                                coerce_ctx(v, ct),
                                a.get(*i).cval.as_ref(),
                                ct,
                            );
                            bin(BinOp::Eq, lhs_e, rhs_e, Ty::BIT)
                        }
                        InsideItem::Range(lo, hi) => {
                            let l = self.conv(a, *lo, ctx)?;
                            let h = self.conv(a, *hi, ctx)?;
                            let ct = Ty::new(
                                x.ty().w.max(l.ty().w).max(h.ty().w),
                                x.ty().s && l.ty().s && h.ty().s,
                            );
                            bin(
                                BinOp::LogAnd,
                                bin(
                                    BinOp::Ge,
                                    coerce_ctx(x.clone(), ct),
                                    coerce_ctx(l, ct),
                                    Ty::BIT,
                                ),
                                bin(
                                    BinOp::Le,
                                    coerce_ctx(x.clone(), ct),
                                    coerce_ctx(h, ct),
                                    Ty::BIT,
                                ),
                                Ty::BIT,
                            )
                        }
                    };
                    acc = Some(match acc {
                        None => term,
                        Some(p) => bin(BinOp::LogOr, p, term, Ty::BIT),
                    });
                }
                Some(coerce(acc.unwrap_or(Expr::konst(Ty::BIT, 0)), ty))
            }
            ExprKind::Concat(parts) => {
                let mut ps = Vec::new();
                for p in parts {
                    ps.push(self.conv(a, *p, ctx)?);
                }
                let total: u32 = ps.iter().map(|p| p.ty().w).sum();
                if ps.len() == 1 {
                    let only = ps.pop().expect("one part");
                    return Some(coerce(coerce(only, Ty::unsigned(total)), ty));
                }
                Some(coerce(
                    Expr::Concat {
                        parts: ps,
                        ty: Ty::unsigned(total),
                    },
                    ty,
                ))
            }
            ExprKind::Replicate { count, expr } => {
                let x = self.conv(a, *expr, ctx)?;
                let total = x.ty().w * count;
                if *count == 0 {
                    self.err(loc, "zero replication is not supported here");
                    return None;
                }
                Some(coerce(
                    Expr::Repl {
                        count: *count,
                        arg: Box::new(x),
                        ty: Ty::unsigned(total),
                    },
                    ty,
                ))
            }
            ExprKind::Member {
                base,
                packed_slice: Some((lo, w)),
                ..
            } => {
                let b = self.conv(a, *base, ctx)?;
                Some(coerce(
                    Expr::Slice {
                        base: Box::new(b),
                        lo: *lo,
                        lo_dyn: None,
                        ty: Ty::new(*w, ty.s && *w == ty.w),
                    },
                    ty,
                ))
            }
            ExprKind::Member {
                packed_slice: None, ..
            } => {
                let base = self.resolve_unpacked_leaf(a, id, ctx, false)?;
                let e = match base {
                    LvBase::Sig { name, ty: sty } => Expr::Sig { name, ty: sty },
                    LvBase::Local { name, ty: lty } => Expr::Local { name, ty: lty },
                    LvBase::Elem { name, idx, ty: ety } => Expr::Elem { name, idx, ty: ety },
                };
                Some(coerce(e, ty))
            }
            ExprKind::BitSelect {
                base,
                index,
                bounds,
                elem_width,
            } => {
                let b = self.conv(a, *base, ctx)?;
                let pos = self.norm_index(a, *index, *bounds, *elem_width, 0, b.ty().w, ctx)?;
                if pos.is_none() {
                    self.err(
                        loc,
                        "constant select is outside the declared range (it would read x)",
                    );
                    return None;
                }
                Some(slice_of(b, pos, *elem_width, ty))
            }
            ExprKind::PartSelect {
                base,
                lsb,
                bounds,
                elem_width,
                ..
            } => {
                let b = self.conv(a, *base, ctx)?;
                let lo =
                    const_offset(*lsb, *bounds, *elem_width).filter(|lo| lo + ty.w <= b.ty().w);
                if lo.is_none() {
                    self.err(
                        loc,
                        "constant select is outside the declared range (it would read x)",
                    );
                    return None;
                }
                Some(slice_of(b, lo.map(|lo| Pos { lo, lo_dyn: None }), ty.w, ty))
            }
            ExprKind::IndexedPartSelect {
                base,
                base_idx,
                width,
                ascending,
                bounds,
                elem_width,
            } => {
                let b = self.conv(a, *base, ctx)?;
                let adj = indexed_adjust(*bounds, *width, *ascending);
                let pos =
                    self.norm_index(a, *base_idx, *bounds, *elem_width, adj, b.ty().w, ctx)?;
                if pos.is_none() {
                    self.err(
                        loc,
                        "constant select is outside the declared range (it would read x)",
                    );
                    return None;
                }
                Some(slice_of(b, pos, width * elem_width, ty))
            }
            ExprKind::ArrayIndex { base, index, dim } => {
                if let Some(items) = self.const_table(a, *base, ctx) {
                    // Lookup in a constant table (unpacked parameter): a selection chain.
                    let (arena2, elems) = items;
                    let ix = self.conv(a, *index, ctx)?;
                    let it = index_ty(&ix);
                    let ix = coerce(ix, it);
                    let left = dim.0;
                    let step: i128 = if dim.0 <= dim.1 { 1 } else { -1 };
                    let mut acc = Expr::konst(ty, 0);
                    for (k, el) in elems.iter().enumerate().rev() {
                        let v = coerce(self.conv(&arena2, *el, ctx)?, ty);
                        let at = left + step * k as i128;
                        let test = bin(BinOp::Eq, ix.clone(), Expr::konst(it, at as u64), Ty::BIT);
                        acc = Expr::Cond {
                            cond: Box::new(test),
                            then_e: Box::new(v),
                            else_e: Box::new(acc),
                            ty,
                        };
                    }
                    return Some(acc);
                }
                let (name, idx, ety) = self.array_elem(a, id, ctx)?;
                Some(coerce(Expr::Elem { name, idx, ty: ety }, ty))
            }
            ExprKind::Resize { arg, width, signed } => {
                let mut x = self.conv(a, *arg, ctx)?;
                if x.ty().s != *signed {
                    let w = x.ty().w;
                    x = coerce(x, Ty::new(w, *signed));
                }
                Some(coerce(coerce(x, Ty::new(*width, *signed)), ty))
            }
            ExprKind::CastSign { arg, .. } | ExprKind::CastFourState { arg, .. } => {
                let x = self.conv(a, *arg, ctx)?;
                let w = x.ty().w;
                // Same bits, new signedness; a width change here would be a binder bug.
                let x = if w == ty.w {
                    x
                } else {
                    coerce(x, Ty::new(ty.w, false))
                };
                Some(match x {
                    Expr::Const { words, .. } => Expr::Const { ty, words },
                    x if x.ty() == ty => x,
                    x => Expr::Cast {
                        arg: Box::new(x),
                        ty,
                    },
                })
            }
            ExprKind::SysCall { func, args } => {
                let mut xs = Vec::new();
                for g in args {
                    xs.push(self.conv(a, *g, ctx)?);
                }
                let first = xs.into_iter().next();
                let count = |x: Expr| Expr::CountOnes {
                    arg: Box::new(x),
                    ty: Ty::INT,
                };
                match (func, first) {
                    (SysFunc::CountOnes, Some(x)) => Some(coerce(count(x), ty)),
                    (SysFunc::Clog2, Some(x)) => {
                        let w = x.ty().w.max(1);
                        let u_ty = Ty::unsigned(w);
                        let xu = coerce(x, u_ty);
                        let one_u = Expr::konst(u_ty, 1);
                        let vm1 = bin(BinOp::Sub, xu.clone(), one_u.clone(), u_ty);
                        let mut res = Expr::konst(Ty::INT, 0);
                        for bit in 0..w {
                            let b_expr = Expr::Slice {
                                base: Box::new(vm1.clone()),
                                lo: bit,
                                lo_dyn: None,
                                ty: Ty::BIT,
                            };
                            res = Expr::Cond {
                                cond: Box::new(b_expr),
                                then_e: Box::new(Expr::konst(Ty::INT, u64::from(bit + 1))),
                                else_e: Box::new(res),
                                ty: Ty::INT,
                            };
                        }
                        let is_le1 = bin(BinOp::Le, xu, one_u, Ty::BIT);
                        let clog2 = Expr::Cond {
                            cond: Box::new(is_le1),
                            then_e: Box::new(Expr::konst(Ty::INT, 0)),
                            else_e: Box::new(res),
                            ty: Ty::INT,
                        };
                        Some(coerce(clog2, ty))
                    }
                    (SysFunc::OneHot, Some(x)) => Some(coerce(
                        bin(BinOp::Eq, count(x), Expr::konst(Ty::INT, 1), Ty::BIT),
                        ty,
                    )),
                    (SysFunc::OneHot0, Some(x)) => Some(coerce(
                        bin(BinOp::Le, count(x), Expr::konst(Ty::INT, 1), Ty::BIT),
                        ty,
                    )),
                    (SysFunc::IsUnknown, _) => Some(Expr::konst(ty, 0)),
                    (SysFunc::Signed | SysFunc::Unsigned, Some(x)) => {
                        let w = x.ty().w;
                        Some(coerce(coerce(x, Ty::new(w, ty.s)), ty))
                    }
                    _ => {
                        self.err(
                            loc,
                            format!("system function {func:?} needs constant arguments"),
                        );
                        None
                    }
                }
            }
            ExprKind::FuncCall {
                callee,
                callee_inst,
                callee_scope_prefix,
                name,
                args,
            } => {
                let mut xs = Vec::new();
                for g in args {
                    xs.push(self.conv(a, *g, ctx)?);
                }
                let f =
                    self.function(*callee, *callee_inst, callee_scope_prefix, name, ctx, loc)?;
                let func = self.m.functions.iter().find(|x| x.name == f)?;
                let ret = func.ret;
                if xs.len() != func.args.len() {
                    self.err(
                        loc,
                        format!(
                            "call of '{name}' needs default arguments, which are not supported"
                        ),
                    );
                    return None;
                }
                let args = xs
                    .into_iter()
                    .zip(func.args.iter())
                    .map(|(x, f)| coerce(x, f.ty))
                    .collect();
                Some(coerce(
                    Expr::Call {
                        func: f,
                        args,
                        ty: ret,
                    },
                    ty,
                ))
            }
            ExprKind::Sampled { .. } => {
                self.err(
                    loc,
                    "sampled value functions are not part of the synthesizable design",
                );
                None
            }
            ExprKind::AssignPattern(_) => {
                self.err(
                    loc,
                    "assignment patterns with non-constant members are not supported",
                );
                None
            }
            ExprKind::Tagged { .. } | ExprKind::Matches { .. } => {
                self.err(
                    loc,
                    "tagged union expressions and pattern matching are not supported",
                );
                None
            }
        }
    }

    /// Elements of a one-dimensional constant table when `base` is an unpacked parameter or
    /// an assignment pattern, in declaration order, with the arena they are bound in.
    fn const_table(
        &mut self,
        a: &ExprArena,
        base: ExprId,
        ctx: &Ctx,
    ) -> Option<(ExprArena, Vec<ExprId>)> {
        let positional = |items: &[(Option<String>, ExprId)]| {
            items
                .iter()
                .all(|(k, _)| k.is_none())
                .then(|| items.iter().map(|(_, e)| *e).collect::<Vec<_>>())
        };
        match &a.get(base).kind {
            ExprKind::AssignPattern(items) => Some((a.clone(), positional(items)?)),
            ExprKind::Symbol(sid) => {
                let sym = self.design.symbol(*sid);
                if !matches!(sym.kind, SymbolKind::Param { .. }) {
                    return None;
                }
                let (tree, node) = sym.init_node?;
                let ictx = Ctx::new(sym.instance, &sym.init_scope_prefix, &ctx.gen_consts);
                let mut arena = ExprArena::new();
                let ty = sym.ty.clone();
                let b =
                    self.with_binder(&ictx, &mut arena, |b| b.bind_assigned(tree, node, &ty))?;
                let ExprKind::AssignPattern(items) = &arena.get(b).kind else {
                    return None;
                };
                let elems = positional(items)?;
                Some((arena, elems))
            }
            _ => None,
        }
    }

    /// Lowers a function on first use and returns its emitted name.
    fn function(
        &mut self,
        callee: (usize, NodeId),
        callee_inst: Option<InstanceId>,
        prefix: &str,
        name: &str,
        caller: &Ctx,
        loc: Loc,
    ) -> Option<String> {
        let key = (callee.0, callee.1, prefix.to_string());
        if let Some(n) = self.m.func_names.get(&key) {
            if self.m.func_stack.contains(&key) {
                self.err(
                    loc,
                    format!("recursive function '{name}' is not synthesizable"),
                );
                return None;
            }
            return Some(n.clone());
        }
        if callee_inst.is_some_and(|i| i != caller.inst) {
            self.err(
                loc,
                format!("call of function '{name}' in another instance is not supported"),
            );
            return None;
        }
        let (tree, node) = callee;
        let t = &self.trees[tree];
        let owner = callee_inst.unwrap_or(caller.inst);
        let gen_consts: Vec<(String, CVal)> = self
            .design
            .instance(owner)
            .items
            .iter()
            .find(|it| it.tree == tree && it.node == node && it.scope_prefix == prefix)
            .map(|it| it.gen_consts.clone())
            .unwrap_or_default();
        let mut ctx = Ctx::new(owner, prefix, &gen_consts);
        let mut arena = ExprArena::new();
        let rty = self.with_binder(&ctx, &mut arena, |b| {
            b.resolve_function_return_type(tree, node, callee_inst, prefix)
        })?;
        let Some(ret) = ity(&rty) else {
            self.err(
                loc,
                format!("function '{name}' must return a packed integral value"),
            );
            return None;
        };
        let fname = self.m.unique(name);
        self.m.func_names.insert(key.clone(), fname.clone());
        self.m.func_stack.push(key);
        ctx.func_ret = Some(ret);
        ctx.used.insert("_ret".into());

        // The function name is an implicit variable holding the return value.
        let ret_id = LocalId(self.next_local);
        self.next_local += 1;
        ctx.locals.push((
            name.to_string(),
            LocalBinding {
                id: ret_id,
                ty: rty.clone(),
                packed_bounds: None,
                cval: None,
            },
        ));
        ctx.local_names.insert(ret_id.0, ("_ret".into(), ret));

        let mut args = Vec::new();
        let mut ok = true;
        for f in extract_subroutine_formals(t, node) {
            if !matches!(f.dir, PortDir::Input) {
                self.err(
                    loc,
                    format!(
                        "function '{name}' has an output, inout or ref argument, which is not supported"
                    ),
                );
                ok = false;
                continue;
            }
            let mut a2 = ExprArena::new();
            let fty = self.with_binder(&ctx, &mut a2, |b| {
                b.resolve_subroutine_dtype(tree, f.dtype, f.decl, callee_inst, prefix)
            });
            let Some(fty) = fty else {
                ok = false;
                continue;
            };
            let Some(ty) = ity(&fty) else {
                self.err(
                    loc,
                    format!(
                        "argument '{}' of function '{name}' must be a packed integral value",
                        f.name
                    ),
                );
                ok = false;
                continue;
            };
            let cname = self.new_local(&mut ctx, &f.name, fty, ty);
            args.push(LocalVar { name: cname, ty });
        }
        ctx.decls.clear();

        let mut body = Vec::new();
        if let Some(b) = t.child(node, SyntaxKind::Body) {
            for ch in t.children(b) {
                self.stmt(tree, ch, &mut ctx, &mut body);
            }
        }
        self.m.func_stack.pop();
        if !ok {
            return None;
        }
        if writes_signal(&body) {
            self.err(
                loc,
                format!("function '{name}' assigns a module signal, which is not supported"),
            );
            return None;
        }
        self.m.functions.push(hdl::Function {
            name: fname.clone(),
            ret,
            args,
            locals: ctx.decls,
            body,
        });
        Some(fname)
    }
}

fn is_assign_op(op: &str) -> bool {
    matches!(
        op,
        "=" | "<="
            | "+="
            | "-="
            | "*="
            | "/="
            | "%="
            | "&="
            | "|="
            | "^="
            | "<<="
            | ">>="
            | "<<<="
            | ">>>="
    )
}

fn flatten_events(t: &Tree, ev: NodeId, out: &mut Vec<NodeId>) {
    let subs: Vec<NodeId> = t
        .children(ev)
        .filter(|&c| t.kind(c) == SyntaxKind::EventExpr)
        .collect();
    if subs.is_empty() {
        out.push(ev);
    } else {
        for s in subs {
            flatten_events(t, s, out);
        }
    }
}

/// Bit offset of constant index `idx` inside a vector declared with `bounds`.
fn const_offset(idx: i128, bounds: (i128, i128), elem_w: u32) -> Option<u32> {
    let (left, right) = bounds;
    let rel = if left >= right {
        idx - right
    } else {
        right - idx
    };
    if rel < 0 {
        return None;
    }
    u32::try_from(rel * elem_w as i128).ok()
}

/// Offset from the base index of `[b +: w]` / `[b -: w]` to the index of its least significant element.
fn indexed_adjust(bounds: (i128, i128), width: u32, ascending: bool) -> i128 {
    let desc = bounds.0 >= bounds.1;
    let w = width as i128;
    match (desc, ascending) {
        (true, true) => 0,
        (true, false) => -(w - 1),
        (false, true) => w - 1,
        (false, false) => 0,
    }
}

fn slice_of(base: Expr, pos: Option<Pos>, w: u32, ty: Ty) -> Expr {
    let Some(pos) = pos else {
        // A constant select outside the vector reads x, which maps to 0.
        return Expr::konst(ty, 0);
    };
    if let (Expr::Const { words, .. }, None) = (&base, &pos.lo_dyn) {
        let mut out = vec![0u64; w.div_ceil(64) as usize];
        for i in 0..w {
            if get_bit(words, pos.lo + i) {
                set_bit(&mut out, i);
            }
        }
        return coerce(
            Expr::Const {
                ty: Ty::unsigned(w),
                words: out,
            },
            ty,
        );
    }
    if pos.lo == 0 && pos.lo_dyn.is_none() && w == base.ty().w {
        return coerce(coerce(base, Ty::unsigned(w)), ty);
    }
    coerce(
        Expr::Slice {
            base: Box::new(base),
            lo: pos.lo,
            lo_dyn: pos.lo_dyn.map(Box::new),
            ty: Ty::unsigned(w),
        },
        ty,
    )
}

fn compose(mut p: Lval, pos: Pos, w: u32) -> Lval {
    p.sel = Some(match p.sel.take() {
        None => LvSel {
            lo: pos.lo,
            lo_dyn: pos.lo_dyn,
            w,
        },
        Some(s) => LvSel {
            lo: s.lo + pos.lo,
            lo_dyn: add_dyn(s.lo_dyn, pos.lo_dyn),
            w,
        },
    });
    p
}

fn walk_stmts(stmts: &[Stmt], f: &mut dyn FnMut(&Stmt)) {
    for s in stmts {
        f(s);
        match s {
            Stmt::If { then_s, else_s, .. } => {
                walk_stmts(then_s, f);
                walk_stmts(else_s, f);
            }
            Stmt::Case { arms, default, .. } => {
                for a in arms {
                    walk_stmts(&a.body, f);
                }
                if let Some(d) = default {
                    walk_stmts(d, f);
                }
            }
            Stmt::For {
                init, step, body, ..
            } => {
                walk_stmts(init, f);
                walk_stmts(step, f);
                walk_stmts(body, f);
            }
            Stmt::Block { body, .. } => walk_stmts(body, f),
            Stmt::Assign { .. } | Stmt::Return(_) => {}
        }
    }
}

fn first_target(stmts: &[Stmt]) -> Option<String> {
    let mut found = None;
    walk_stmts(stmts, &mut |s| {
        if let Stmt::Assign { lhs, .. } = s {
            if found.is_none() && !matches!(lhs.base, LvBase::Local { .. }) {
                found = Some(lhs.base.name().to_string());
            }
        }
    });
    found
}

fn writes_signal(stmts: &[Stmt]) -> bool {
    let mut w = false;
    walk_stmts(stmts, &mut |s| {
        if let Stmt::Assign { lhs, .. } = s {
            if !matches!(lhs.base, LvBase::Local { .. }) {
                w = true;
            }
        }
    });
    w
}

/// Driver keys of a process: `name` for a plain signal, `name[i][j]` for a constant array
/// element, `name[*]` when the element is selected dynamically.
fn driver_keys(stmts: &[Stmt]) -> HashSet<String> {
    let mut keys = HashSet::new();
    walk_stmts(stmts, &mut |s| {
        if let Stmt::Assign { lhs, .. } = s {
            match &lhs.base {
                LvBase::Sig { name, .. } => {
                    keys.insert(name.clone());
                }
                LvBase::Elem { name, idx, .. } => {
                    let consts: Option<Vec<u64>> = idx.iter().map(|e| e.as_u64()).collect();
                    keys.insert(match consts {
                        Some(c) => format!(
                            "{name}{}",
                            c.iter().map(|i| format!("[{i}]")).collect::<String>()
                        ),
                        None => format!("{name}[*]"),
                    });
                }
                LvBase::Local { .. } => {}
            }
        }
    });
    keys
}

fn conn_key(c: &Conn) -> String {
    format!(
        "{}{}",
        c.sig,
        c.elem.iter().map(|i| format!("[{i}]")).collect::<String>()
    )
}

fn keys_overlap(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (an, bn) = (
        a.split('[').next().unwrap_or(a),
        b.split('[').next().unwrap_or(b),
    );
    an == bn && (a.ends_with("[*]") || b.ends_with("[*]"))
}

/// Names of the plain signals a statement list reads.
fn nba_write_sigs(stmts: &[Stmt]) -> HashSet<String> {
    let mut out = HashSet::new();
    walk_stmts(stmts, &mut |s| {
        if let Stmt::Assign {
            lhs,
            nonblocking: true,
            ..
        } = s
        {
            match &lhs.base {
                LvBase::Sig { name, .. } | LvBase::Elem { name, .. } => {
                    out.insert(name.clone());
                }
                LvBase::Local { .. } => {}
            }
        }
    });
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UnknownStatus {
    Known2State,
    DefiniteUnknown,
    PossibleUnknown,
}

fn expr_unknown_status(a: &ExprArena, id: ExprId) -> UnknownStatus {
    let node = a.get(id);
    if let Some(cv) = &node.cval {
        return if cv.known() {
            UnknownStatus::Known2State
        } else {
            UnknownStatus::DefiniteUnknown
        };
    }
    let any_unknown_to_possible = |kids: &[ExprId]| -> UnknownStatus {
        if kids
            .iter()
            .any(|&k| expr_unknown_status(a, k) != UnknownStatus::Known2State)
        {
            UnknownStatus::PossibleUnknown
        } else {
            UnknownStatus::Known2State
        }
    };
    match &node.kind {
        ExprKind::Const(cv) => {
            if cv.known() {
                UnknownStatus::Known2State
            } else {
                UnknownStatus::DefiniteUnknown
            }
        }
        ExprKind::UnbasedUnsized(_) => UnknownStatus::PossibleUnknown,
        ExprKind::Symbol(_) | ExprKind::Local(_) => UnknownStatus::Known2State,
        ExprKind::Concat(parts) => {
            let mut has_possible = false;
            for &p in parts {
                match expr_unknown_status(a, p) {
                    UnknownStatus::DefiniteUnknown => return UnknownStatus::DefiniteUnknown,
                    UnknownStatus::PossibleUnknown => has_possible = true,
                    UnknownStatus::Known2State => {}
                }
            }
            if has_possible {
                UnknownStatus::PossibleUnknown
            } else {
                UnknownStatus::Known2State
            }
        }
        ExprKind::Replicate { count, expr } => {
            if *count == 0 {
                UnknownStatus::Known2State
            } else {
                expr_unknown_status(a, *expr)
            }
        }
        ExprKind::CastSign { arg, .. } | ExprKind::CastFourState { arg, .. } => {
            expr_unknown_status(a, *arg)
        }
        ExprKind::SysCall {
            func: SysFunc::Signed | SysFunc::Unsigned,
            args,
        } if args.len() == 1 => expr_unknown_status(a, args[0]),
        ExprKind::Resize { arg, width, .. } => {
            let st = expr_unknown_status(a, *arg);
            if st == UnknownStatus::Known2State {
                UnknownStatus::Known2State
            } else if ity(&a.get(*arg).ty).is_some_and(|at| *width >= at.w) {
                st
            } else {
                UnknownStatus::PossibleUnknown
            }
        }
        ExprKind::Unary { arg, .. } => any_unknown_to_possible(&[*arg]),
        ExprKind::Binary { lhs, rhs, .. } => any_unknown_to_possible(&[*lhs, *rhs]),
        ExprKind::Cond {
            cond,
            then_val,
            else_val,
        } => any_unknown_to_possible(&[*cond, *then_val, *else_val]),
        ExprKind::Inside { expr, items } => {
            if expr_unknown_status(a, *expr) != UnknownStatus::Known2State {
                return UnknownStatus::PossibleUnknown;
            }
            for it in items {
                match it {
                    InsideItem::Single(e) => {
                        if expr_unknown_status(a, *e) != UnknownStatus::Known2State {
                            return UnknownStatus::PossibleUnknown;
                        }
                    }
                    InsideItem::Range(lo, hi) => {
                        if expr_unknown_status(a, *lo) != UnknownStatus::Known2State
                            || expr_unknown_status(a, *hi) != UnknownStatus::Known2State
                        {
                            return UnknownStatus::PossibleUnknown;
                        }
                    }
                }
            }
            UnknownStatus::Known2State
        }
        ExprKind::Member { base, .. } | ExprKind::PartSelect { base, .. } => {
            any_unknown_to_possible(&[*base])
        }
        ExprKind::BitSelect { base, index, .. } | ExprKind::ArrayIndex { base, index, .. } => {
            any_unknown_to_possible(&[*base, *index])
        }
        ExprKind::IndexedPartSelect { base, base_idx, .. } => {
            any_unknown_to_possible(&[*base, *base_idx])
        }
        ExprKind::SysCall { args, .. } | ExprKind::FuncCall { args, .. } => {
            any_unknown_to_possible(args)
        }
        ExprKind::AssignPattern(items) => {
            if items
                .iter()
                .any(|(_, e)| expr_unknown_status(a, *e) != UnknownStatus::Known2State)
            {
                UnknownStatus::PossibleUnknown
            } else {
                UnknownStatus::Known2State
            }
        }
        ExprKind::Sampled { .. } | ExprKind::Tagged { .. } | ExprKind::Matches { .. } => {
            UnknownStatus::PossibleUnknown
        }
    }
}

fn read_sigs(stmts: &[Stmt]) -> HashSet<String> {
    let mut out = HashSet::new();
    let on_expr = |e: &Expr, out: &mut HashSet<String>| {
        e.walk(&mut |x| {
            if let Expr::Sig { name, .. } | Expr::Elem { name, .. } = x {
                out.insert(name.clone());
            }
        });
    };
    walk_stmts(stmts, &mut |s| match s {
        Stmt::Assign { lhs, rhs, .. } => {
            on_expr(rhs, &mut out);
            if let Some(LvSel {
                lo_dyn: Some(d), ..
            }) = &lhs.sel
            {
                on_expr(d, &mut out);
            }
            if let LvBase::Elem { idx, .. } = &lhs.base {
                idx.iter().for_each(|e| on_expr(e, &mut out));
            }
        }
        Stmt::If { cond, .. } => on_expr(cond, &mut out),
        Stmt::Case { sel, arms, .. } => {
            on_expr(sel, &mut out);
            for a in arms {
                for p in &a.pats {
                    match p {
                        Pat::Expr(e) => on_expr(e, &mut out),
                        Pat::Range(lo, hi) => {
                            on_expr(lo, &mut out);
                            on_expr(hi, &mut out);
                        }
                        Pat::Const { .. } => {}
                    }
                }
            }
        }
        Stmt::For { cond, .. } => on_expr(cond, &mut out),
        Stmt::Return(e) => on_expr(e, &mut out),
        Stmt::Block { .. } => {}
    });
    out
}

// ----------------------------------------------------------------------
// Clock gating, clock buffers and clock inverters
//
// A clock-gating cell is a latch that is transparent while the clock is low, followed by an
// AND with the clock:
//
//     always_latch if (!clk) en_l = en;
//     assign gclk = clk & en_l;
//
// `gclk` rises exactly when `clk` rises with `en_l` set, and `en_l` then holds the value `en`
// had just before the edge, which is what any edge-triggered block on `clk` reads as `en`. A
// register on `posedge gclk` therefore behaves as a register on `posedge clk` that only
// updates when `en` is set (IEEE 1800-2023 9.2.2.4 for the latch, 9.4.2 for the edge). A
// clock buffer is a copy, and a clock inverter turns a rising edge into a falling one. In
// those forms the register maps to SystemC without the delta cycle that a derived clock
// signal would add.
// ----------------------------------------------------------------------

/// How a clock signal is derived from a root clock: optionally inverted, and gated by a list
/// of enables (all sampled at the root clock edge that drives it).
#[derive(Clone, Debug)]
struct ClockFn {
    clk: String,
    inv: bool,
    ens: Vec<Expr>,
}

/// Removes width-preserving conversions around a 1-bit expression.
fn strip_bit(e: &Expr) -> &Expr {
    match e {
        Expr::Resize { arg, ty } | Expr::Cast { arg, ty } if ty.w == 1 && arg.ty().w == 1 => {
            strip_bit(arg)
        }
        Expr::Unary {
            op: UnOp::RedOr,
            arg,
            ..
        } if arg.ty().w == 1 => strip_bit(arg),
        _ => e,
    }
}

/// The plain 1-bit signal an expression reads, if it is nothing more than that.
fn plain_sig(e: &Expr) -> Option<&str> {
    match strip_bit(e) {
        Expr::Sig { name, ty } if ty.w == 1 => Some(name),
        _ => None,
    }
}

/// The signal an expression inverts (`~x`, `!x`), if that is all it does.
fn inverted_sig(e: &Expr) -> Option<&str> {
    match strip_bit(e) {
        Expr::Unary {
            op: UnOp::LogNot | UnOp::BitNot,
            arg,
            ..
        } => plain_sig(arg),
        _ => None,
    }
}

/// Whether `cond` tests that the clock is low: `!clk`, `~clk`, `clk == 0`, `0 == clk`.
fn tests_low(cond: &Expr, clk: &dyn Fn(&str) -> bool) -> bool {
    if inverted_sig(cond).is_some_and(clk) {
        return true;
    }
    match strip_bit(cond) {
        Expr::Binary {
            op: BinOp::Eq,
            lhs,
            rhs,
            ..
        } => {
            (plain_sig(lhs).is_some_and(clk) && rhs.as_u64() == Some(0))
                || (plain_sig(rhs).is_some_and(clk) && lhs.as_u64() == Some(0))
        }
        _ => false,
    }
}

/// The single whole-signal assignment a statement list makes, looking through blocks.
fn single_assign(stmts: &[Stmt]) -> Option<(&str, &Expr)> {
    match stmts {
        [Stmt::Assign {
            lhs:
                Lval {
                    base: LvBase::Sig { name, .. },
                    sel: None,
                },
            rhs,
            ..
        }] => Some((name, rhs)),
        [Stmt::Block { locals, body }] if locals.is_empty() => single_assign(body),
        _ => None,
    }
}

/// Replaces each plain signal read in `e` by `f(name)` where it returns a replacement.
fn map_sigs(e: &Expr, f: &dyn Fn(&str, Ty) -> Option<Expr>) -> Expr {
    let rec = |x: &Expr| Box::new(map_sigs(x, f));
    match e {
        Expr::Sig { name, ty } => f(name, *ty).unwrap_or_else(|| e.clone()),
        Expr::Const { .. } | Expr::Local { .. } => e.clone(),
        Expr::Elem { name, idx, ty } => Expr::Elem {
            name: name.clone(),
            idx: idx.iter().map(|i| map_sigs(i, f)).collect(),
            ty: *ty,
        },
        Expr::Unary { op, arg, ty } => Expr::Unary {
            op: *op,
            arg: rec(arg),
            ty: *ty,
        },
        Expr::Binary { op, lhs, rhs, ty } => Expr::Binary {
            op: *op,
            lhs: rec(lhs),
            rhs: rec(rhs),
            ty: *ty,
        },
        Expr::Cond {
            cond,
            then_e,
            else_e,
            ty,
        } => Expr::Cond {
            cond: rec(cond),
            then_e: rec(then_e),
            else_e: rec(else_e),
            ty: *ty,
        },
        Expr::Concat { parts, ty } => Expr::Concat {
            parts: parts.iter().map(|p| map_sigs(p, f)).collect(),
            ty: *ty,
        },
        Expr::Repl { count, arg, ty } => Expr::Repl {
            count: *count,
            arg: rec(arg),
            ty: *ty,
        },
        Expr::Slice {
            base,
            lo,
            lo_dyn,
            ty,
        } => Expr::Slice {
            base: rec(base),
            lo: *lo,
            lo_dyn: lo_dyn.as_ref().map(|d| rec(d)),
            ty: *ty,
        },
        Expr::Resize { arg, ty } => Expr::Resize {
            arg: rec(arg),
            ty: *ty,
        },
        Expr::Cast { arg, ty } => Expr::Cast {
            arg: rec(arg),
            ty: *ty,
        },
        Expr::Call { func, args, ty } => Expr::Call {
            func: func.clone(),
            args: args.iter().map(|a| map_sigs(a, f)).collect(),
            ty: *ty,
        },
        Expr::CountOnes { arg, ty } => Expr::CountOnes {
            arg: rec(arg),
            ty: *ty,
        },
    }
}

/// Names of the signals an expression reads; `None` if it reads locals or calls functions.
fn expr_sigs(e: &Expr) -> Option<HashSet<String>> {
    let mut out = HashSet::new();
    let mut ok = true;
    e.walk(&mut |x| match x {
        Expr::Sig { name, .. } | Expr::Elem { name, .. } => {
            out.insert(name.clone());
        }
        Expr::Local { .. } | Expr::Call { .. } => ok = false,
        _ => {}
    });
    ok.then_some(out)
}

/// The clock-relevant view of one module's body.
struct ClockView<'v> {
    ports: &'v [hdl::Port],
    processes: &'v [Process],
    instances: &'v [hdl::Instance],
    /// Plain copies: signal -> the signal it copies (`assign a = b;`, pass-through instances).
    alias: HashMap<String, String>,
    /// Whole-signal combinational definitions `assign a = expr;`, for inlining enables.
    defs: HashMap<String, Expr>,
}

impl<'v> ClockView<'v> {
    fn new(
        ports: &'v [hdl::Port],
        processes: &'v [Process],
        instances: &'v [hdl::Instance],
        pass_through: &HashMap<String, HashMap<String, String>>,
    ) -> Self {
        let mut alias = HashMap::new();
        let mut defs = HashMap::new();
        for p in processes {
            if !matches!(p.kind, ProcKind::Comb) || p.merged_from != 1 {
                continue;
            }
            if let Some((name, rhs)) = single_assign(&p.body) {
                if let Expr::Sig { name: src, ty } = rhs {
                    if *ty == rhs.ty() {
                        alias.insert(name.to_string(), src.clone());
                    }
                }
                defs.insert(name.to_string(), rhs.clone());
            }
        }
        for inst in instances {
            let Some(pass) = pass_through.get(&inst.module) else {
                continue;
            };
            for c in &inst.conns {
                if let Some(src_port) = pass.get(&c.port) {
                    if let Some(src) = inst.conns.iter().find(|x| x.port == *src_port) {
                        if c.elem.is_empty() && src.elem.is_empty() {
                            alias.insert(c.sig.clone(), src.sig.clone());
                        }
                    }
                }
            }
        }
        ClockView {
            ports,
            processes,
            instances,
            alias,
            defs,
        }
    }

    fn resolve(&self, s: &str) -> String {
        let mut cur = s.to_string();
        for _ in 0..32 {
            match self.alias.get(&cur) {
                Some(n) => cur = n.clone(),
                None => break,
            }
        }
        cur
    }

    fn is_input(&self, s: &str) -> bool {
        self.ports.iter().any(|p| p.name == s && p.dir == Dir::In)
    }

    /// `e` with combinational definitions substituted, down to inputs, registers and
    /// constants.
    fn inline(&self, e: &Expr, depth: u32) -> Expr {
        if depth > 16 {
            return e.clone();
        }
        map_sigs(e, &|name, ty| {
            let d = self.defs.get(name)?;
            (d.ty() == ty).then(|| self.inline(d, depth + 1))
        })
    }

    /// One step back from `sig` towards its root clock: a gating cell, a buffer or an
    /// inverter written here, or one an instance's module exports. Returns the source
    /// signal, whether this step inverts, and an enable when it gates.
    fn step(
        &self,
        sig: &str,
        fns: &HashMap<String, HashMap<String, ClockFn>>,
    ) -> Option<(String, bool, Vec<Expr>)> {
        let sig = self.resolve(sig);
        for p in self.processes {
            if !matches!(p.kind, ProcKind::Comb) {
                continue;
            }
            let Some((name, rhs)) = single_assign(&p.body) else {
                continue;
            };
            if name != sig {
                continue;
            }
            if let Some(src) = inverted_sig(rhs) {
                return Some((self.resolve(src), true, Vec::new()));
            }
            // One bit of a vector of clocks (`.clk(gclk[i][k])`): follow it to whatever
            // writes that bit.
            if let Expr::Slice {
                base,
                lo,
                lo_dyn: None,
                ty,
            } = strip_bit(rhs)
            {
                // A select of a select (`gclk[i][k]` on a packed array) adds up the offsets.
                let mut base = base.as_ref();
                let mut lo = *lo;
                while let Expr::Slice {
                    base: inner,
                    lo: l2,
                    lo_dyn: None,
                    ..
                } = base
                {
                    lo += l2;
                    base = inner.as_ref();
                }
                if let (1, Expr::Sig { name: v, .. }) = (ty.w, base) {
                    if let Some(src) = self.bit_source(v, lo) {
                        return Some((self.resolve(&src), false, Vec::new()));
                    }
                }
            }
            if let Expr::Binary {
                op: BinOp::BitAnd | BinOp::LogAnd,
                lhs,
                rhs: r2,
                ..
            } = strip_bit(rhs)
            {
                for (c, l) in [(lhs, r2), (r2, lhs)] {
                    let (Some(c), Some(l)) = (plain_sig(c), plain_sig(l)) else {
                        continue;
                    };
                    let clk = self.resolve(c);
                    if let Some(en) = self.latch_enable(l, &clk) {
                        return Some((clk, false, vec![en]));
                    }
                }
            }
        }
        for inst in self.instances {
            let Some(tbl) = fns.get(&inst.module) else {
                continue;
            };
            for c in inst
                .conns
                .iter()
                .filter(|c| c.sig == sig && c.elem.is_empty())
            {
                let Some(f) = tbl.get(&c.port) else {
                    continue;
                };
                let actual = |port: &str| {
                    inst.conns
                        .iter()
                        .find(|x| x.port == port && x.elem.is_empty())
                        .map(|x| x.sig.clone())
                };
                let clk = self.resolve(&actual(&f.clk)?);
                let missing = std::cell::Cell::new(false);
                let ens = f
                    .ens
                    .iter()
                    .map(|e| {
                        map_sigs(e, &|name, ty| match actual(name) {
                            Some(s) => Some(Expr::Sig { name: s, ty }),
                            None => {
                                missing.set(true);
                                None
                            }
                        })
                    })
                    .collect();
                if missing.get() {
                    return None;
                }
                return Some((clk, f.inv, ens));
            }
        }
        None
    }

    /// Follows `sig` back to its root clock. `posedge` is the edge the register uses. Returns
    /// the root, the edge on the root, and the enables. `None` when nothing is derived, or the
    /// derivation cannot be expressed as an edge with enables (a falling edge of a gated
    /// clock, an enable that reads its own clock).
    fn derive(
        &self,
        sig: &str,
        posedge: bool,
        fns: &HashMap<String, HashMap<String, ClockFn>>,
    ) -> Option<(String, bool, Vec<Expr>)> {
        let mut cur = self.resolve(sig);
        let mut pos = posedge;
        let mut ens: Vec<Expr> = Vec::new();
        let mut steps = 0;
        while let Some((src, inv, more)) = self.step(&cur, fns) {
            if !more.is_empty() {
                // A gated clock rises with its clock; its falling edge has no enable form.
                if !pos {
                    return None;
                }
                for e in &more {
                    let reads = expr_sigs(&self.inline(e, 0))?;
                    if reads.iter().any(|x| self.resolve(x) == src) {
                        return None;
                    }
                }
                ens.extend(more);
            }
            pos ^= inv;
            cur = src;
            steps += 1;
            if steps > 16 {
                return None;
            }
        }
        (steps > 0).then_some((cur, pos, ens))
    }

    /// The plain signal that bit `lo` of vector `v` is a copy of: an unconditional
    /// combinational `v[lo] = x;`, and nothing else writing that bit.
    fn bit_source(&self, v: &str, lo: u32) -> Option<String> {
        fn flat<'s>(stmts: &'s [Stmt], out: &mut Vec<&'s Stmt>) -> bool {
            for st in stmts {
                match st {
                    Stmt::Block { body, .. } => {
                        if !flat(body, out) {
                            return false;
                        }
                    }
                    Stmt::Assign { .. } => out.push(st),
                    _ => return false,
                }
            }
            true
        }
        let mut found: Option<String> = None;
        for p in self.processes {
            if !driver_keys(&p.body).contains(v) {
                continue;
            }
            let mut stmts = Vec::new();
            let unconditional = matches!(p.kind, ProcKind::Comb) && flat(&p.body, &mut stmts);
            for st in stmts.iter().copied().chain(std::iter::empty()) {
                let Stmt::Assign { lhs, rhs, .. } = st else {
                    continue;
                };
                if lhs.base.name() != v {
                    continue;
                }
                let covers = match &lhs.sel {
                    None => true,
                    Some(sel) => sel.lo_dyn.is_some() || (sel.lo <= lo && lo < sel.lo + sel.w),
                };
                if !covers {
                    continue;
                }
                let exact = matches!(&lhs.sel, Some(sel) if sel.lo == lo && sel.w == 1 && sel.lo_dyn.is_none());
                match (exact, plain_sig(rhs)) {
                    (true, Some(x)) if found.is_none() => found = Some(x.to_string()),
                    _ => return None,
                }
            }
            // A process that writes the vector under a condition may also write this bit.
            if !unconditional {
                let mut touches = false;
                walk_stmts(&p.body, &mut |st| {
                    if let Stmt::Assign { lhs, .. } = st {
                        if lhs.base.name() == v {
                            touches |= match &lhs.sel {
                                None => true,
                                Some(sel) => {
                                    sel.lo_dyn.is_some() || (sel.lo <= lo && lo < sel.lo + sel.w)
                                }
                            };
                        }
                    }
                });
                if touches {
                    return None;
                }
            }
        }
        found
    }

    /// For a latch `l` written only as `if (clk is low) l = en;`, returns `en`.
    fn latch_enable(&self, l: &str, clk: &str) -> Option<Expr> {
        let is_clk = |s: &str| self.resolve(s) == clk;
        let mut found = None;
        for p in self.processes {
            if !driver_keys(&p.body).contains(l) {
                continue;
            }
            if found.is_some() || !matches!(p.kind, ProcKind::Comb) {
                return None;
            }
            let body = match p.body.as_slice() {
                [Stmt::Block { locals, body }] if locals.is_empty() => body.as_slice(),
                b => b,
            };
            let [Stmt::If {
                cond,
                then_s,
                else_s,
            }] = body
            else {
                return None;
            };
            if !else_s.is_empty() || !tests_low(cond, &is_clk) {
                return None;
            }
            let (name, en) = single_assign(then_s)?;
            if name != l {
                return None;
            }
            found = Some(en.clone());
        }
        found
    }
}

fn and_all(ens: &[Expr]) -> Expr {
    let mut it = ens.iter().map(|e| truth(e.clone()));
    let first = it.next().unwrap_or_else(|| Expr::konst(Ty::BIT, 1));
    it.fold(first, |acc, e| bin(BinOp::LogAnd, acc, e, Ty::BIT))
}

impl<'a> Lowerer<'a> {
    /// Rewrites registers clocked by a gated, buffered or inverted clock into registers on the
    /// root clock (with an enable, on the right edge), and instances whose clock port is
    /// derived that way into variants of their module. Then records how this module's outputs
    /// derive from its input clocks. Other derived clocks are left for `check_clock_sources`
    /// to reject.
    fn apply_clock_gating(&mut self, module_name: &str) {
        self.connect_enable_ports();
        let fns = std::mem::take(&mut self.clock_fns);
        let pass_through = std::mem::take(&mut self.pass_through);
        let (proc_rewrites, inst_rewrites) = {
            let view = ClockView::new(
                &self.m.ports,
                &self.m.processes,
                &self.m.instances,
                &pass_through,
            );
            // Registers in this module.
            let mut procs = Vec::new();
            for (pi, p) in self.m.processes.iter().enumerate() {
                let ProcKind::Seq { edges } = &p.kind else {
                    continue;
                };
                let clocks: Vec<usize> = (0..edges.len())
                    .filter(|&i| !edges[i].is_async_ctrl)
                    .collect();
                let [ci] = clocks.as_slice() else { continue };
                let e = &edges[*ci];
                if let Some((root, pos, ens)) = view.derive(&e.sig, e.posedge, &fns) {
                    procs.push((pi, *ci, root, pos, ens));
                }
            }
            // Instances whose clock port is derived.
            let mut insts = Vec::new();
            for (ii, inst) in self.m.instances.iter().enumerate() {
                let Some(clk_ports) = self.clock_ins.get(&inst.module) else {
                    continue;
                };
                for (cj, c) in inst.conns.iter().enumerate() {
                    if !clk_ports.contains(&c.port) || !c.elem.is_empty() {
                        continue;
                    }
                    if let Some((root, pos, ens)) = view.derive(&c.sig, true, &fns) {
                        insts.push((ii, cj, root, !pos, ens));
                    }
                }
            }
            (procs, insts)
        };
        self.clock_fns = fns;
        self.pass_through = pass_through;

        for (pi, ci, root, pos, ens) in proc_rewrites {
            let p = &mut self.m.processes[pi];
            let ProcKind::Seq { edges } = &mut p.kind else {
                continue;
            };
            edges[ci].sig = root;
            edges[ci].posedge = pos;
            if !ens.is_empty() {
                wrap_with_enable(p, and_all(&ens));
            }
        }
        for (ii, cj, root, inv, ens) in inst_rewrites {
            let module = self.m.instances[ii].module.clone();
            let port = self.m.instances[ii].conns[cj].port.clone();
            let Some((variant, en_port)) = self.clock_variant(&module, &port, inv, !ens.is_empty())
            else {
                continue;
            };
            let inst_name = self.m.instances[ii].name.clone();
            let mut new_conn = None;
            if let Some(en_port) = en_port {
                let glue = self.add_glue(&format!("{inst_name}_{en_port}"), Ty::BIT, true);
                let pname = self.m.unique(&format!("drive_{glue}"));
                self.m.processes.push(Process {
                    name: pname,
                    kind: ProcKind::Comb,
                    locals: Vec::new(),
                    body: vec![Stmt::Assign {
                        lhs: Lval {
                            base: LvBase::Sig {
                                name: glue.clone(),
                                ty: Ty::BIT,
                            },
                            sel: None,
                        },
                        rhs: and_all(&ens),
                        nonblocking: false,
                    }],
                    merged_from: 1,
                    line: 0,
                    column: 0,
                    macro_expansion: None,
                });
                new_conn = Some(hdl::Conn {
                    port: en_port,
                    sig: glue,
                    elem: Vec::new(),
                });
            }
            let inst = &mut self.m.instances[ii];
            inst.module = variant;
            inst.conns[cj].sig = root;
            if let Some(c) = new_conn {
                inst.conns.push(c);
            }
        }
        self.export_clock_fns(module_name);
    }

    /// Records how this module's outputs derive from its input clocks, for parents. An enable
    /// that reads more than this module's inputs is brought out on an extra output port, so a
    /// parent can sample it.
    fn export_clock_fns(&mut self, module_name: &str) {
        let found: Vec<(String, ClockFn)> = {
            let view = ClockView::new(
                &self.m.ports,
                &self.m.processes,
                &self.m.instances,
                &self.pass_through,
            );
            let mut out = Vec::new();
            for port in self
                .m
                .ports
                .iter()
                .filter(|p| p.dir == Dir::Out && p.ty.w == 1)
            {
                let Some((root, pos, ens)) = view.derive(&port.name, true, &self.clock_fns) else {
                    continue;
                };
                if !view.is_input(&root) {
                    continue;
                }
                let ens: Vec<Expr> = ens.iter().map(|e| view.inline(e, 0)).collect();
                out.push((
                    port.name.clone(),
                    ClockFn {
                        clk: root,
                        inv: !pos,
                        ens,
                    },
                ));
            }
            out
        };
        let mut table = HashMap::new();
        for (port, mut f) in found {
            let inputs_only = f.ens.iter().all(|e| {
                expr_sigs(e).is_some_and(|s| {
                    s.iter().all(|x| {
                        self.m
                            .ports
                            .iter()
                            .any(|p| p.name == *x && p.dir == Dir::In)
                    })
                })
            });
            if !inputs_only {
                // A falling edge of a gated clock is not exported (see `derive`), and a top
                // module keeps the design's interface.
                if f.inv || self.m.is_top {
                    continue;
                }
                let en_port = self.m.unique(&format!("svcc_cge_{port}"));
                self.m.ports.push(hdl::Port {
                    name: en_port.clone(),
                    dir: Dir::Out,
                    ty: Ty::BIT,
                    scalar: true,
                    dims: Vec::new(),
                });
                self.m.sigs.insert(
                    en_port.clone(),
                    SigInfo {
                        ty: Ty::BIT,
                        scalar: true,
                        dims: Vec::new(),
                        dim_bounds: Vec::new(),
                        is_input: false,
                    },
                );
                let pname = self.m.unique(&format!("drive_{en_port}"));
                self.m.processes.push(Process {
                    name: pname,
                    kind: ProcKind::Comb,
                    locals: Vec::new(),
                    body: vec![Stmt::Assign {
                        lhs: Lval {
                            base: LvBase::Sig {
                                name: en_port.clone(),
                                ty: Ty::BIT,
                            },
                            sel: None,
                        },
                        rhs: and_all(&f.ens),
                        nonblocking: false,
                    }],
                    merged_from: 1,
                    line: 0,
                    column: 0,
                    macro_expansion: None,
                });
                f.ens = vec![Expr::Sig {
                    name: en_port,
                    ty: Ty::BIT,
                }];
            }
            table.insert(port, f);
        }
        self.clock_fns.insert(module_name.to_string(), table);
    }

    /// Connects the enable output ports (`svcc_cge_*`) that instances' modules bring out, so
    /// that a gated clock from an instance can be followed in this module.
    fn connect_enable_ports(&mut self) {
        let mut adds = Vec::new();
        for (ii, inst) in self.m.instances.iter().enumerate() {
            let Some(tbl) = self.clock_fns.get(&inst.module) else {
                continue;
            };
            let mut needed: Vec<String> = tbl
                .values()
                .flat_map(|f| f.ens.iter().filter_map(expr_sigs).flatten())
                .filter(|p| p.starts_with("svcc_cge_"))
                .collect();
            needed.sort();
            needed.dedup();
            for p in needed {
                if !inst.conns.iter().any(|c| c.port == p) {
                    adds.push((ii, p));
                }
            }
        }
        for (ii, port) in adds {
            let iname = self.m.instances[ii].name.clone();
            let glue = self.add_glue(&format!("{iname}_{port}"), Ty::BIT, true);
            self.m.instances[ii].conns.push(hdl::Conn {
                port,
                sig: glue,
                elem: Vec::new(),
            });
        }
    }

    /// A copy of `module` for an instance whose clock port `port` is driven by an inverted
    /// and/or gated clock: the registers on `port` use the other edge when `inv`, and only
    /// update when a new 1-bit enable input is set when `gated`. Returns the copy's name and
    /// the enable port, or `None` when `port` is also used as data (then the clock stays
    /// derived and is rejected by the clock check).
    fn clock_variant(
        &mut self,
        module: &str,
        port: &str,
        inv: bool,
        gated: bool,
    ) -> Option<(String, Option<String>)> {
        if !inv && !gated {
            return Some((module.to_string(), None));
        }
        let key = (module.to_string(), port.to_string(), inv, gated);
        if let Some(v) = self.cg_variants.get(&key) {
            return v.clone();
        }
        // Guard against cycles while the variant is built.
        self.cg_variants.insert(key.clone(), None);
        let result = self.build_clock_variant(module, port, inv, gated);
        self.cg_variants.insert(key, result.clone());
        result
    }

    /// Records why no clock variant of `module` for `port` can be made, for the clock check's
    /// message, and returns `None`.
    fn no_variant(
        &mut self,
        module: &str,
        port: &str,
        why: String,
    ) -> Option<(String, Option<String>)> {
        self.variant_why
            .entry((module.to_string(), port.to_string()))
            .or_insert(why);
        None
    }

    fn build_clock_variant(
        &mut self,
        module: &str,
        port: &str,
        inv: bool,
        gated: bool,
    ) -> Option<(String, Option<String>)> {
        let mut m = self.out.iter().find(|x| x.name == module)?.clone();
        let alias: HashMap<String, String> =
            ClockView::new(&m.ports, &m.processes, &m.instances, &self.pass_through)
                .alias
                .clone();
        let resolve = |s: &str| {
            let mut cur = s.to_string();
            for _ in 0..32 {
                match alias.get(&cur) {
                    Some(n) => cur = n.clone(),
                    None => break,
                }
            }
            cur
        };
        let is_port = |s: &str| resolve(s) == port;
        // The clock may only be used as a clock: edges, clock ports of instances, or the
        // clock input of a gating cell or buffer whose output is only used as a clock (after
        // this module's own rewrite it is then unused).
        for p in &m.processes {
            let copy = matches!(p.kind, ProcKind::Comb)
                && single_assign(&p.body)
                    .is_some_and(|(_, rhs)| plain_sig(rhs).is_some_and(is_port));
            if copy {
                continue;
            }
            if read_sigs(&p.body).iter().any(|s| is_port(s)) {
                return self.no_variant(
                    module,
                    port,
                    format!(
                        "module '{module}' reads its clock port '{port}' as data in '{}'",
                        p.name
                    ),
                );
            }
            if let ProcKind::Seq { edges } = &p.kind {
                for e in edges.iter().filter(|e| is_port(&e.sig)) {
                    if e.is_async_ctrl {
                        return self.no_variant(module, port, format!("module '{module}' uses its clock port '{port}' as an asynchronous control"));
                    }
                    // The falling edge of a gated clock has no enable form.
                    if gated && e.posedge == inv {
                        return self.no_variant(module, port, format!("module '{module}' has registers on the falling edge of the gated clock '{port}'"));
                    }
                }
            }
        }
        let mut child_rewrites = Vec::new();
        for (ii, inst) in m.instances.iter().enumerate() {
            for (cj, c) in inst.conns.iter().enumerate() {
                if !is_port(&c.sig) {
                    continue;
                }
                let is_clock = self
                    .clock_ins
                    .get(&inst.module)
                    .is_some_and(|k| k.contains(&c.port));
                let feeds_fn = self
                    .clock_fns
                    .get(&inst.module)
                    .is_some_and(|t| t.values().any(|f| f.clk == c.port));
                let unused = self.out.iter().find(|x| x.name == inst.module).is_some_and(|cm| {
                    !cm.processes.iter().any(|p| {
                        read_sigs(&p.body).contains(&c.port)
                            || matches!(&p.kind, ProcKind::Seq { edges } if edges.iter().any(|e| e.sig == c.port))
                    }) && !cm.instances.iter().any(|i| i.conns.iter().any(|x| x.sig == c.port))
                });
                if is_clock {
                    child_rewrites.push((ii, cj));
                } else if unused {
                    // Connected but not used inside: nothing to change.
                } else if feeds_fn {
                    // Its derived outputs must not be read in this module.
                    let outs: Vec<&String> = inst
                        .conns
                        .iter()
                        .filter(|x| {
                            self.clock_fns
                                .get(&inst.module)
                                .is_some_and(|t| t.contains_key(&x.port))
                        })
                        .map(|x| &x.sig)
                        .collect();
                    let read = m.processes.iter().any(|p| {
                        let r = read_sigs(&p.body);
                        outs.iter().any(|o| r.contains(*o))
                    }) || m.instances.iter().enumerate().any(|(k, other)| {
                        k != ii && other.conns.iter().any(|x| outs.contains(&&x.sig))
                    });
                    if read {
                        return self.no_variant(
                            module,
                            port,
                            format!(
                                "module '{module}' also uses a clock derived from '{port}' as data"
                            ),
                        );
                    }
                } else {
                    return self.no_variant(module, port, format!("module '{module}' passes its clock port '{port}' to port '{}' of instance '{}', which does not use it as a clock", c.port, inst.name));
                }
            }
        }

        let mut name = format!("{module}_ck");
        let mut k = 1;
        while self.used_module_names.contains(&name) {
            name = format!("{module}_ck{k}");
            k += 1;
        }
        self.used_module_names.insert(name.clone());
        m.name = name.clone();
        let en_port = if gated {
            let taken: HashSet<String> = m
                .ports
                .iter()
                .map(|p| p.name.clone())
                .chain(m.signals.iter().map(|s| s.name.clone()))
                .collect();
            let mut en = format!("svcc_cg_{port}");
            let mut n = 1;
            while taken.contains(&en) {
                en = format!("svcc_cg_{port}_{n}");
                n += 1;
            }
            m.ports.push(hdl::Port {
                name: en.clone(),
                dir: Dir::In,
                ty: Ty::BIT,
                scalar: true,
                dims: Vec::new(),
            });
            Some(en)
        } else {
            None
        };
        for p in &mut m.processes {
            let ProcKind::Seq { edges } = &mut p.kind else {
                continue;
            };
            let mut hit = false;
            for e in edges
                .iter_mut()
                .filter(|e| !e.is_async_ctrl && is_port(&e.sig))
            {
                e.posedge ^= inv;
                hit = true;
            }
            if hit {
                if let Some(en) = &en_port {
                    wrap_with_enable(
                        p,
                        Expr::Sig {
                            name: en.clone(),
                            ty: Ty::BIT,
                        },
                    );
                }
            }
        }
        for (ii, cj) in child_rewrites {
            let child = m.instances[ii].module.clone();
            let cport = m.instances[ii].conns[cj].port.clone();
            let (variant, cen) = self.clock_variant(&child, &cport, inv, gated)?;
            m.instances[ii].module = variant;
            if let (Some(cen), Some(en)) = (cen, &en_port) {
                m.instances[ii].conns.push(hdl::Conn {
                    port: cen,
                    sig: en.clone(),
                    elem: Vec::new(),
                });
            }
        }
        for tbl in [&mut self.clock_ins, &mut self.reg_outs] {
            if let Some(v) = tbl.get(module).cloned() {
                tbl.insert(name.clone(), v);
            }
        }
        if let Some(v) = self.comb_deps.get(module).cloned() {
            self.comb_deps.insert(name.clone(), v);
        }
        if let Some(v) = self.pass_through.get(module).cloned() {
            self.pass_through.insert(name.clone(), v);
        }
        self.out.push(m);
        Some((name, en_port))
    }
}

/// Makes an edge-triggered process act only when `en` is set at the clock edge, or when one
/// of its asynchronous controls is asserted (so a reset still takes effect).
fn wrap_with_enable(p: &mut Process, en: Expr) {
    let ProcKind::Seq { edges } = &p.kind else {
        return;
    };
    let mut cond = truth(en);
    for e in edges.iter().filter(|e| e.is_async_ctrl) {
        let level = Expr::Sig {
            name: e.sig.clone(),
            ty: Ty::BIT,
        };
        let asserted = if e.posedge { level } else { lnot(level) };
        cond = bin(BinOp::LogOr, cond, asserted, Ty::BIT);
    }
    let locals = std::mem::take(&mut p.locals);
    let body = std::mem::take(&mut p.body);
    p.body = vec![Stmt::If {
        cond,
        then_s: vec![Stmt::Block { locals, body }],
        else_s: Vec::new(),
    }];
}

fn parse_foreach_header(t: &Tree, stmt: NodeId) -> Option<(String, Vec<Option<String>>)> {
    let mut inner: Vec<&str> = Vec::new();
    let mut paren_depth = 0usize;
    let mut started = false;
    for ch in &t.node(stmt).children {
        let Child::Token(ti) = *ch else { continue };
        let tok = &t.tokens[ti as usize];
        if tok.kind.is_trivia() {
            continue;
        }
        let txt = &*tok.text;
        if !started {
            if txt == "(" {
                started = true;
                paren_depth = 1;
            }
            continue;
        }
        match txt {
            "(" => {
                paren_depth += 1;
                inner.push(txt);
            }
            ")" => {
                paren_depth -= 1;
                if paren_depth == 0 {
                    break;
                }
                inner.push(txt);
            }
            _ => inner.push(txt),
        }
    }
    let close = inner.iter().rposition(|&x| x == "]")?;
    let mut bdepth = 0usize;
    let mut open = None;
    for i in (0..close).rev() {
        match inner[i] {
            "]" => bdepth += 1,
            "[" if bdepth == 0 => {
                open = Some(i);
                break;
            }
            "[" => bdepth -= 1,
            _ => {}
        }
    }
    let open = open?;
    if open == 0 {
        return None;
    }
    let arr_path = inner[..open].concat();
    let mut vars: Vec<Option<String>> = Vec::new();
    let mut cur_var: Option<String> = None;
    for &txt in &inner[open + 1..close] {
        if txt == "," {
            vars.push(cur_var.take());
        } else {
            let clean = txt.strip_prefix('\\').unwrap_or(txt).to_string();
            cur_var = Some(clean);
        }
    }
    if !vars.is_empty() || cur_var.is_some() {
        vars.push(cur_var.take());
    }
    Some((arr_path, vars))
}

fn collect_foreach_dims(
    ty: &RtlType,
    packed_1d: Option<(i128, i128)>,
    out: &mut Vec<(i128, i128)>,
) {
    match ty {
        RtlType::UnpackedArray { elem, dims } => {
            out.extend_from_slice(dims);
            collect_foreach_dims(elem, packed_1d, out);
        }
        RtlType::PackedArray {
            elem, left, right, ..
        } => {
            out.push((*left, *right));
            collect_foreach_dims(elem, None, out);
        }
        RtlType::Integral { width, .. } => {
            if let Some(bounds) = packed_1d {
                out.push(bounds);
            } else if *width > 1 {
                out.push(((*width as i128) - 1, 0));
            }
        }
        _ => {}
    }
}

fn apply_wild_care_mask(lhs_e: Expr, rhs_e: Expr, rhs_cval: Option<&CVal>, ct: Ty) -> (Expr, Expr) {
    if let Some(cv) = rhs_cval.filter(|c| !c.known()) {
        let cv = cv.cast(ct.w, cv.s);
        let care: Vec<u64> = ones_words(ct.w)
            .iter()
            .zip(unknown_words(&cv, ct.w))
            .map(|(o, u)| o & !u)
            .collect();
        let mask = Expr::Const {
            ty: ct,
            words: care,
        };
        let masked_lhs = bin(BinOp::BitAnd, lhs_e, mask, ct);
        let masked_rhs = Expr::Const {
            ty: ct,
            words: const_words(&cv, ct.w),
        };
        (masked_lhs, masked_rhs)
    } else {
        (lhs_e, rhs_e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn filelist_parses_dash_f_capital_f_c_timescale_libs_and_env_vars() {
        let dir = std::env::temp_dir().join(format!("svcc-fl-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub/rtl")).unwrap();
        std::fs::create_dir_all(dir.join("sub/inc")).unwrap();
        std::fs::create_dir_all(dir.join("sub/lib")).unwrap();
        std::fs::create_dir_all(dir.join("sub/ylib")).unwrap();

        std::fs::write(dir.join("sub/inc/defs.svh"), "`define W 8\n").unwrap();
        std::fs::write(
            dir.join("sub/lib/vfile.v"),
            "module lib_buf(input logic a, output logic y); assign y = a; endmodule\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("sub/ylib/y_inv.sv"),
            "module y_inv(input logic a, output logic y); assign y = ~a; endmodule\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("sub/rtl/leaf.sv"),
            "`include \"defs.svh\"\nmodule leaf(input logic [`W-1:0] a, output logic [`W-1:0] y);\n  assign y = a + `BIAS;\nendmodule\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("sub/rtl/top.sv"),
            "module top(input logic [7:0] a, output logic [7:0] y, output logic z, output logic zi);\n  leaf u1(.a(a), .y(y));\n  lib_buf u2(.a(a[0]), .y(z));\n  y_inv u3(.a(a[0]), .y(zi));\nendmodule\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("sub/design.f"),
            "-timescale 1ns/1ps\n+incdir+inc\n+define+BIAS=2\n-v lib/vfile.v\n-y ylib\n+libext+.sv\n-C rtl\n${LEAF_FILE}\ntop.sv\n",
        )
        .unwrap();
        std::fs::write(dir.join("root.f"), "-F sub/design.f\n-top top\n").unwrap();

        let env: BTreeMap<String, String> =
            [("LEAF_FILE".to_string(), "leaf.sv".to_string())].into();
        let args = vec!["-f".to_string(), "root.f".to_string()];
        let list = parse_filelist_args_with_env(&args, &dir, &env).expect("parse_filelist");
        assert_eq!(list.timescale_value(), Some("1ns/1ps"));
        assert_eq!(list.library_exts, vec![".sv".to_string()]);
        assert_eq!(list.library_files.len(), 1);
        assert_eq!(list.library_dirs.len(), 1);
        assert_eq!(list.sources.len(), 2);

        let design = lower_hdl_from_filelist(&list).expect("lower_hdl_from_filelist");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(design.tops, vec!["top".to_string()]);
        let top = design.module("top").expect("top module");
        assert!(top.file.ends_with("top.sv"));
        assert!(top.line > 0);
        assert!(top.column > 0);
    }

    #[test]
    fn filelist_reports_undefined_env_var_with_origin() {
        let dir = std::env::temp_dir().join(format!("svcc-fl-err-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bad.f"), "\n$NO_SUCH_SVCC_VAR/foo.sv\n").unwrap();
        let env: BTreeMap<String, String> = BTreeMap::new();
        let args = vec!["-f".to_string(), "bad.f".to_string()];
        let err = parse_filelist_args_with_env(&args, &dir, &env).expect_err("must fail");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(err.message.contains("bad.f:2"), "{}", err.message);
        assert!(err.message.contains("NO_SUCH_SVCC_VAR"), "{}", err.message);
    }

    #[test]
    fn front_sv_inside_wildcard_masks_dont_cares() {
        let sv = r#"
module m_inside(
    input  logic [3:0] opcode,
    output logic       hit
);
    assign hit = opcode inside { 4'b1??0 };
endmodule
"#;
        let design = lower_hdl_design("m_inside.sv", sv, &[]).expect("lower_hdl_design");
        let m = design.module("m_inside").expect("m_inside");
        let p = &m.processes[0];
        let Stmt::Assign { rhs, .. } = &p.body[0] else {
            panic!("expected assign in process body: {:?}", p.body);
        };
        let Expr::Binary {
            op: BinOp::Eq,
            lhs,
            rhs: eq_rhs,
            ..
        } = rhs
        else {
            panic!("expected Eq comparison for inside wildcard, got: {rhs:?}");
        };
        let Expr::Binary {
            op: BinOp::BitAnd,
            lhs: masked_op,
            rhs: care_mask,
            ..
        } = lhs.as_ref()
        else {
            panic!("expected BitAnd care-mask on LHS, got: {lhs:?}");
        };
        assert!(
            matches!(masked_op.as_ref(), Expr::Sig { name, .. } if name == "opcode"),
            "unexpected masked operand: {masked_op:?}"
        );
        assert_eq!(care_mask.as_u64(), Some(0b1001));
        assert_eq!(eq_rhs.as_u64(), Some(0b1000));
    }

    #[test]
    fn front_sv_descending_unpacked_array_pattern_order() {
        let sv = r#"
module m_arr_pat(
    input  logic [7:0] a,
    input  logic [7:0] b,
    input  logic [7:0] c,
    input  logic [7:0] d,
    output logic [7:0] o_desc_hi,
    output logic [7:0] o_desc_lo,
    output logic [7:0] o_asc_lo,
    output logic [7:0] o_asc_hi
);
    logic [7:0] arr_desc [3:0];
    logic [7:0] arr_asc  [0:3];
    always_comb begin
        arr_desc = '{a, b, c, d};
        arr_asc  = '{a, b, c, d};
        o_desc_hi = arr_desc[3];
        o_desc_lo = arr_desc[0];
        o_asc_lo  = arr_asc[0];
        o_asc_hi  = arr_asc[3];
    end
endmodule
"#;
        let design = lower_hdl_design("m_arr_pat.sv", sv, &[]).expect("lower_hdl_design");
        let m = design.module("m_arr_pat").expect("m_arr_pat");
        let p = &m.processes[0];

        let mut desc_writes = Vec::new();
        let mut asc_writes = Vec::new();
        for s in &p.body {
            if let Stmt::Assign {
                lhs:
                    Lval {
                        base: LvBase::Elem { name, idx, .. },
                        sel: None,
                    },
                rhs: Expr::Sig { name: src, .. },
                ..
            } = s
            {
                let flat = idx[0].as_u64().expect("constant flat index");
                if name == "arr_desc" {
                    desc_writes.push((flat, src.as_str()));
                } else if name == "arr_asc" {
                    asc_writes.push((flat, src.as_str()));
                }
            }
        }
        assert_eq!(
            desc_writes,
            vec![(3, "a"), (2, "b"), (1, "c"), (0, "d")],
            "descending [3:0] positional pattern must map first element to flat index 3"
        );
        assert_eq!(
            asc_writes,
            vec![(0, "a"), (1, "b"), (2, "c"), (3, "d")],
            "ascending [0:3] positional pattern must map first element to flat index 0"
        );
    }
}
