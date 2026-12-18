//! IEEE 1800-2023 SystemVerilog & IEEE 1800.2-2020 UVM front-end for `svcc-ir`.
//!
//! Powered by the pinned pure-Rust `svlang` + `svlang_model` SDK (through [`svcc_svlang`]):
//! 1. Parses and semantically analyzes SV/UVM compilation units via [`svcc_svlang::syntax::Compilation`].
//! 2. Lifts `typedef enum`, `clocking #1step`, and concurrent SVA (`assert/cover property`) items.
//! 3. Lifts OOP/UVM hierarchy (`UvmKind`, `PhaseKind`, `Property`, `Method`, `SubComponentDecl`,
//!    `TlmPortDecl`, `TlmConnection`) + RAL `uvm_reg` and `uvm_reg_block` maps.
//! 4. Walks lossless CST nodes for `ConstraintDecl` (`inside`, `dist`, `soft`, `unique`),
//!    `CovergroupDecl` (`Coverpoint`, `Cross`), and procedural task bodies (`ParBlock` `fork/join`,
//!    `disable fork`, `wait fork`, `@(cb)`, `#delay`, sequence item dispatch).

pub mod crv_parser;
pub mod hdl_lower;
pub use svcc_svlang::edition;

use std::collections::{HashMap, HashSet};
use std::time::Instant;
use svcc_ir::{
    BinKind, ClassDecl, ClockingDecl, ConstraintBlock, CovBin, CovergroupDecl, CoverpointDecl,
    CrossDecl, CrvArena, DpiDecl, EnumDecl, FieldDecl, FieldOps, Frontend, FrontendMetrics,
    InterfaceDecl, IrModule, IrType, JoinKind, MacroCallProvenance, MethodDecl, NettypeDecl,
    OwnershipMode, PackageFuncDecl, PhaseKind, Provenance, RalFieldMeta, RalMapSpec,
    RalRegInstance, ScalarKind, SchedOp, SourceLang, StructDecl, StructFieldDecl, SubComponentDecl,
    SvaPropertyDecl, SvccError, TlmConnection, TlmPortDecl, TlmPortKind, UvmRole,
};
use svcc_svlang::edition::EditionPolicy;
use svcc_svlang::model::extract_ral_blocks;
use svcc_svlang::model::{Design as SvModelDesign, PhaseKind as SvPhaseKind, UvmKind};
use svcc_svlang::syntax::{
    compile_source_with_policy, origin_location, NodeId, Origin, Severity, SyntaxKind, Tree,
};

#[derive(Clone, Debug)]
pub struct SvFrontend {
    pub fail_on_syntax_error: bool,
    /// Recover written base/property types from lossless CST on standalone VIP snippets (`P6`).
    pub cst_fallback: bool,
    /// IEEE 1364 / IEEE 1800 edition and feature policy enforced prior to parsing.
    pub edition_policy: EditionPolicy,
}

impl Default for SvFrontend {
    fn default() -> Self {
        Self::new()
    }
}

impl SvFrontend {
    pub fn new() -> Self {
        Self {
            fail_on_syntax_error: true,
            cst_fallback: true,
            edition_policy: EditionPolicy::all(),
        }
    }

    pub fn strict_semantic_only() -> Self {
        Self {
            fail_on_syntax_error: true,
            cst_fallback: false,
            edition_policy: EditionPolicy::all(),
        }
    }

    /// Configures the IEEE 1364 / IEEE 1800 [`EditionPolicy`] enforced by this front-end.
    pub fn with_edition_policy(mut self, policy: EditionPolicy) -> Self {
        self.edition_policy = policy;
        self
    }
}

impl Frontend for SvFrontend {
    fn name(&self) -> &'static str {
        "svlang-1800-2023"
    }

    fn lower_str(
        &self,
        filename: &str,
        source: &str,
    ) -> Result<(IrModule, FrontendMetrics), SvccError> {
        let t_parse = Instant::now();
        let comp = compile_source_with_policy(filename, source, self.edition_policy)
            .map_err(|msg| SvccError::new("svcc-front-sv/edition", format!("{filename}: {msg}")))?;
        let trees = comp.trees();
        if self.fail_on_syntax_error {
            let diags = comp.diagnostics();
            let syntax_errs: Vec<_> = diags
                .iter()
                .filter(|d| {
                    if d.severity != Severity::Error {
                        return false;
                    }
                    match d.stage {
                        svcc_svlang::syntax::DiagnosticStage::Parser => true,
                        svcc_svlang::syntax::DiagnosticStage::Preprocessor => {
                            !d.message.contains("unknown macro or directive `uvm_")
                                && !(self.cst_fallback
                                    && d.message.contains("cannot find include file"))
                        }
                        svcc_svlang::syntax::DiagnosticStage::Semantic => {
                            // Propagate IEEE 1800-2023 semantic errors; in standalone VIP
                            // `cst_fallback` mode (where `uvm_pkg` is not compiled alongside),
                            // only tolerate unresolved external UVM identifiers/types/packages.
                            if !self.cst_fallback {
                                true
                            } else {
                                !(d.message.starts_with("use of undeclared identifier '")
                                    || d.message.contains("unknown package 'uvm_pkg'")
                                    || d.message.contains("package 'uvm_pkg' not found"))
                            }
                        }
                        svcc_svlang::syntax::DiagnosticStage::FileList => true,
                    }
                })
                .collect();
            if !syntax_errs.is_empty() {
                let first = syntax_errs[0];
                return Err(SvccError::new(
                    "svcc-front-sv/parse",
                    format!(
                        "{}:{}:{}: {}",
                        first.file, first.line, first.column, first.message
                    ),
                ));
            }
        }
        let sv_design = SvModelDesign::from_sv(comp.design());
        let parse_us = t_parse.elapsed().as_micros() as u64;

        let t_lower = Instant::now();
        let ral_blocks = extract_ral_blocks(trees);
        let mut ral_regs_by_class = HashMap::new();
        let mut ral_blocks_by_class = HashMap::new();
        for blk in &ral_blocks {
            ral_blocks_by_class.insert(blk.name.clone(), blk.clone());
            for reg in &blk.registers {
                ral_regs_by_class.insert(reg.class_name.clone(), reg.clone());
            }
        }

        let mut module = IrModule::new(filename);
        let mut total_constraints = 0usize;
        let mut total_covergroups = 0usize;

        let mut cst_classes: HashMap<String, (&Tree, NodeId)> = HashMap::new();
        let mut cst_interfaces: Vec<(&Tree, NodeId)> = Vec::new();
        let mut cst_pkg_funcs: Vec<(String, &Tree, NodeId)> = Vec::new();
        let mut named_sva_props: HashMap<String, String> = HashMap::new();
        for tree in trees {
            collect_top_cst_items(
                tree,
                tree.root,
                None,
                &mut cst_classes,
                &mut cst_interfaces,
                &mut cst_pkg_funcs,
                &mut module.enums,
                &mut module.structs,
                &mut module.nettypes,
                &mut module.dpi_decls,
                &mut module.clockings,
                &mut named_sva_props,
                &mut module.properties,
                &mut module.module_names,
                &mut module.standalone_covergroups,
                &mut total_covergroups,
            );
        }

        let enum_widths: HashMap<String, u32> = module
            .enums
            .iter()
            .map(|e| (e.name.clone(), e.width))
            .collect();
        let nettype_names: HashSet<String> =
            module.nettypes.iter().map(|n| n.name.clone()).collect();
        let struct_names: HashSet<String> = module.structs.iter().map(|s| s.name.clone()).collect();
        let struct_widths: HashMap<String, u32> = module
            .structs
            .iter()
            .map(|s| {
                let total: u32 = s.fields.iter().map(|f| f.ty.width.max(1)).sum();
                (s.name.clone(), total.max(1))
            })
            .collect();
        let mut enum_consts: Vec<(String, u64, u32)> = module
            .enums
            .iter()
            .flat_map(|e| {
                e.variants
                    .iter()
                    .map(move |(vn, vv)| (vn.clone(), *vv, e.width))
            })
            .collect();

        // Resolve `parameter` and `localparam` symbolic constants across packages, classes, and modules
        // via `svlang::semantic::oracle::TypeOracle::eval`!
        let oracle = comp.type_oracle();
        for (tree_idx, tree) in trees.iter().enumerate() {
            collect_oracle_param_consts(&oracle, tree_idx, tree, tree.root, &mut enum_consts);
        }

        let clocking_names: HashSet<String> =
            module.clockings.iter().map(|c| c.name.clone()).collect();

        // Lower collected package-level functions (`package P; function ... endfunction`).
        for (pkg_name, tree, fn_node) in &cst_pkg_funcs {
            if let Some(pf) = extract_package_func_from_cst(
                pkg_name,
                tree,
                *fn_node,
                &clocking_names,
                &enum_widths,
                &struct_names,
                &struct_widths,
            ) {
                module.package_funcs.push(pf);
            }
        }

        // Lower collected `interface` declarations (signals, packed structs, BFM tasks/functions).
        for (tree, if_node) in &cst_interfaces {
            if let Some(iface) = extract_interface_from_cst(
                tree,
                *if_node,
                &clocking_names,
                &enum_widths,
                &struct_names,
                &struct_widths,
            ) {
                module.interfaces.push(iface);
            }
        }

        // Collect all user class names & roles first so component children & derived classes resolve
        let mut known_component_classes: HashSet<String> = HashSet::new();
        let mut class_roles: HashMap<String, UvmRole> = HashMap::new();
        for cls in sv_design.classes() {
            if cls.is_library {
                continue;
            }
            if cls.is_interface {
                class_roles.insert(cls.name.clone(), UvmRole::InterfaceClass);
                continue;
            }
            let cst_entry = cst_classes.get(&cls.name).copied();
            let eff_base = if !cls.base_name.is_empty() || !self.cst_fallback {
                cls.base_name.clone()
            } else if let Some((tree, cls_node)) = cst_entry {
                extract_cst_extends(tree, cls_node).0.unwrap_or_default()
            } else {
                String::new()
            };
            let r = map_uvm_role(cls.uvm, &eff_base);
            class_roles.insert(cls.name.clone(), r);
            if r.is_component() {
                known_component_classes.insert(cls.name.clone());
            }
        }
        // Propagate inherited UVM roles through user subclass chains (e.g. fast_item extends base_item)
        for _ in 0..4 {
            for cls in sv_design.classes() {
                if cls.is_library || cls.is_interface {
                    continue;
                }
                let cst_entry = cst_classes.get(&cls.name).copied();
                let eff_base = if !cls.base_name.is_empty() {
                    cls.base_name.clone()
                } else if let Some((tree, cls_node)) = cst_entry {
                    extract_cst_extends(tree, cls_node).0.unwrap_or_default()
                } else {
                    String::new()
                };
                if class_roles.get(&cls.name) == Some(&UvmRole::PlainClass) {
                    if let Some(&parent_role) = class_roles.get(&eff_base) {
                        if parent_role != UvmRole::PlainClass
                            && parent_role != UvmRole::InterfaceClass
                        {
                            class_roles.insert(cls.name.clone(), parent_role);
                            if parent_role.is_component() {
                                known_component_classes.insert(cls.name.clone());
                            }
                        }
                    }
                }
            }
        }

        for cls in sv_design.classes() {
            if cls.is_library {
                continue;
            }
            let cst_entry = cst_classes.get(&cls.name).copied();
            let (cst_base, item_type) = if self.cst_fallback {
                if let Some((tree, cls_node)) = cst_entry {
                    extract_cst_extends(tree, cls_node)
                } else {
                    (None, None)
                }
            } else {
                (None, None)
            };
            let effective_base = if !cls.base_name.is_empty() {
                cls.base_name.clone()
            } else {
                cst_base.unwrap_or_default()
            };

            let type_params = cst_entry
                .map(|(tree, cls_node)| extract_cst_type_params(tree, cls_node))
                .unwrap_or_default();
            let implements = cst_entry
                .map(|(tree, cls_node)| extract_cst_implements(tree, cls_node))
                .unwrap_or_default();

            let role = if cls.is_interface {
                UvmRole::InterfaceClass
            } else {
                class_roles
                    .get(&cls.name)
                    .copied()
                    .unwrap_or_else(|| map_uvm_role(cls.uvm, &effective_base))
            };
            let ral_reg = ral_regs_by_class.get(&cls.name);
            let ral_map = ral_blocks_by_class.get(&cls.name).map(|blk| RalMapSpec {
                map_name: "default_map".into(),
                base_addr: blk.base_addr,
                addr_unit_bytes: blk.addr_unit_bytes,
                registers: blk
                    .registers
                    .iter()
                    .map(|r| RalRegInstance {
                        inst_name: r.name.clone(),
                        class_name: r.class_name.clone(),
                        offset: r.offset,
                        rights: r.rights.clone(),
                    })
                    .collect(),
            });

            let mut covergroups = Vec::new();
            if let Some((tree, cls_node)) = cst_entry {
                for ch in tree.children(cls_node) {
                    if tree.kind(ch) == SyntaxKind::CovergroupDecl {
                        if let Some(cg) = extract_covergroup_from_cst(tree, ch) {
                            total_covergroups += 1;
                            covergroups.push(cg);
                        }
                    }
                }
            }

            let mut fields = Vec::new();
            let mut subcomponents = Vec::new();
            let mut tlm_ports = Vec::new();

            if let Some(reg_spec) = ral_reg {
                for rf in &reg_spec.fields {
                    fields.push(FieldDecl {
                        name: rf.name.clone(),
                        ty: IrType::bitvec(rf.width, false),
                        is_rand: rf.access != "RO",
                        is_randc: false,
                        ops: FieldOps::default(),
                        ral_meta: Some(RalFieldMeta {
                            lsb: rf.lsb,
                            width: rf.width,
                            access: rf.access.clone(),
                            volatile: rf.volatile,
                            reset: rf.reset,
                            has_reset: rf.has_reset,
                        }),
                        macro_use: None,
                    });
                }
            } else if role != UvmRole::RegBlock {
                for prop in &cls.properties {
                    let resolved_ty = if prop.ty.trim() == "<error>" && self.cst_fallback {
                        written_property_type(cst_entry, &prop.name)
                            .unwrap_or_else(|| prop.ty.clone())
                    } else {
                        prop.ty.clone()
                    };
                    let pty = resolved_ty.trim();
                    if pty == "uvm_reg_field" || covergroups.iter().any(|cg| cg.name == prop.name) {
                        continue;
                    }
                    if prop.is_virtual_interface || pty.starts_with("virtual ") {
                        let raw_vif = written_property_type(cst_entry, &prop.name)
                            .unwrap_or_else(|| pty.to_string());
                        if let Some(iface_name) = parse_virtual_interface_name(&raw_vif) {
                            fields.push(FieldDecl {
                                name: prop.name.clone(),
                                ty: IrType {
                                    kind: ScalarKind::VirtualInterface(iface_name),
                                    width: 64,
                                    signed: false,
                                    is_four_state: false,
                                },
                                is_rand: false,
                                is_randc: false,
                                ops: FieldOps::default(),
                                ral_meta: None,
                                macro_use: None,
                            });
                        }
                        continue;
                    }
                    if let Some(port) = parse_tlm_port_decl(&prop.name, pty) {
                        tlm_ports.push(port);
                        continue;
                    }
                    let base_ty = pty.split('#').next().unwrap_or(pty).trim();
                    if role.is_component() && known_component_classes.contains(base_ty) {
                        subcomponents.push(SubComponentDecl {
                            name: prop.name.clone(),
                            class_name: base_ty.to_string(),
                        });
                        continue;
                    }
                    let decl_dims = property_unpacked_dims(cst_entry, &prop.name);
                    let mut ty = parse_sv_property_type_with_structs(
                        pty,
                        &enum_widths,
                        &struct_names,
                        &struct_widths,
                    );
                    if let Some(dim) = decl_dims {
                        ty = wrap_sv_aggregate_dim(ty, &dim, &enum_widths, &struct_names);
                    }
                    let is_randc = source_property_is_randc(cst_entry, &prop.name);
                    fields.push(FieldDecl {
                        name: prop.name.clone(),
                        ty,
                        is_rand: prop.is_rand || is_randc,
                        is_randc,
                        ops: FieldOps::default(),
                        ral_meta: None,
                        macro_use: None,
                    });
                }
                // `sv-semantic` skips body population on unspecialized parameterized class
                // templates (`class C #(type T = ...) extends T;`); recover fields from CST.
                if fields.is_empty() && !type_params.is_empty() {
                    if let Some((tree, cls_node)) = cst_entry {
                        fields.extend(extract_cst_fields(
                            tree,
                            cls_node,
                            &enum_widths,
                            &struct_names,
                            &struct_widths,
                        ));
                    }
                }
            }

            let (prov_file, prov_line, prov_col, prov_end_line, prov_end_col, macro_uses) =
                extract_class_provenance(
                    cst_entry,
                    filename,
                    cls.loc.line,
                    cls.loc.column,
                    &cls.macros,
                );
            apply_uvm_field_macros_from_uses(&macro_uses, &mut fields);
            let mut registered_callbacks = Vec::new();
            for mu in &macro_uses {
                if mu.name == "uvm_register_cb" && mu.args.len() >= 2 {
                    registered_callbacks.push(mu.args[1].trim().to_string());
                }
            }

            let mut constraints = Vec::new();
            if let Some((tree, cls_node)) = cst_entry {
                constraints =
                    extract_class_constraints(tree, cls_node, &mut module.crv_arena, &enum_consts)?;
                total_constraints += constraints.len();
            }

            let tlm_connections = extract_tlm_connections_from_source(source, &cls.name);
            let cst_method_bodies = cst_entry
                .map(|(tree, cls_node)| {
                    extract_cst_method_bodies(
                        tree,
                        cls_node,
                        &clocking_names,
                        matches!(role, UvmRole::Reg | UvmRole::RegBlock),
                        &enum_widths,
                        &struct_names,
                        &struct_widths,
                    )
                })
                .unwrap_or_default();
            let cst_method_sigs = cst_entry
                .map(|(tree, cls_node)| extract_cst_method_sigs(tree, cls_node))
                .unwrap_or_default();

            let mut methods: Vec<MethodDecl> = cls
                .methods
                .iter()
                .filter(|m| !m.is_builtin && m.name != "new")
                .map(|m| {
                    let sig = cst_method_sigs.get(&m.name);
                    MethodDecl {
                        name: m.name.clone(),
                        phase: map_phase_kind(&m.name, m.phase),
                        is_task: m.is_task,
                        is_virtual: m.is_virtual,
                        is_pure_virtual: role == UvmRole::InterfaceClass
                            || sig.is_some_and(|s| s.0),
                        return_type: sig.and_then(|s| s.2.clone()),
                        params: sig.map(|s| s.3.clone()).unwrap_or_default(),
                        body_ops: cst_method_bodies.get(&m.name).cloned().unwrap_or_default(),
                    }
                })
                .collect();
            // Ensure pure-virtual CST methods (and generic parameterized class CST methods)
            // are captured even if `sv-semantic` omits them.
            if role == UvmRole::InterfaceClass || !type_params.is_empty() {
                for (mname, (is_pure, is_task, ret_ty, params)) in &cst_method_sigs {
                    if !methods.iter().any(|m| &m.name == mname) {
                        methods.push(MethodDecl {
                            name: mname.clone(),
                            phase: PhaseKind::Custom,
                            is_task: *is_task,
                            is_virtual: role == UvmRole::InterfaceClass || *is_pure,
                            is_pure_virtual: *is_pure || role == UvmRole::InterfaceClass,
                            return_type: ret_ty.clone(),
                            params: params.clone(),
                            body_ops: cst_method_bodies.get(mname).cloned().unwrap_or_default(),
                        });
                    }
                }
            }

            let macros = if macro_uses.is_empty() {
                cls.macros.iter().map(|m| m.name.clone()).collect()
            } else {
                macro_uses.iter().map(|m| m.name.clone()).collect()
            };
            module.classes.push(ClassDecl {
                name: cls.name.clone(),
                package_or_namespace: cls.scope.clone(),
                role,
                base_class: (!effective_base.is_empty()).then_some(effective_base),
                item_type,
                type_params,
                implements,
                registered_callbacks,
                ownership: OwnershipMode::SvGcHandle,
                sv_signedness: true,
                needs_value_copy_ctor: false,
                synthesize_field_methods: role == UvmRole::SequenceItem || role == UvmRole::Object,
                reg_width_bits: ral_reg
                    .map(|r| r.n_bits)
                    .or_else(|| (role == UvmRole::Reg).then_some(32)),
                ral_map,
                subcomponents,
                tlm_ports,
                tlm_connections,
                fields,
                constraints,
                covergroups,
                methods,
                provenance: Provenance {
                    source_lang: Some(SourceLang::SystemVerilogUvm),
                    file: prov_file,
                    line: prov_line,
                    column: prov_col,
                    end_line: prov_end_line,
                    end_column: prov_end_col,
                    original_macros: macros,
                    macro_uses,
                },
            });
        }

        // Recover module-scoped or local classes present in CST but omitted by `sv-semantic`.
        let mut cst_class_names: Vec<String> = cst_classes.keys().cloned().collect();
        cst_class_names.sort();
        for cname in cst_class_names {
            if module.classes.iter().any(|c| c.name == cname) {
                continue;
            }
            let (tree, cls_node) = cst_classes[&cname];
            let mut covergroups = Vec::new();
            for ch in tree.children(cls_node) {
                if tree.kind(ch) == SyntaxKind::CovergroupDecl {
                    if let Some(cg) = extract_covergroup_from_cst(tree, ch) {
                        total_covergroups += 1;
                        covergroups.push(cg);
                    }
                }
            }
            let fields =
                extract_cst_fields(tree, cls_node, &enum_widths, &struct_names, &struct_widths);
            let cst_method_sigs = extract_cst_method_sigs(tree, cls_node);
            let cst_method_bodies = extract_cst_method_bodies(
                tree,
                cls_node,
                &clocking_names,
                false,
                &enum_widths,
                &struct_names,
                &struct_widths,
            );
            let mut mnames: Vec<String> = cst_method_sigs.keys().cloned().collect();
            mnames.sort();
            let methods: Vec<MethodDecl> = mnames
                .into_iter()
                .map(|mname| {
                    let (is_pure, is_task, ret_ty, params) = cst_method_sigs[&mname].clone();
                    MethodDecl {
                        name: mname.clone(),
                        phase: PhaseKind::Custom,
                        is_task,
                        is_virtual: is_pure,
                        is_pure_virtual: is_pure,
                        return_type: ret_ty,
                        params,
                        body_ops: cst_method_bodies.get(&mname).cloned().unwrap_or_default(),
                    }
                })
                .collect();
            module.classes.push(ClassDecl {
                name: cname,
                package_or_namespace: String::new(),
                role: UvmRole::PlainClass,
                base_class: extract_cst_extends(tree, cls_node).0,
                item_type: None,
                type_params: extract_cst_type_params(tree, cls_node),
                implements: extract_cst_implements(tree, cls_node),
                registered_callbacks: Vec::new(),
                ownership: OwnershipMode::SvGcHandle,
                sv_signedness: true,
                needs_value_copy_ctor: false,
                synthesize_field_methods: false,
                reg_width_bits: None,
                ral_map: None,
                subcomponents: Vec::new(),
                tlm_ports: Vec::new(),
                tlm_connections: Vec::new(),
                fields,
                constraints: Vec::new(),
                covergroups,
                methods,
                provenance: Provenance {
                    source_lang: Some(SourceLang::SystemVerilogUvm),
                    file: filename.to_string(),
                    line: 0,
                    column: 0,
                    end_line: 0,
                    end_column: 0,
                    original_macros: Vec::new(),
                    macro_uses: Vec::new(),
                },
            });
        }

        if self.fail_on_syntax_error {
            validate_interface_classes(&module, &cst_classes)?;
            validate_duplicate_default_clockings(trees)?;
        }

        // Resolve any ClassRef fields/signals whose type name matches a declared real `nettype`.
        if !nettype_names.is_empty() {
            for st in &mut module.structs {
                for f in &mut st.fields {
                    rewrite_nettype_to_real(&mut f.ty, &nettype_names);
                }
            }
            for iface in &mut module.interfaces {
                for (_, pty) in &mut iface.ports {
                    rewrite_nettype_to_real(pty, &nettype_names);
                }
                for sig in &mut iface.signals {
                    rewrite_nettype_to_real(&mut sig.ty, &nettype_names);
                }
            }
            for cls in &mut module.classes {
                for f in &mut cls.fields {
                    rewrite_nettype_to_real(&mut f.ty, &nettype_names);
                }
            }
        }

        let lower_us = t_lower.elapsed().as_micros() as u64;
        let metrics = FrontendMetrics {
            frontend: self.name().to_string(),
            parse_us,
            lower_us,
            classes_lowered: module.classes.len(),
            constraints_lowered: total_constraints,
            covergroups_lowered: total_covergroups,
            properties_lowered: module.properties.len(),
        };
        Ok((module, metrics))
    }
}

fn collect_oracle_param_consts(
    oracle: &svcc_svlang::syntax::TypeOracle,
    tree_idx: usize,
    tree: &Tree,
    node: NodeId,
    out: &mut Vec<(String, u64, u32)>,
) {
    if tree.kind(node) == SyntaxKind::ParamDecl {
        for ch in tree.children(node) {
            if tree.kind(ch) == SyntaxKind::Declarator {
                let pname = tree
                    .child(ch, SyntaxKind::Name)
                    .map(|n| tree.bare_text(n).trim().to_string());
                let val_node = tree
                    .children(ch)
                    .find(|&c| !matches!(tree.kind(c), SyntaxKind::Name | SyntaxKind::Dim));
                if let (Some(name), Some(vn)) = (pname, val_node) {
                    if let Some((ival, w, _signed)) = oracle.eval(tree_idx, vn) {
                        out.push((name, ival as u64, w.max(1)));
                    }
                }
            }
        }
    }
    for ch in tree.children(node) {
        collect_oracle_param_consts(oracle, tree_idx, tree, ch, out);
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_top_cst_items<'a>(
    tree: &'a Tree,
    node: NodeId,
    cur_pkg: Option<&str>,
    cst_classes: &mut HashMap<String, (&'a Tree, NodeId)>,
    cst_interfaces: &mut Vec<(&'a Tree, NodeId)>,
    cst_pkg_funcs: &mut Vec<(String, &'a Tree, NodeId)>,
    enums: &mut Vec<EnumDecl>,
    structs: &mut Vec<StructDecl>,
    nettypes: &mut Vec<NettypeDecl>,
    dpi_decls: &mut Vec<DpiDecl>,
    clockings: &mut Vec<ClockingDecl>,
    named_props: &mut HashMap<String, String>,
    sva_props: &mut Vec<SvaPropertyDecl>,
    module_names: &mut Vec<String>,
    standalone_cgs: &mut Vec<CovergroupDecl>,
    total_cgs: &mut usize,
) {
    match tree.kind(node) {
        SyntaxKind::PackageDecl => {
            let pkg_name = tree
                .child(node, SyntaxKind::Name)
                .map(|n| tree.bare_text(n).trim().to_string())
                .unwrap_or_default();
            for ch in tree.children(node) {
                collect_top_cst_items(
                    tree,
                    ch,
                    Some(&pkg_name),
                    cst_classes,
                    cst_interfaces,
                    cst_pkg_funcs,
                    enums,
                    structs,
                    nettypes,
                    dpi_decls,
                    clockings,
                    named_props,
                    sva_props,
                    module_names,
                    standalone_cgs,
                    total_cgs,
                );
            }
        }
        SyntaxKind::InterfaceDecl => {
            cst_interfaces.push((tree, node));
            for ch in tree.children(node) {
                if matches!(
                    tree.kind(ch),
                    SyntaxKind::TypedefDecl
                        | SyntaxKind::NetTypeDecl
                        | SyntaxKind::ClockingDecl
                        | SyntaxKind::PropertyDecl
                        | SyntaxKind::ConcurrentAssert
                        | SyntaxKind::CovergroupDecl
                ) {
                    collect_top_cst_items(
                        tree,
                        ch,
                        None,
                        cst_classes,
                        cst_interfaces,
                        cst_pkg_funcs,
                        enums,
                        structs,
                        nettypes,
                        dpi_decls,
                        clockings,
                        named_props,
                        sva_props,
                        module_names,
                        standalone_cgs,
                        total_cgs,
                    );
                }
            }
        }
        SyntaxKind::FunctionDecl => {
            if let Some(pname) = cur_pkg {
                cst_pkg_funcs.push((pname.to_string(), tree, node));
            }
        }
        SyntaxKind::ModuleDecl => {
            if let Some(nm) = tree.child(node, SyntaxKind::Name) {
                let name = tree.bare_text(nm).trim().to_string();
                if name != "svcc_sva_assertions" {
                    module_names.push(name);
                }
            }
            for ch in tree.children(node) {
                collect_top_cst_items(
                    tree,
                    ch,
                    None,
                    cst_classes,
                    cst_interfaces,
                    cst_pkg_funcs,
                    enums,
                    structs,
                    nettypes,
                    dpi_decls,
                    clockings,
                    named_props,
                    sva_props,
                    module_names,
                    standalone_cgs,
                    total_cgs,
                );
            }
        }
        SyntaxKind::ClassDecl => {
            if let Some(nm) = tree.child(node, SyntaxKind::Name) {
                cst_classes.insert(tree.bare_text(nm).trim().to_string(), (tree, node));
            }
        }
        SyntaxKind::TypedefDecl => {
            let raw = tree.text(node);
            if let Some(en) = parse_typedef_enum(&raw) {
                enums.push(en);
            } else if let Some(st) = parse_typedef_struct(&raw, enums, structs, nettypes) {
                structs.push(st);
            }
        }
        SyntaxKind::NetTypeDecl => {
            let raw = tree.text(node);
            if let Some(nt) = parse_nettype_decl(&raw) {
                nettypes.push(nt);
            }
        }
        SyntaxKind::DpiImport | SyntaxKind::DpiExport => {
            if let Some(d) =
                parse_dpi_decl(&tree.text(node), tree.kind(node) == SyntaxKind::DpiExport)
            {
                dpi_decls.push(d);
            }
        }
        SyntaxKind::ClockingDecl => {
            if let Some(cb) = parse_clocking_decl(tree, node) {
                clockings.push(cb);
            }
        }
        SyntaxKind::PropertyDecl => {
            if let Some((pname, body)) = parse_named_property_decl(tree, node) {
                named_props.insert(pname, body);
            }
        }
        SyntaxKind::ConcurrentAssert => {
            if let Some(prop) = parse_concurrent_assert(tree, node, named_props, sva_props.len()) {
                sva_props.push(prop);
            }
        }
        SyntaxKind::CovergroupDecl => {
            if let Some(cg) = extract_covergroup_from_cst(tree, node) {
                *total_cgs += 1;
                standalone_cgs.push(cg);
            }
        }
        _ => {
            for ch in tree.children(node) {
                collect_top_cst_items(
                    tree,
                    ch,
                    cur_pkg,
                    cst_classes,
                    cst_interfaces,
                    cst_pkg_funcs,
                    enums,
                    structs,
                    nettypes,
                    dpi_decls,
                    clockings,
                    named_props,
                    sva_props,
                    module_names,
                    standalone_cgs,
                    total_cgs,
                );
            }
        }
    }
}

fn parse_virtual_interface_name(raw_ty: &str) -> Option<String> {
    let t = raw_ty.trim();
    let rest = t.strip_prefix("virtual")?.trim();
    let rest = rest
        .strip_prefix("interface")
        .map(str::trim)
        .unwrap_or(rest);
    let name = rest
        .split(|c: char| c.is_whitespace() || c == '#' || c == '.')
        .next()
        .unwrap_or("")
        .trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

fn extract_package_func_from_cst(
    pkg_name: &str,
    tree: &Tree,
    fn_node: NodeId,
    clocking_names: &HashSet<String>,
    enum_widths: &HashMap<String, u32>,
    struct_names: &HashSet<String>,
    struct_widths: &HashMap<String, u32>,
) -> Option<PackageFuncDecl> {
    let nm = tree.child(fn_node, SyntaxKind::Name)?;
    let fname = tree.bare_text(nm).trim().to_string();
    if fname.is_empty() || fname.contains("::") {
        return None;
    }
    let raw = tree.text(fn_node);
    let header = raw.split(';').next().unwrap_or(&raw).trim();
    let after_fn = header
        .split_once("function")
        .map(|x| x.1.trim())
        .unwrap_or("");
    let before_name = after_fn
        .split_once(&fname)
        .map(|x| x.0.trim())
        .unwrap_or("");
    let clean_ret = before_name
        .strip_prefix("automatic")
        .or_else(|| before_name.strip_prefix("static"))
        .unwrap_or(before_name)
        .trim();
    let return_type = sv_method_type_to_cpp(clean_ret);
    let mut params = Vec::new();
    if let (Some(lp), Some(rp)) = (header.find('('), header.rfind(')')) {
        let ps = header[lp + 1..rp].trim();
        if !ps.is_empty() {
            for p in ps.split(',') {
                let pt = p
                    .trim()
                    .strip_prefix("input ")
                    .or_else(|| p.trim().strip_prefix("output "))
                    .or_else(|| p.trim().strip_prefix("inout "))
                    .unwrap_or(p.trim())
                    .trim();
                let mut toks: Vec<&str> = pt.split_whitespace().collect();
                if let Some(raw_pname) = toks.pop() {
                    let (pname, is_dyn_arr) = if let Some(base) = raw_pname.strip_suffix("[]") {
                        (base, true)
                    } else {
                        (raw_pname, false)
                    };
                    let base_pty = sv_method_type_to_cpp(&toks.join(" "));
                    let pty = if is_dyn_arr {
                        format!("const std::vector<{base_pty}>&")
                    } else {
                        base_pty
                    };
                    params.push((pty, pname.to_string()));
                }
            }
        }
    }
    let body_ops = tree
        .child(fn_node, SyntaxKind::Body)
        .map(|b| {
            lower_stmt_children(
                tree,
                b,
                clocking_names,
                enum_widths,
                struct_names,
                struct_widths,
            )
        })
        .unwrap_or_default();
    Some(PackageFuncDecl {
        pkg_name: pkg_name.to_string(),
        name: fname,
        return_type,
        params,
        body_ops,
    })
}

fn extract_interface_from_cst(
    tree: &Tree,
    if_node: NodeId,
    clocking_names: &HashSet<String>,
    enum_widths: &HashMap<String, u32>,
    struct_names: &HashSet<String>,
    struct_widths: &HashMap<String, u32>,
) -> Option<InterfaceDecl> {
    let nm = tree.child(if_node, SyntaxKind::Name)?;
    let name = tree.bare_text(nm).trim().to_string();
    if name.is_empty() {
        return None;
    }
    let mut ports = Vec::new();
    let raw = tree.text(if_node);
    let header = raw.split(';').next().unwrap_or(&raw);
    if let (Some(lp), Some(rp)) = (header.find('('), header.rfind(')')) {
        for p in header[lp + 1..rp].split(',') {
            let pt = p
                .trim()
                .strip_prefix("input ")
                .or_else(|| p.trim().strip_prefix("output "))
                .or_else(|| p.trim().strip_prefix("inout "))
                .unwrap_or(p.trim())
                .trim();
            let mut toks = pt.rsplitn(2, char::is_whitespace);
            if let (Some(pname), Some(pty_s)) = (toks.next(), toks.next()) {
                let ty = parse_sv_property_type_with_structs(
                    pty_s.trim(),
                    enum_widths,
                    struct_names,
                    struct_widths,
                );
                ports.push((pname.trim().to_string(), ty));
            }
        }
    }
    let mut signals = Vec::new();
    for ch in tree.children(if_node) {
        if tree.kind(ch) != SyntaxKind::DataDecl {
            continue;
        }
        let Some(dt_node) = tree.child(ch, SyntaxKind::DataType) else {
            continue;
        };
        let dt_txt = tree.text(dt_node);
        for d in tree.children(ch) {
            if tree.kind(d) != SyntaxKind::Declarator {
                continue;
            }
            let Some(sn) = tree.child(d, SyntaxKind::Name) else {
                continue;
            };
            let sname = tree.bare_text(sn).trim().to_string();
            let mut ty = parse_sv_property_type_with_structs(
                &dt_txt,
                enum_widths,
                struct_names,
                struct_widths,
            );
            if let Some(dim) = tree.child(d, SyntaxKind::Dim) {
                let dim_s = tree.text(dim);
                ty = wrap_sv_aggregate_dim(ty, &dim_s, enum_widths, struct_names);
            }
            let decl_txt = tree.text(d);
            let default_expr = decl_txt
                .split_once('=')
                .map(|(_, r)| sv_default_to_cpp(r.trim()));
            signals.push(StructFieldDecl {
                name: sname,
                ty,
                default_expr,
            });
        }
    }
    let sigs = extract_cst_method_sigs(tree, if_node);
    let bodies = extract_cst_method_bodies(
        tree,
        if_node,
        clocking_names,
        false,
        enum_widths,
        struct_names,
        struct_widths,
    );
    let mut mnames: Vec<String> = sigs.keys().cloned().collect();
    mnames.sort();
    let methods = mnames
        .into_iter()
        .map(|mname| {
            let (is_pure, is_task, ret_ty, params) = sigs[&mname].clone();
            MethodDecl {
                name: mname.clone(),
                phase: PhaseKind::Custom,
                is_task,
                is_virtual: false,
                is_pure_virtual: is_pure,
                return_type: ret_ty,
                params,
                body_ops: bodies.get(&mname).cloned().unwrap_or_default(),
            }
        })
        .collect();
    Some(InterfaceDecl {
        name,
        ports,
        signals,
        methods,
    })
}

fn rewrite_nettype_to_real(ty: &mut IrType, nettype_names: &HashSet<String>) {
    match &mut ty.kind {
        ScalarKind::ClassRef(name) if nettype_names.contains(name) => {
            ty.kind = ScalarKind::Real;
            ty.width = 64;
            ty.signed = true;
            ty.is_four_state = false;
        }
        ScalarKind::DynamicArray(inner)
        | ScalarKind::Queue(inner)
        | ScalarKind::FixedArray { elem: inner, .. } => {
            rewrite_nettype_to_real(inner, nettype_names);
        }
        ScalarKind::AssocArray { key, val } => {
            rewrite_nettype_to_real(key, nettype_names);
            rewrite_nettype_to_real(val, nettype_names);
        }
        _ => {}
    }
}

/// Parses IEEE 1800-2023 §6.6.7 `nettype <data_type> <name> [with <resolve_func>];`.
fn parse_nettype_decl(raw: &str) -> Option<NettypeDecl> {
    let s = raw.trim().trim_end_matches(';').trim();
    let rest = s.strip_prefix("nettype")?.trim();
    let (before_with, resolve_func) = if let Some((lhs, rhs)) = rest.split_once(" with ") {
        let fn_name = rhs.trim().rsplit("::").next().unwrap_or(rhs.trim()).trim();
        (
            lhs.trim(),
            if fn_name.is_empty() {
                None
            } else {
                Some(fn_name.to_string())
            },
        )
    } else {
        (rest, None)
    };
    let mut toks = before_with.rsplitn(2, char::is_whitespace);
    let name = toks.next()?.trim().to_string();
    let dt_s = toks.next()?.trim();
    if name.is_empty() || dt_s.is_empty() {
        return None;
    }
    let data_type = parse_sv_property_type(dt_s, &HashMap::new());
    Some(NettypeDecl {
        name,
        data_type,
        resolve_func,
    })
}

fn parse_typedef_struct(
    raw: &str,
    enums: &[EnumDecl],
    existing_structs: &[StructDecl],
    nettypes: &[NettypeDecl],
) -> Option<StructDecl> {
    if !raw.contains("struct") {
        return None;
    }
    let lb = raw.find('{')?;
    let rb = raw.rfind('}')?;
    let header = &raw[..lb];
    let packed = header.split_whitespace().any(|w| w == "packed");
    let name = raw[rb + 1..]
        .trim()
        .trim_end_matches(';')
        .trim()
        .to_string();
    if name.is_empty() {
        return None;
    }
    let enum_widths: HashMap<String, u32> = enums.iter().map(|e| (e.name.clone(), e.width)).collect();
    let struct_names: HashSet<String> = existing_structs.iter().map(|s| s.name.clone()).collect();
    let struct_widths: HashMap<String, u32> = existing_structs
        .iter()
        .map(|s| {
            let total: u32 = s.fields.iter().map(|f| f.ty.width.max(1)).sum();
            (s.name.clone(), total.max(1))
        })
        .collect();
    let nettype_names: HashSet<String> = nettypes.iter().map(|n| n.name.clone()).collect();
    let mut fields = Vec::new();
    for stmt in raw[lb + 1..rb].split(';') {
        let s = stmt.trim();
        if s.is_empty() {
            continue;
        }
        let (decl_part, def_expr) = match s.split_once('=') {
            Some((l, r)) => (l.trim(), Some(sv_default_to_cpp(r.trim()))),
            None => (s, None),
        };
        // Split trailing unpacked array dimension if present, e.g. `logic [7:0] lanes [0:3]`
        let (decl_no_dim, unpacked_dim) = if decl_part.ends_with(']') {
            if let Some(lb_u) = decl_part.rfind('[') {
                let before = decl_part[..lb_u].trim();
                // Only treat as unpacked dim if there is a field name before `[`
                if before
                    .chars()
                    .last()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    (before, Some(decl_part[lb_u..].trim()))
                } else {
                    (decl_part, None)
                }
            } else {
                (decl_part, None)
            }
        } else {
            (decl_part, None)
        };
        let mut toks = decl_no_dim.rsplitn(2, char::is_whitespace);
        let fname = toks.next()?.trim().to_string();
        let fty_s = toks.next()?.trim();
        if fname.is_empty() || fty_s.is_empty() {
            continue;
        }
        let mut ty = parse_sv_property_type_with_structs(
            fty_s,
            &enum_widths,
            &struct_names,
            &struct_widths,
        );
        rewrite_nettype_to_real(&mut ty, &nettype_names);
        if let Some(dim_s) = unpacked_dim {
            ty = wrap_sv_aggregate_dim(ty, dim_s, &enum_widths, &struct_names);
        }
        fields.push(StructFieldDecl {
            name: fname,
            ty,
            default_expr: def_expr,
        });
    }
    Some(StructDecl {
        name,
        packed,
        fields,
    })
}

fn sv_four_state_lit_to_cpp(t: &str) -> Option<String> {
    let s = t.trim();
    if s == "'x" || s == "'X" {
        return Some("sc_dt::SC_LOGIC_X".into());
    }
    if s == "'z" || s == "'Z" {
        return Some("sc_dt::SC_LOGIC_Z".into());
    }
    let (w_s, rest) = s.split_once('\'')?;
    let w: u32 = w_s.trim().parse().ok()?;
    if w == 0 {
        return None;
    }
    let r = rest.trim();
    let r_no_s = r
        .strip_prefix('s')
        .or_else(|| r.strip_prefix('S'))
        .unwrap_or(r);
    let (radix, digits) = if let Some(d) = r_no_s
        .strip_prefix('b')
        .or_else(|| r_no_s.strip_prefix('B'))
    {
        (2u32, d)
    } else if let Some(d) = r_no_s
        .strip_prefix('h')
        .or_else(|| r_no_s.strip_prefix('H'))
    {
        (16u32, d)
    } else {
        let d = r_no_s
            .strip_prefix('o')
            .or_else(|| r_no_s.strip_prefix('O'))?;
        (8u32, d)
    };
    let clean: String = digits.chars().filter(|&c| c != '_').collect();
    if !clean
        .chars()
        .any(|c| matches!(c, 'x' | 'X' | 'z' | 'Z' | '?'))
    {
        return None;
    }
    let mut bits = String::new();
    match radix {
        2 => {
            for c in clean.chars() {
                match c {
                    '0' => bits.push('0'),
                    '1' => bits.push('1'),
                    'x' | 'X' => bits.push('X'),
                    'z' | 'Z' | '?' => bits.push('Z'),
                    _ => return None,
                }
            }
        }
        16 => {
            for c in clean.chars() {
                let nib = match c {
                    '0'..='9' => format!("{:04b}", (c as u8) - b'0'),
                    'a'..='f' => format!("{:04b}", 10 + (c as u8) - b'a'),
                    'A'..='F' => format!("{:04b}", 10 + (c as u8) - b'A'),
                    'x' | 'X' => "XXXX".into(),
                    'z' | 'Z' | '?' => "ZZZZ".into(),
                    _ => return None,
                };
                bits.push_str(&nib);
            }
        }
        8 => {
            for c in clean.chars() {
                let oct = match c {
                    '0'..='7' => format!("{:03b}", (c as u8) - b'0'),
                    'x' | 'X' => "XXX".into(),
                    'z' | 'Z' | '?' => "ZZZ".into(),
                    _ => return None,
                };
                bits.push_str(&oct);
            }
        }
        _ => return None,
    }
    let w_usize = w as usize;
    let padded = if bits.len() > w_usize {
        bits[bits.len() - w_usize..].to_string()
    } else if bits.len() < w_usize {
        // IEEE 1800-2023 §5.7.1: left-extend X/Z when MSB is X/Z, else 0.
        let ext = match bits.chars().next() {
            Some('X') => 'X',
            Some('Z') => 'Z',
            _ => '0',
        };
        let mut s_pad = String::with_capacity(w_usize);
        for _ in 0..(w_usize - bits.len()) {
            s_pad.push(ext);
        }
        s_pad.push_str(&bits);
        s_pad
    } else {
        bits
    };
    Some(format!("sc_dt::sc_lv<{w}>(\"{padded}\")"))
}

fn sv_default_to_cpp(raw: &str) -> String {
    let t = raw.trim();
    if t.starts_with('"') && t.ends_with('"') {
        return t.to_string();
    }
    if let Some(lv4) = sv_four_state_lit_to_cpp(t) {
        return lv4;
    }
    if let Ok((val, _w, signed)) = crv_parser::parse_sv_literal(t) {
        if signed {
            return format!("{val}");
        }
        return if val >= 16 {
            format!("0x{val:X}U")
        } else {
            format!("{val}U")
        };
    }
    t.to_string()
}

fn parse_dpi_decl(raw: &str, is_export: bool) -> Option<DpiDecl> {
    let s = raw.trim().trim_end_matches(';').trim();
    // e.g. `import "DPI-C" [pure|context] [c_name =] function int sv_fn(input int a, input int b)`
    // or   `export "DPI-C" [c_name =] function sv_fn`
    let after_dpi = s.split_once("\"DPI-C\"")?.1.trim();
    let mut rem = after_dpi;
    for kw in ["pure", "context"] {
        if let Some(r) = rem.strip_prefix(kw) {
            if r.starts_with(char::is_whitespace) {
                rem = r.trim();
            }
        }
    }
    let mut explicit_c_name: Option<String> = None;
    if let Some((lhs, rhs)) = rem.split_once('=') {
        let lhs_t = lhs.trim();
        if !lhs_t.contains(' ') && !lhs_t.is_empty() {
            explicit_c_name = Some(lhs_t.to_string());
            rem = rhs.trim();
        }
    }
    let rem = rem
        .strip_prefix("function")
        .or_else(|| rem.strip_prefix("task"))?
        .trim();
    if is_export && !rem.contains('(') {
        let sv_name = rem.trim().to_string();
        let c_name = explicit_c_name.unwrap_or_else(|| sv_name.clone());
        return Some(DpiDecl {
            is_export: true,
            c_name,
            sv_name,
            return_type: "void".into(),
            params: Vec::new(),
        });
    }
    let lp = rem.find('(')?;
    let rp = rem.rfind(')')?;
    let head = rem[..lp].trim();
    let params_str = rem[lp + 1..rp].trim();
    let mut parts: Vec<&str> = head.split_whitespace().collect();
    let sv_name = parts.pop()?.to_string();
    let ret_sv = parts.join(" ");
    let return_type = sv_simple_type_to_cpp(&ret_sv);
    let c_name = explicit_c_name.unwrap_or_else(|| sv_name.clone());
    let mut params = Vec::new();
    if !params_str.is_empty() {
        for p in params_str.split(',') {
            let pt = p.trim();
            if pt.is_empty() {
                continue;
            }
            let pt = pt
                .strip_prefix("input ")
                .or_else(|| pt.strip_prefix("output "))
                .or_else(|| pt.strip_prefix("inout "))
                .unwrap_or(pt)
                .trim();
            let mut ptoks: Vec<&str> = pt.split_whitespace().collect();
            if let Some(pname) = ptoks.pop() {
                let pty_sv = ptoks.join(" ");
                let pty_cpp = if p.trim().starts_with("output ") || p.trim().starts_with("inout ") {
                    format!("{}*", sv_simple_type_to_cpp(&pty_sv))
                } else {
                    sv_simple_type_to_cpp(&pty_sv)
                };
                params.push((pty_cpp, pname.to_string()));
            }
        }
    }
    Some(DpiDecl {
        is_export,
        c_name,
        sv_name,
        return_type,
        params,
    })
}

fn sv_method_type_to_cpp(sv_ty: &str) -> String {
    match sv_ty.trim() {
        "string" => "std::string".into(),
        "shortreal" | "wreal" | "wreal1driver" | "wreal4state" | "wrealavg" | "wrealsum"
        | "wrealmin" | "wrealmax" => "double".into(),
        other => sv_simple_type_to_cpp(other),
    }
}

fn sv_simple_type_to_cpp(sv_ty: &str) -> String {
    match sv_ty.trim() {
        "" | "void" => "void".into(),
        "bit" => "bool".into(),
        "byte" => "int8_t".into(),
        "byte unsigned" => "uint8_t".into(),
        "shortint" => "int16_t".into(),
        "shortint unsigned" => "uint16_t".into(),
        "int" | "integer" => "int32_t".into(),
        "int unsigned" => "uint32_t".into(),
        "longint" => "int64_t".into(),
        "longint unsigned" => "uint64_t".into(),
        "real" => "double".into(),
        "string" => "const char*".into(),
        "chandle" => "void*".into(),
        other => {
            if other.starts_with("bit") || other.starts_with("logic") {
                if let (Some(lb), Some(rb)) = (other.find('['), other.rfind(']')) {
                    if let Some((msb_s, lsb_s)) = other[lb + 1..rb].split_once(':') {
                        if let (Ok(msb), Ok(lsb)) =
                            (msb_s.trim().parse::<i64>(), lsb_s.trim().parse::<i64>())
                        {
                            let w = ((msb - lsb).unsigned_abs() as u32) + 1;
                            if w > 32 {
                                return "uint64_t".into();
                            }
                        }
                    }
                }
                "uint32_t".into()
            } else {
                other.to_string()
            }
        }
    }
}

fn parse_typedef_enum(raw: &str) -> Option<EnumDecl> {
    if !raw.contains("enum") {
        return None;
    }
    let lb = raw.find('{')?;
    let rb = raw.rfind('}')?;
    let header = &raw[..lb];
    let name = raw[rb + 1..]
        .trim()
        .trim_end_matches(';')
        .trim()
        .to_string();
    if name.is_empty() {
        return None;
    }
    let width = if let (Some(bl), Some(br)) = (header.find('['), header.find(']')) {
        let rng = &header[bl + 1..br];
        if let Some((m, l)) = rng.split_once(':') {
            let msb = m.trim().parse::<i64>().unwrap_or(1);
            let lsb = l.trim().parse::<i64>().unwrap_or(0);
            ((msb - lsb).unsigned_abs() as u32) + 1
        } else {
            32
        }
    } else {
        32
    };

    let mut variants = Vec::new();
    let mut next_val = 0u64;
    for item in raw[lb + 1..rb].split(',') {
        let it = item.trim();
        if it.is_empty() {
            continue;
        }
        if let Some((vname, vexpr)) = it.split_once('=') {
            let val = crv_parser::parse_sv_literal(vexpr.trim())
                .map(|t| t.0 as u64)
                .unwrap_or(next_val);
            variants.push((vname.trim().to_string(), val));
            next_val = val + 1;
        } else {
            variants.push((it.to_string(), next_val));
            next_val += 1;
        }
    }
    Some(EnumDecl {
        name,
        width,
        variants,
    })
}

fn parse_clocking_decl(tree: &Tree, node: NodeId) -> Option<ClockingDecl> {
    let raw = tree.text(node);
    let name = tree
        .child(node, SyntaxKind::Name)
        .map(|n| tree.bare_text(n).trim().to_string())
        .unwrap_or_else(|| "cb".into());
    let mut clock_signal = "clk".to_string();
    if let Some(at_idx) = raw.find("@(") {
        if let Some(end_p) = raw[at_idx + 2..].find(')') {
            let ev = raw[at_idx + 2..at_idx + 2 + end_p].trim();
            clock_signal = ev
                .trim_start_matches("posedge")
                .trim_start_matches("negedge")
                .trim()
                .to_string();
        }
    }

    let mut input_1step = Vec::new();
    let mut outputs = Vec::new();
    for line in raw.lines() {
        let l = line.trim().trim_end_matches(';');
        if l.starts_with("default ") {
            continue;
        }
        if let Some(rest) = l.strip_prefix("input") {
            let clean = rest.trim().trim_start_matches("#1step").trim();
            for sig in clean.split(',') {
                let s = sig.split_whitespace().last().unwrap_or("").trim();
                if !s.is_empty() {
                    input_1step.push(s.to_string());
                }
            }
        } else if let Some(rest) = l.strip_prefix("output") {
            let clean = rest
                .trim()
                .trim_start_matches("#0")
                .trim_start_matches("#1")
                .trim();
            for sig in clean.split(',') {
                let s = sig.split_whitespace().last().unwrap_or("").trim();
                if !s.is_empty() {
                    outputs.push(s.to_string());
                }
            }
        }
    }
    Some(ClockingDecl {
        name,
        clock_signal,
        input_1step_signals: input_1step,
        output_signals: outputs,
    })
}

fn parse_named_property_decl(tree: &Tree, node: NodeId) -> Option<(String, String)> {
    let name = tree
        .child(node, SyntaxKind::Name)
        .map(|n| tree.bare_text(n).trim().to_string())?;
    let raw = tree.text(node);
    let (_, after_semi) = raw.split_once(';')?;
    let body = after_semi
        .rsplit_once("endproperty")
        .map(|(b, _)| b.trim().trim_end_matches(';').trim().to_string())?;
    Some((name, body))
}

fn parse_concurrent_assert(
    tree: &Tree,
    node: NodeId,
    named_props: &HashMap<String, String>,
    idx: usize,
) -> Option<SvaPropertyDecl> {
    let raw = tree.text(node);
    let trimmed = raw.trim();
    let (label, rest) = if let Some(lbl) = tree.child(node, SyntaxKind::StmtLabel) {
        let l = tree.bare_text(lbl).trim().trim_end_matches(':').to_string();
        let after = trimmed
            .split_once(':')
            .map(|x| x.1.trim())
            .unwrap_or(trimmed);
        (l, after)
    } else {
        (format!("sva_prop_{idx}"), trimmed)
    };

    let is_cover = rest.starts_with("cover ");
    let lp = rest.find('(')?;
    // Extract outer `property ( ... )` balanced parens
    let mut depth = 0usize;
    let mut rp = None;
    for (i, ch) in rest[lp..].char_indices() {
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
            if depth == 0 {
                rp = Some(lp + i);
                break;
            }
        }
    }
    let inner_raw = rest[lp + 1..rp?].trim();
    let spec = named_props
        .get(inner_raw)
        .map(String::as_str)
        .unwrap_or(inner_raw);
    parse_sva_property_body(label, is_cover, spec)
}

pub fn parse_sva_property_body(
    name: String,
    is_cover: bool,
    spec: &str,
) -> Option<SvaPropertyDecl> {
    let mut rem = spec.trim();
    let mut clock_signal = "clk".to_string();
    if let Some(after_at) = rem.strip_prefix("@(") {
        let end_p = after_at.find(')')?;
        let ev = after_at[..end_p].trim();
        clock_signal = ev
            .trim_start_matches("posedge")
            .trim_start_matches("negedge")
            .trim()
            .to_string();
        rem = after_at[end_p + 1..].trim();
    }

    let mut disable_iff = None;
    if let Some(after_dis) = rem.strip_prefix("disable iff") {
        let after_dis = after_dis.trim();
        if let Some(after_lp) = after_dis.strip_prefix('(') {
            let mut depth = 1usize;
            let mut end_d = 0usize;
            for (i, ch) in after_lp.char_indices() {
                if ch == '(' {
                    depth += 1;
                } else if ch == ')' {
                    depth -= 1;
                    if depth == 0 {
                        end_d = i;
                        break;
                    }
                }
            }
            disable_iff = Some(after_lp[..end_d].trim().to_string());
            rem = after_lp[end_d + 1..].trim();
        }
    }

    let (antecedent, default_min, rhs_raw) = if let Some((a, b)) = rem.split_once("|->") {
        (a.trim().to_string(), 0u32, b.trim())
    } else if let Some((a, b)) = rem.split_once("|=>") {
        (a.trim().to_string(), 1u32, b.trim())
    } else {
        return None;
    };

    let (min_delay, max_delay, consequent) = if let Some(after_h) = rhs_raw.strip_prefix("##[") {
        let rb = after_h.find(']')?;
        let rng = &after_h[..rb];
        let (lo_s, hi_s) = rng.split_once(':')?;
        let lo = lo_s.trim().parse::<u32>().unwrap_or(default_min) + default_min;
        let hi = hi_s.trim().parse::<u32>().unwrap_or(lo) + default_min;
        (lo, hi, after_h[rb + 1..].trim().to_string())
    } else if let Some(after_h) = rhs_raw.strip_prefix("##") {
        let num_end = after_h
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(after_h.len());
        let d = after_h[..num_end].parse::<u32>().unwrap_or(0) + default_min;
        (d, d, after_h[num_end..].trim().to_string())
    } else {
        (default_min, default_min, rhs_raw.to_string())
    };

    Some(SvaPropertyDecl {
        name,
        clock_signal,
        disable_iff,
        antecedent,
        min_delay,
        max_delay,
        consequent,
        is_cover,
    })
}

fn parse_tlm_port_decl(name: &str, pty: &str) -> Option<TlmPortDecl> {
    let item_ty = if let (Some(lp), Some(rp)) = (pty.find('('), pty.rfind(')')) {
        pty[lp + 1..rp]
            .split(',')
            .next()
            .unwrap_or("uvm_sequence_item")
            .trim()
            .to_string()
    } else {
        "uvm_sequence_item".into()
    };

    if pty.starts_with("uvm_analysis_port") {
        Some(TlmPortDecl {
            name: name.to_string(),
            kind: TlmPortKind::AnalysisPort,
            item_type: item_ty,
        })
    } else if pty.starts_with("uvm_analysis_imp") || pty.starts_with("uvm_analysis_export") {
        Some(TlmPortDecl {
            name: name.to_string(),
            kind: TlmPortKind::AnalysisExport,
            item_type: item_ty,
        })
    } else if pty.starts_with("uvm_tlm_analysis_fifo") {
        Some(TlmPortDecl {
            name: name.to_string(),
            kind: TlmPortKind::AnalysisFifo,
            item_type: item_ty,
        })
    } else if pty.starts_with("uvm_seq_item_pull_port") {
        Some(TlmPortDecl {
            name: name.to_string(),
            kind: TlmPortKind::SeqItemPullPort,
            item_type: item_ty,
        })
    } else if pty.starts_with("uvm_tlm_b_initiator_socket")
        || pty.starts_with("uvm_tlm_nb_initiator_socket")
    {
        Some(TlmPortDecl {
            name: name.to_string(),
            kind: TlmPortKind::Tlm2InitiatorSocket,
            item_type: item_ty,
        })
    } else if pty.starts_with("uvm_tlm_b_target_socket")
        || pty.starts_with("uvm_tlm_nb_target_socket")
    {
        Some(TlmPortDecl {
            name: name.to_string(),
            kind: TlmPortKind::Tlm2TargetSocket,
            item_type: item_ty,
        })
    } else {
        None
    }
}

fn extract_tlm_connections_from_source(source: &str, class_name: &str) -> Vec<TlmConnection> {
    let mut out = Vec::new();
    let marker = format!("class {class_name}");
    let Some(start) = source.find(&marker) else {
        return out;
    };
    let body = source[start..].split("endclass").next().unwrap_or("");
    for line in body.lines() {
        let l = line
            .split("//")
            .next()
            .unwrap_or("")
            .trim()
            .trim_end_matches(';');
        if let Some((lhs, rhs)) = l.split_once(".connect(") {
            if let Some(target) = rhs.strip_suffix(')') {
                out.push(TlmConnection {
                    initiator: lhs.trim().to_string(),
                    target: target.trim().to_string(),
                });
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn extract_cst_method_bodies(
    tree: &Tree,
    cls_node: NodeId,
    clocking_names: &HashSet<String>,
    skip_build: bool,
    enum_widths: &HashMap<String, u32>,
    struct_names: &HashSet<String>,
    struct_widths: &HashMap<String, u32>,
) -> HashMap<String, Vec<SchedOp>> {
    let mut map = HashMap::new();
    for ch in tree.children(cls_node) {
        let k = tree.kind(ch);
        if matches!(k, SyntaxKind::FunctionDecl | SyntaxKind::TaskDecl) {
            let Some(nm) = tree.child(ch, SyntaxKind::Name) else {
                continue;
            };
            let mname = tree.bare_text(nm).trim().to_string();
            if matches!(mname.as_str(), "new" | "do_copy" | "do_compare")
                || (skip_build && mname == "build")
            {
                continue;
            }
            if let Some(body_node) = tree.child(ch, SyntaxKind::Body) {
                let mut ops = lower_stmt_children(
                    tree,
                    body_node,
                    clocking_names,
                    enum_widths,
                    struct_names,
                    struct_widths,
                );
                if mname == "build_phase" {
                    // Keep only explicit config_db / factory override ops in build_phase (subcomp creation is auto-emitted)
                    ops.retain(|op| {
                        matches!(
                            op,
                            SchedOp::ConfigDbSet { .. }
                                | SchedOp::ConfigDbGet { .. }
                                | SchedOp::FactoryTypeOverride { .. }
                                | SchedOp::FactoryInstOverride { .. }
                        )
                    });
                } else if mname == "connect_phase" {
                    // TLM .connect() lines are emitted from cls.tlm_connections; keep non-connect ops
                    ops.retain(|op| {
                        !matches!(op, SchedOp::Call { stmt } if stmt.contains(".connect(") || stmt.starts_with("super.connect_phase"))
                    });
                }
                if !ops.is_empty() {
                    map.insert(mname, ops);
                }
            }
        }
    }
    map
}

#[allow(clippy::type_complexity)]
fn extract_cst_method_sigs(
    tree: &Tree,
    cls_node: NodeId,
) -> HashMap<String, (bool, bool, Option<String>, Vec<(String, String)>)> {
    let mut map = HashMap::new();
    for ch in tree.children(cls_node) {
        let k = tree.kind(ch);
        if matches!(
            k,
            SyntaxKind::FunctionDecl | SyntaxKind::TaskDecl | SyntaxKind::MethodPrototype
        ) {
            let Some(nm) = tree.child(ch, SyntaxKind::Name) else {
                continue;
            };
            let mname = tree.bare_text(nm).trim().to_string();
            if mname == "new" {
                continue;
            }
            let raw = tree.text(ch);
            let header = raw.split(';').next().unwrap_or(&raw).trim();
            let is_pure =
                header.starts_with("pure ") || header.split_whitespace().any(|w| w == "pure");
            let is_task = k == SyntaxKind::TaskDecl
                || (k == SyntaxKind::MethodPrototype
                    && header.split_whitespace().any(|w| w == "task"));
            let ret_type = if is_task {
                Some("void".into())
            } else {
                let after_fn = header
                    .split_once("function")
                    .map(|x| x.1.trim())
                    .unwrap_or("");
                let before_name = after_fn
                    .split_once(&mname)
                    .map(|x| x.0.trim())
                    .unwrap_or("");
                let clean = before_name
                    .strip_prefix("automatic")
                    .or_else(|| before_name.strip_prefix("static"))
                    .unwrap_or(before_name)
                    .trim();
                Some(sv_method_type_to_cpp(clean))
            };
            let mut params = Vec::new();
            if let (Some(lp), Some(rp)) = (header.find('('), header.rfind(')')) {
                let ps = header[lp + 1..rp].trim();
                if !ps.is_empty() {
                    for p in ps.split(',') {
                        let pt = p
                            .trim()
                            .strip_prefix("input ")
                            .or_else(|| p.trim().strip_prefix("output "))
                            .unwrap_or(p.trim())
                            .trim();
                        let mut toks: Vec<&str> = pt.split_whitespace().collect();
                        if let Some(pname) = toks.pop() {
                            let pty = sv_method_type_to_cpp(&toks.join(" "));
                            params.push((pty, pname.to_string()));
                        }
                    }
                }
            }
            map.insert(mname, (is_pure, is_task, ret_type, params));
        }
    }
    map
}

fn extract_cst_fields(
    tree: &Tree,
    cls_node: NodeId,
    enum_widths: &HashMap<String, u32>,
    struct_names: &HashSet<String>,
    struct_widths: &HashMap<String, u32>,
) -> Vec<FieldDecl> {
    let mut fields = Vec::new();
    for ch in tree.children(cls_node) {
        if tree.kind(ch) != SyntaxKind::DataDecl {
            continue;
        }
        let raw_decl = tree.text(ch);
        let is_randc = raw_decl.split_whitespace().any(|w| w == "randc");
        let is_rand = is_randc || raw_decl.split_whitespace().any(|w| w == "rand");
        let Some(dt_node) = tree.child(ch, SyntaxKind::DataType) else {
            continue;
        };
        let dt_txt = tree.text(dt_node);
        for d in tree.children(ch) {
            if tree.kind(d) != SyntaxKind::Declarator {
                continue;
            }
            let Some(nm) = tree.child(d, SyntaxKind::Name) else {
                continue;
            };
            let fname = tree.bare_text(nm).trim().to_string();
            let mut ty = if let Some(iface) = parse_virtual_interface_name(&dt_txt) {
                IrType {
                    kind: ScalarKind::VirtualInterface(iface),
                    width: 64,
                    signed: false,
                    is_four_state: false,
                }
            } else {
                parse_sv_property_type_with_structs(
                    &dt_txt,
                    enum_widths,
                    struct_names,
                    struct_widths,
                )
            };
            if let Some(dim) = tree.child(d, SyntaxKind::Dim) {
                let dim_s = tree.text(dim);
                ty = wrap_sv_aggregate_dim(ty, &dim_s, enum_widths, struct_names);
            }
            fields.push(FieldDecl {
                name: fname,
                ty,
                is_rand,
                is_randc,
                ops: FieldOps::default(),
                ral_meta: None,
                macro_use: None,
            });
        }
    }
    fields
}

/// IEEE 1800-2023 §8.26: validate interface class member restrictions and concrete implementation
/// of all inherited pure virtual methods.
fn validate_interface_classes(
    module: &IrModule,
    cst_classes: &HashMap<String, (&Tree, NodeId)>,
) -> Result<(), SvccError> {
    let mut iface_methods: HashMap<&str, Vec<&str>> = HashMap::new();
    for cls in &module.classes {
        if cls.role != UvmRole::InterfaceClass {
            continue;
        }
        if let Some(f) = cls.fields.first() {
            return Err(SvccError::new(
                "svcc-front-sv/semantic",
                format!(
                    "interface class '{}' cannot declare data property '{}' (IEEE 1800-2023 §8.26)",
                    cls.name, f.name
                ),
            ));
        }
        if let Some((tree, cls_node)) = cst_classes.get(&cls.name) {
            for ch in tree.children(*cls_node) {
                if matches!(
                    tree.kind(ch),
                    SyntaxKind::FunctionDecl | SyntaxKind::TaskDecl
                ) {
                    let mname = tree
                        .child(ch, SyntaxKind::Name)
                        .map(|n| tree.bare_text(n).trim().to_string())
                        .unwrap_or_default();
                    return Err(SvccError::new(
                        "svcc-front-sv/semantic",
                        format!(
                            "interface class '{}' cannot declare non-pure method '{}' (IEEE 1800-2023 §8.26)",
                            cls.name, mname
                        ),
                    ));
                }
            }
        }
        let req: Vec<&str> = cls.methods.iter().map(|m| m.name.as_str()).collect();
        iface_methods.insert(cls.name.as_str(), req);
    }

    let class_by_name: HashMap<&str, &ClassDecl> = module
        .classes
        .iter()
        .map(|c| (c.name.as_str(), c))
        .collect();
    for cls in &module.classes {
        if cls.role == UvmRole::InterfaceClass || cls.implements.is_empty() {
            continue;
        }
        // Abstract (`virtual class`) classes may defer implementing pure virtuals (§8.26.4).
        let is_virtual_class = cst_classes.get(&cls.name).is_some_and(|(tree, node)| {
            let hdr = tree.text(*node);
            hdr.split(';')
                .next()
                .unwrap_or("")
                .trim_start()
                .starts_with("virtual ")
        });
        if is_virtual_class {
            continue;
        }
        let mut defined: HashSet<&str> = HashSet::new();
        let mut cur: Option<&ClassDecl> = Some(cls);
        let mut depth = 0usize;
        while let Some(c) = cur {
            if depth > 16 {
                break;
            }
            depth += 1;
            for m in &c.methods {
                if !m.is_pure_virtual {
                    defined.insert(m.name.as_str());
                }
            }
            cur = c
                .base_class
                .as_deref()
                .and_then(|b| class_by_name.get(b).copied());
        }
        for imp in &cls.implements {
            if let Some(reqs) = iface_methods.get(imp.as_str()) {
                for &mname in reqs {
                    if !defined.contains(mname) {
                        return Err(SvccError::new(
                            "svcc-front-sv/semantic",
                            format!(
                                "class '{}' implementing interface class '{}' must implement pure virtual method '{}' (IEEE 1800-2023 §8.26)",
                                cls.name, imp, mname
                            ),
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

/// IEEE 1800-2023 §14.12: at most one `default clocking` declaration is legal per scope.
fn validate_duplicate_default_clockings(trees: &[Tree]) -> Result<(), SvccError> {
    fn check_scope(tree: &Tree, scope: NodeId) -> Result<(), SvccError> {
        let mut default_count = 0usize;
        for ch in tree.children(scope) {
            match tree.kind(ch) {
                SyntaxKind::ClockingDecl => {
                    let hdr = tree.text(ch);
                    let first = hdr.split_whitespace().next().unwrap_or("");
                    if first == "default" {
                        default_count += 1;
                        if default_count > 1 {
                            let scope_name = tree
                                .child(scope, SyntaxKind::Name)
                                .map(|n| tree.bare_text(n).trim().to_string())
                                .unwrap_or_else(|| "<scope>".into());
                            return Err(SvccError::new(
                                "svcc-front-sv/semantic",
                                format!(
                                    "duplicate 'default clocking' declaration in scope '{scope_name}' (IEEE 1800-2023 §14.12)"
                                ),
                            ));
                        }
                    }
                }
                SyntaxKind::ModuleDecl
                | SyntaxKind::InterfaceDecl
                | SyntaxKind::ProgramDecl
                | SyntaxKind::CheckerDecl => {
                    check_scope(tree, ch)?;
                }
                _ => {}
            }
        }
        Ok(())
    }
    for tree in trees {
        check_scope(tree, tree.root)?;
    }
    Ok(())
}

fn lower_stmt_children(
    tree: &Tree,
    container: NodeId,
    clocking_names: &HashSet<String>,
    enum_widths: &HashMap<String, u32>,
    struct_names: &HashSet<String>,
    struct_widths: &HashMap<String, u32>,
) -> Vec<SchedOp> {
    let mut ops = Vec::new();
    for stmt in tree.children(container) {
        lower_single_stmt(
            tree,
            stmt,
            clocking_names,
            enum_widths,
            struct_names,
            struct_widths,
            &mut ops,
        );
    }
    // Fold `Fork { JoinAny, .. }` immediately followed by `DisableFork` into `cancel_on_exit = true`
    let mut folded: Vec<SchedOp> = Vec::with_capacity(ops.len());
    for op in ops {
        if matches!(op, SchedOp::DisableFork) {
            if let Some(SchedOp::Fork { cancel_on_exit, .. }) = folded.last_mut() {
                *cancel_on_exit = true;
                continue;
            }
        }
        folded.push(op);
    }
    folded
}

fn lower_single_stmt(
    tree: &Tree,
    stmt: NodeId,
    clocking_names: &HashSet<String>,
    enum_widths: &HashMap<String, u32>,
    struct_names: &HashSet<String>,
    struct_widths: &HashMap<String, u32>,
    out: &mut Vec<SchedOp>,
) {
    match tree.kind(stmt) {
        SyntaxKind::SeqBlock | SyntaxKind::Body => {
            for ch in tree.children(stmt) {
                lower_single_stmt(
                    tree,
                    ch,
                    clocking_names,
                    enum_widths,
                    struct_names,
                    struct_widths,
                    out,
                );
            }
        }
        SyntaxKind::DataDecl => {
            if let Some(dt_node) = tree.child(stmt, SyntaxKind::DataType) {
                let dt_txt = tree.text(dt_node);
                let ty = parse_sv_property_type_with_structs(
                    &dt_txt,
                    enum_widths,
                    struct_names,
                    struct_widths,
                );
                for d in tree.children(stmt) {
                    if tree.kind(d) != SyntaxKind::Declarator {
                        continue;
                    }
                    if let Some(nm) = tree.child(d, SyntaxKind::Name) {
                        let vname = tree.bare_text(nm).trim().to_string();
                        let mut local_ty = ty.clone();
                        if let Some(dim) = tree.child(d, SyntaxKind::Dim) {
                            let dim_s = tree.text(dim);
                            local_ty =
                                wrap_sv_aggregate_dim(local_ty, &dim_s, enum_widths, struct_names);
                        }
                        let decl_txt = tree.text(d);
                        let init = decl_txt
                            .split_once('=')
                            .map(|(_, r)| sv_default_to_cpp(r.trim()));
                        out.push(SchedOp::LocalDecl {
                            ty: local_ty,
                            name: vname,
                            init,
                        });
                    }
                }
            }
        }
        SyntaxKind::IfStmt => {
            let kids: Vec<NodeId> = tree
                .children(stmt)
                .filter(|&c| {
                    !matches!(
                        tree.kind(c),
                        SyntaxKind::Attribute | SyntaxKind::StmtLabel
                    )
                })
                .collect();
            if kids.len() >= 2 {
                let cond = tree.text(kids[0]).trim().to_string();
                let mut then_ops = Vec::new();
                lower_single_stmt(
                    tree,
                    kids[1],
                    clocking_names,
                    enum_widths,
                    struct_names,
                    struct_widths,
                    &mut then_ops,
                );
                let mut else_ops = Vec::new();
                if let Some(&else_n) = kids.get(2) {
                    if tree.kind(else_n) == SyntaxKind::ElseClause {
                        for ec in tree.children(else_n) {
                            lower_single_stmt(
                                tree,
                                ec,
                                clocking_names,
                                enum_widths,
                                struct_names,
                                struct_widths,
                                &mut else_ops,
                            );
                        }
                    } else {
                        lower_single_stmt(
                            tree,
                            else_n,
                            clocking_names,
                            enum_widths,
                            struct_names,
                            struct_widths,
                            &mut else_ops,
                        );
                    }
                }
                out.push(SchedOp::If {
                    cond,
                    then_ops,
                    else_ops,
                });
            }
        }
        SyntaxKind::ParBlock => {
            let full = tree.text(stmt);
            let join = if full.trim_end().ends_with("join_any") {
                JoinKind::JoinAny
            } else if full.trim_end().ends_with("join_none") {
                JoinKind::JoinNone
            } else {
                JoinKind::JoinAll
            };
            let mut branches = Vec::new();
            for ch in tree.children(stmt) {
                let mut b_ops = Vec::new();
                lower_single_stmt(
                    tree,
                    ch,
                    clocking_names,
                    enum_widths,
                    struct_names,
                    struct_widths,
                    &mut b_ops,
                );
                if !b_ops.is_empty() {
                    branches.push(b_ops);
                }
            }
            out.push(SchedOp::Fork {
                join,
                branches,
                cancel_on_exit: false,
            });
        }
        SyntaxKind::DisableStmt => {
            let txt = tree.text(stmt);
            if txt.contains("fork") {
                out.push(SchedOp::DisableFork);
            }
        }
        SyntaxKind::WaitStmt => {
            let txt = tree.text(stmt);
            if txt.contains("wait fork") {
                out.push(SchedOp::WaitFork);
            }
        }
        SyntaxKind::TimedStmt => {
            if let Some(tc) = tree.child(stmt, SyntaxKind::TimingControl) {
                lower_timing_control(&tree.text(tc), clocking_names, out);
            }
            for ch in tree.children(stmt) {
                if tree.kind(ch) != SyntaxKind::TimingControl {
                    lower_single_stmt(
                        tree,
                        ch,
                        clocking_names,
                        enum_widths,
                        struct_names,
                        struct_widths,
                        out,
                    );
                }
            }
        }
        SyntaxKind::TimingControl => {
            lower_timing_control(&tree.text(stmt), clocking_names, out);
        }
        SyntaxKind::LoopStmt => {
            let raw = tree.text(stmt);
            let trimmed = raw.trim();
            if let Some(rest) = trimmed.strip_prefix("repeat") {
                if let (Some(lp), Some(rp)) = (rest.find('('), rest.find(')')) {
                    let count_str = rest[lp + 1..rp].trim();
                    let mut body = Vec::new();
                    for ch in tree.children(stmt) {
                        lower_single_stmt(
                            tree,
                            ch,
                            clocking_names,
                            enum_widths,
                            struct_names,
                            struct_widths,
                            &mut body,
                        );
                    }
                    if let Ok(count) = count_str.parse::<u32>() {
                        out.push(SchedOp::Repeat { count, body });
                    } else {
                        out.push(SchedOp::RepeatExpr {
                            count_expr: count_str.to_string(),
                            body,
                        });
                    }
                }
            } else if let Some(rest) = trimmed.strip_prefix("foreach") {
                if let (Some(lp), Some(rp)) = (rest.find('('), rest.find(')')) {
                    let hdr = rest[lp + 1..rp].trim();
                    if let (Some(lb), Some(rb)) = (hdr.find('['), hdr.rfind(']')) {
                        let array = hdr[..lb].trim().to_string();
                        let index_var = hdr[lb + 1..rb].trim().to_string();
                        if !array.is_empty() && !index_var.is_empty() {
                            let mut body = Vec::new();
                            for ch in tree.children(stmt) {
                                lower_single_stmt(
                                    tree,
                                    ch,
                                    clocking_names,
                                    enum_widths,
                                    struct_names,
                                    struct_widths,
                                    &mut body,
                                );
                            }
                            out.push(SchedOp::ForEach {
                                array,
                                index_var,
                                body,
                            });
                        }
                    }
                }
            }
        }
        SyntaxKind::ReturnStmt => {
            let txt = tree
                .text(stmt)
                .trim()
                .trim_end_matches(';')
                .trim()
                .to_string();
            let expr = txt
                .strip_prefix("return")
                .map(|r| r.trim())
                .filter(|r| !r.is_empty())
                .map(sv_default_to_cpp);
            out.push(SchedOp::Return { expr });
        }
        SyntaxKind::ExprStmt => {
            let txt = tree
                .text(stmt)
                .trim()
                .trim_end_matches(';')
                .trim()
                .to_string();
            if txt.is_empty() {
                return;
            }
            if let Some((ph, rest)) = txt.split_once(".raise_objection(") {
                let desc = rest.trim_end_matches(')').trim().to_string();
                out.push(SchedOp::RaiseObjection {
                    phase: ph.trim().to_string(),
                    desc,
                });
            } else if let Some((ph, rest)) = txt.split_once(".drop_objection(") {
                let desc = rest.trim_end_matches(')').trim().to_string();
                out.push(SchedOp::DropObjection {
                    phase: ph.trim().to_string(),
                    desc,
                });
            } else if let Some((ph_part, rest)) = txt.split_once(".set_drain_time(") {
                let phase = ph_part
                    .split('.')
                    .next()
                    .unwrap_or("phase")
                    .trim()
                    .to_string();
                let inner = rest.trim_end_matches(')');
                let time_part = inner.split(',').nth(1).unwrap_or("0").trim();
                let digits: String = time_part
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                let ns = digits.parse::<u64>().unwrap_or(0);
                out.push(SchedOp::SetDrainTimeNs { phase, ns });
            } else if let Some(op) = parse_config_db_stmt(&txt) {
                out.push(op);
            } else if let Some(op) = parse_factory_override_stmt(&txt) {
                out.push(op);
            } else if let Some(inner) = txt
                .strip_prefix("seq_item_port.get_next_item(")
                .and_then(|s| s.strip_suffix(')'))
            {
                out.push(SchedOp::GetNextItem {
                    item_var: inner.trim().to_string(),
                });
            } else if txt.starts_with("seq_item_port.item_done(") {
                out.push(SchedOp::ItemDone);
            } else if let Some((seq_v, rest)) = txt.split_once(".start(") {
                if let Some(seqr) = rest.strip_suffix(')') {
                    out.push(SchedOp::StartSequence {
                        seq_var: seq_v.trim().to_string(),
                        seqr_expr: seqr.trim().to_string(),
                    });
                }
            } else if let Some((sock, rest)) = txt.split_once(".b_transport(") {
                if let Some(inner) = rest.strip_suffix(')') {
                    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
                    if parts.len() >= 2 {
                        let digits: String = parts[1]
                            .chars()
                            .take_while(|c| c.is_ascii_digit())
                            .collect();
                        out.push(SchedOp::Tlm2BTransport {
                            socket: sock.trim().to_string(),
                            payload: parts[0].to_string(),
                            delay_ns: digits.parse::<u64>().unwrap_or(0),
                        });
                    }
                }
            } else if let Some((sock, rest)) = txt.split_once(".nb_transport_fw(") {
                if let Some(inner) = rest.strip_suffix(')') {
                    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
                    if parts.len() >= 3 {
                        let digits: String = parts[2]
                            .chars()
                            .take_while(|c| c.is_ascii_digit())
                            .collect();
                        out.push(SchedOp::Tlm2NbTransportFw {
                            socket: sock.trim().to_string(),
                            payload: parts[0].to_string(),
                            phase: parts[1].to_string(),
                            delay_ns: digits.parse::<u64>().unwrap_or(0),
                        });
                    }
                }
            } else if let Some((sock, rest)) = txt.split_once(".invalidate_direct_mem_ptr(") {
                if let Some(inner) = rest.strip_suffix(')') {
                    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
                    if parts.len() >= 2 {
                        let lo = crv_parser::parse_sv_literal(parts[0])
                            .ok()
                            .map(|v| v.0 as u64)
                            .unwrap_or(0);
                        let hi = crv_parser::parse_sv_literal(parts[1])
                            .ok()
                            .map(|v| v.0 as u64)
                            .unwrap_or(0);
                        out.push(SchedOp::Tlm2InvalidateDmi {
                            socket: sock.trim().to_string(),
                            start_addr: lo,
                            end_addr: hi,
                        });
                    }
                }
            } else if let Some(inner) = txt
                .strip_prefix("start_item(")
                .and_then(|s| s.strip_suffix(')'))
            {
                out.push(SchedOp::StartItem {
                    item_var: inner.trim().to_string(),
                });
            } else if let Some(inner) = txt
                .strip_prefix("finish_item(")
                .and_then(|s| s.strip_suffix(')'))
            {
                out.push(SchedOp::FinishItem {
                    item_var: inner.trim().to_string(),
                });
            } else if txt.contains(".randomize()") {
                let var = txt
                    .split(".randomize()")
                    .next()
                    .unwrap_or("")
                    .rsplit(['(', ' ', '!'])
                    .next()
                    .unwrap_or("req")
                    .trim();
                out.push(SchedOp::RandomizeItem {
                    item_var: var.to_string(),
                });
            } else if let Some((port, rest)) = txt.split_once(".write(") {
                if let Some(arg) = rest.strip_suffix(')') {
                    out.push(SchedOp::AnalysisWrite {
                        port: port.trim().to_string(),
                        expr: arg.trim().to_string(),
                    });
                }
            } else if txt.contains("::type_id::create(") && txt.contains('=') {
                if let Some((lhs, rhs)) = txt.split_once('=') {
                    if let Some((cls_nm, rest)) = rhs.trim().split_once("::type_id::create(") {
                        let inst = rest
                            .trim_end_matches(')')
                            .split(',')
                            .next()
                            .unwrap_or("")
                            .trim()
                            .trim_matches('"')
                            .to_string();
                        out.push(SchedOp::CreateObject {
                            target_var: lhs.trim().to_string(),
                            class_name: cls_nm.trim().to_string(),
                            inst_name: inst,
                        });
                    }
                }
            } else if let Some((lhs, rhs, nonblocking)) = split_top_level_assign(&txt) {
                out.push(SchedOp::Assign {
                    lhs: lhs.trim().to_string(),
                    rhs: rhs.trim().to_string(),
                    nonblocking,
                });
            } else {
                out.push(SchedOp::Call { stmt: txt });
            }
        }
        _ => {}
    }
}

/// Splits an assignment statement on a top-level `<=` or `=` operator outside
/// string literals and parentheses, avoiding false matches inside `$value$plusargs("K=%d", v)`
/// or `$sformatf("a=%0d", x)`.
fn split_top_level_assign(txt: &str) -> Option<(&str, &str, bool)> {
    let bytes = txt.as_bytes();
    let mut in_str = false;
    let mut paren_depth: usize = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b'<' if paren_depth == 0 && i + 1 < bytes.len() && bytes[i + 1] == b'=' => {
                return Some((&txt[..i], &txt[i + 2..], true));
            }
            b'=' if paren_depth == 0 => {
                let prev = if i > 0 { bytes[i - 1] } else { 0 };
                let next = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
                if !matches!(prev, b'=' | b'!' | b'<' | b'>') && next != b'=' {
                    return Some((&txt[..i], &txt[i + 1..], false));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn lower_timing_control(raw: &str, clocking_names: &HashSet<String>, out: &mut Vec<SchedOp>) {
    let t = raw.trim();
    if let Some(delay_s) = t.strip_prefix('#') {
        let digits: String = delay_s.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(ns) = digits.parse::<u64>() {
            out.push(SchedOp::WaitDelayNs { ns });
        }
    } else if let Some(ev_s) = t.strip_prefix("@(").and_then(|s| s.strip_suffix(')')) {
        let ev = ev_s.trim();
        if clocking_names.contains(ev) || ev.ends_with(".cb") || ev == "cb" {
            out.push(SchedOp::SamplePreTimestep {
                clocking_name: ev.to_string(),
            });
        } else {
            let sig = ev
                .trim_start_matches("posedge")
                .trim_start_matches("negedge")
                .trim()
                .to_string();
            out.push(SchedOp::WaitPosEdge { signal: sig });
        }
    }
}

fn map_uvm_role(uvm: UvmKind, base_name: &str) -> UvmRole {
    let b = base_name.split("::").last().unwrap_or(base_name).trim();
    if b == "uvm_reg" {
        return UvmRole::Reg;
    }
    if b == "uvm_reg_block" {
        return UvmRole::RegBlock;
    }
    match uvm {
        UvmKind::SequenceItem => return UvmRole::SequenceItem,
        UvmKind::Sequence => return UvmRole::Sequence,
        UvmKind::Test => return UvmRole::Test,
        UvmKind::Env => return UvmRole::Env,
        UvmKind::Agent => return UvmRole::Agent,
        UvmKind::Driver => return UvmRole::Driver,
        UvmKind::Monitor => return UvmRole::Monitor,
        UvmKind::Sequencer => return UvmRole::Sequencer,
        UvmKind::Scoreboard => return UvmRole::Scoreboard,
        UvmKind::Subscriber => return UvmRole::Subscriber,
        UvmKind::Component => return UvmRole::Component,
        UvmKind::Object => return UvmRole::Object,
        UvmKind::None => {}
    }
    match b {
        "uvm_sequence_item" => UvmRole::SequenceItem,
        "uvm_sequence" | "uvm_sequence_base" => UvmRole::Sequence,
        "uvm_driver" => UvmRole::Driver,
        "uvm_monitor" => UvmRole::Monitor,
        "uvm_sequencer" => UvmRole::Sequencer,
        "uvm_agent" => UvmRole::Agent,
        "uvm_env" => UvmRole::Env,
        "uvm_scoreboard" => UvmRole::Scoreboard,
        "uvm_subscriber" => UvmRole::Subscriber,
        "uvm_test" => UvmRole::Test,
        "uvm_component" => UvmRole::Component,
        "uvm_callback" => UvmRole::Callback,
        "uvm_object" | "uvm_transaction" => UvmRole::Object,
        _ => UvmRole::PlainClass,
    }
}

fn map_phase_kind(name: &str, sv_phase: SvPhaseKind) -> PhaseKind {
    match name {
        "build_phase" => PhaseKind::Build,
        "connect_phase" => PhaseKind::Connect,
        "end_of_elaboration_phase" => PhaseKind::EndOfElaboration,
        "start_of_simulation_phase" => PhaseKind::StartOfSimulation,
        "run_phase" | "main_phase" => PhaseKind::Run,
        "extract_phase" => PhaseKind::Extract,
        "check_phase" => PhaseKind::Check,
        "report_phase" => PhaseKind::Report,
        "final_phase" => PhaseKind::Final,
        "body" => PhaseKind::SequenceBody,
        _ => match sv_phase {
            SvPhaseKind::Task => PhaseKind::Run,
            SvPhaseKind::Function | SvPhaseKind::None => PhaseKind::Custom,
        },
    }
}

pub fn parse_sv_property_type(raw_ty: &str, enum_widths: &HashMap<String, u32>) -> IrType {
    parse_sv_property_type_with_structs(raw_ty, enum_widths, &HashSet::new(), &HashMap::new())
}

fn eval_bits_range_bound(bound: &str, struct_widths: &HashMap<String, u32>) -> Option<i64> {
    let b = bound.trim();
    if let Ok(v) = b.parse::<i64>() {
        return Some(v);
    }
    if let Some(rest) = b.strip_prefix("$bits(") {
        if let Some((ty_part, tail)) = rest.split_once(')') {
            let bare = ty_part.trim().rsplit("::").next().unwrap_or(ty_part.trim());
            let base_w = struct_widths.get(bare).copied()? as i64;
            let tail = tail.trim();
            if tail.is_empty() {
                return Some(base_w);
            }
            if let Some(sub) = tail.strip_prefix('-') {
                return sub.trim().parse::<i64>().ok().map(|k| base_w - k);
            }
            if let Some(add) = tail.strip_prefix('+') {
                return add.trim().parse::<i64>().ok().map(|k| base_w + k);
            }
        }
    }
    None
}

fn parse_sv_property_type_with_structs(
    raw_ty: &str,
    enum_widths: &HashMap<String, u32>,
    struct_names: &HashSet<String>,
    struct_widths: &HashMap<String, u32>,
) -> IrType {
    // `sv-semantic` formats unpacked arrays with a `$` separator before unpacked dimensions
    // (e.g. `int$[]`, `bit[7:0]$[$]`, `int$[string]`). Strip only `$[` suffixes so `$bits(T)`
    // in packed vector ranges is preserved intact.
    let t = raw_ty.split("$[").next().unwrap_or(raw_ty).trim();
    let bare_t = t.rsplit("::").next().unwrap_or(t).trim();
    if let Some(&ew) = enum_widths.get(t).or_else(|| enum_widths.get(bare_t)) {
        return IrType::enum_ty(bare_t, ew);
    }
    if struct_names.contains(t) || struct_names.contains(bare_t) {
        return IrType {
            kind: ScalarKind::StructRef(bare_t.to_string()),
            width: struct_widths.get(bare_t).copied().unwrap_or(0),
            signed: false,
            is_four_state: false,
        };
    }
    if t == "string" {
        return IrType {
            kind: ScalarKind::String,
            width: 0,
            signed: false,
            is_four_state: false,
        };
    }
    if matches!(
        t,
        "real"
            | "shortreal"
            | "wreal"
            | "wreal1driver"
            | "wreal4state"
            | "wrealavg"
            | "wrealsum"
            | "wrealmin"
            | "wrealmax"
    ) {
        return IrType {
            kind: ScalarKind::Real,
            width: 64,
            signed: true,
            is_four_state: false,
        };
    }

    let explicit_unsigned = t.contains("unsigned");
    let explicit_signed = !explicit_unsigned && t.split_whitespace().any(|w| w == "signed");

    let base_word = t
        .split(|c: char| c.is_whitespace() || c == '[')
        .next()
        .unwrap_or("");

    let (default_w, default_signed, four_state) = match base_word {
        "bit" => (1, false, false),
        "logic" | "reg" => (1, false, true),
        "byte" => (8, true, false),
        "shortint" => (16, true, false),
        "int" => (32, true, false),
        "longint" => (64, true, false),
        "integer" => (32, true, true),
        "time" => (64, false, true),
        other if !other.is_empty() => {
            return IrType {
                kind: ScalarKind::ClassRef(other.to_string()),
                width: 64,
                signed: false,
                is_four_state: false,
            };
        }
        _ => (32, false, false),
    };

    let width = if let (Some(lb), Some(rb)) = (t.find('['), t.rfind(']')) {
        let range = &t[lb + 1..rb];
        if let Some((msb_s, lsb_s)) = range.split_once(':') {
            let msb = eval_bits_range_bound(msb_s, struct_widths).unwrap_or((default_w - 1) as i64);
            let lsb = eval_bits_range_bound(lsb_s, struct_widths).unwrap_or(0);
            ((msb - lsb).unsigned_abs() as u32) + 1
        } else {
            default_w
        }
    } else {
        default_w
    };

    let signed = if explicit_unsigned {
        false
    } else if explicit_signed {
        true
    } else {
        default_signed
    };

    if four_state {
        IrType::logicvec(width, signed)
    } else {
        IrType::bitvec(width, signed)
    }
}

fn source_property_is_randc(cst_cls: Option<(&Tree, NodeId)>, prop_name: &str) -> bool {
    let Some((tree, cls_node)) = cst_cls else {
        return false;
    };
    for ch in tree.children(cls_node) {
        let txt = tree.text(ch);
        if txt.contains("randc") && txt.contains(prop_name) {
            return true;
        }
    }
    false
}

fn written_property_type(cst_cls: Option<(&Tree, NodeId)>, prop_name: &str) -> Option<String> {
    let (tree, cls_node) = cst_cls?;
    for ch in tree.children(cls_node) {
        if tree.kind(ch) == SyntaxKind::DataDecl {
            let txt = tree.text(ch);
            if let Some(dt) = tree.child(ch, SyntaxKind::DataType) {
                // Verify one of the declarators matches `prop_name`
                let matches_decl = tree
                    .children(ch)
                    .filter(|&n| tree.kind(n) == SyntaxKind::Declarator)
                    .any(|d| {
                        tree.child(d, SyntaxKind::Name)
                            .is_some_and(|nm| tree.bare_text(nm).trim() == prop_name)
                    });
                if matches_decl || txt.contains(prop_name) {
                    return Some(tree.text(dt).trim().to_string());
                }
            }
        }
    }
    None
}

/// Returns `(base_class_name, optional_parameter_item_type)` from `class X extends Base #(Item);`.
fn extract_cst_extends(tree: &Tree, cls_node: NodeId) -> (Option<String>, Option<String>) {
    let raw = tree.text(cls_node);
    let Some(header) = raw.split(';').next() else {
        return (None, None);
    };
    let Some((_, after)) = header.split_once("extends") else {
        return (None, None);
    };
    let before_impl = after.split("implements").next().unwrap_or(after);
    let base = before_impl
        .trim()
        .split(['#', '(', ' ', '\n', '\t'])
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    let item = if let (Some(lp), Some(rp)) = (before_impl.find("#("), before_impl.rfind(')')) {
        let param = before_impl[lp + 2..rp]
            .split(',')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        (!param.is_empty()).then_some(param)
    } else {
        None
    };
    ((!base.is_empty()).then_some(base), item)
}

fn extract_cst_type_params(tree: &Tree, cls_node: NodeId) -> Vec<(String, Option<String>)> {
    let raw = tree.text(cls_node);
    let Some(header) = raw.split(';').next() else {
        return Vec::new();
    };
    let before_ext = header
        .split("extends")
        .next()
        .unwrap_or(header)
        .split("implements")
        .next()
        .unwrap_or(header);
    let Some(lp) = before_ext.find("#(") else {
        return Vec::new();
    };
    let Some(rp) = before_ext.rfind(')') else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for part in before_ext[lp + 2..rp].split(',') {
        let p = part.trim();
        if let Some(rest) = p.strip_prefix("type ") {
            if let Some((nm, def)) = rest.split_once('=') {
                out.push((nm.trim().to_string(), Some(def.trim().to_string())));
            } else {
                out.push((rest.trim().to_string(), None));
            }
        }
    }
    out
}

fn extract_cst_implements(tree: &Tree, cls_node: NodeId) -> Vec<String> {
    let raw = tree.text(cls_node);
    let Some(header) = raw.split(';').next() else {
        return Vec::new();
    };
    let Some((_, after)) = header.split_once("implements") else {
        return Vec::new();
    };
    after
        .split(',')
        .map(|s| s.split('#').next().unwrap_or(s).trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn property_unpacked_dims(cst_cls: Option<(&Tree, NodeId)>, prop_name: &str) -> Option<String> {
    let (tree, cls_node) = cst_cls?;
    for ch in tree.children(cls_node) {
        if tree.kind(ch) == SyntaxKind::DataDecl {
            for d in tree.children(ch) {
                if tree.kind(d) == SyntaxKind::Declarator {
                    let matches = tree
                        .child(d, SyntaxKind::Name)
                        .is_some_and(|nm| tree.bare_text(nm).trim() == prop_name);
                    if matches {
                        if let Some(dim) = tree.child(d, SyntaxKind::Dim) {
                            return Some(tree.text(dim).trim().to_string());
                        }
                    }
                }
            }
        }
    }
    None
}

fn wrap_sv_aggregate_dim(
    elem_ty: IrType,
    dim_raw: &str,
    enum_widths: &HashMap<String, u32>,
    struct_names: &HashSet<String>,
) -> IrType {
    let inner = dim_raw
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .map(str::trim)
        .unwrap_or("");
    if inner.is_empty() {
        IrType {
            kind: ScalarKind::DynamicArray(Box::new(elem_ty)),
            width: 0,
            signed: false,
            is_four_state: false,
        }
    } else if inner == "$" || inner.starts_with("$:") {
        IrType {
            kind: ScalarKind::Queue(Box::new(elem_ty)),
            width: 0,
            signed: false,
            is_four_state: false,
        }
    } else if let Some((lo_s, hi_s)) = inner.split_once(':') {
        if let (Ok(left), Ok(right)) = (lo_s.trim().parse::<i64>(), hi_s.trim().parse::<i64>()) {
            IrType {
                kind: ScalarKind::FixedArray {
                    elem: Box::new(elem_ty),
                    left,
                    right,
                },
                width: 0,
                signed: false,
                is_four_state: false,
            }
        } else {
            IrType {
                kind: ScalarKind::DynamicArray(Box::new(elem_ty)),
                width: 0,
                signed: false,
                is_four_state: false,
            }
        }
    } else if let Ok(sz) = inner.parse::<i64>() {
        if sz > 0 {
            IrType {
                kind: ScalarKind::FixedArray {
                    elem: Box::new(elem_ty),
                    left: 0,
                    right: sz - 1,
                },
                width: 0,
                signed: false,
                is_four_state: false,
            }
        } else {
            IrType {
                kind: ScalarKind::DynamicArray(Box::new(elem_ty)),
                width: 0,
                signed: false,
                is_four_state: false,
            }
        }
    } else {
        let key_ty = if inner == "*" {
            IrType::bitvec(32, true)
        } else {
            parse_sv_property_type_with_structs(inner, enum_widths, struct_names, &HashMap::new())
        };
        IrType {
            kind: ScalarKind::AssocArray {
                key: Box::new(key_ty),
                val: Box::new(elem_ty),
            },
            width: 0,
            signed: false,
            is_four_state: false,
        }
    }
}

fn parse_config_db_stmt(txt: &str) -> Option<SchedOp> {
    let s = txt
        .strip_prefix("void'(")
        .and_then(|r| r.strip_suffix(')'))
        .unwrap_or(txt)
        .trim();
    let rest = s.strip_prefix("uvm_config_db")?.trim();
    let rest = rest.strip_prefix("#(")?;
    let (ty_raw, after_ty) = rest.split_once(")::")?;
    let cpp_ty = sv_simple_type_to_cpp(ty_raw.trim());
    if let Some(args_s) = after_ty
        .strip_prefix("set(")
        .and_then(|r| r.strip_suffix(')'))
    {
        let parts: Vec<&str> = args_s.split(',').map(str::trim).collect();
        if parts.len() >= 4 {
            return Some(SchedOp::ConfigDbSet {
                value_type: cpp_ty,
                inst_path: parts[1].trim_matches('"').to_string(),
                field: parts[2].trim_matches('"').to_string(),
                value_expr: sv_default_to_cpp(parts[3]),
            });
        }
    } else if let Some(args_s) = after_ty
        .strip_prefix("get(")
        .and_then(|r| r.strip_suffix(')'))
    {
        let parts: Vec<&str> = args_s.split(',').map(str::trim).collect();
        if parts.len() >= 4 {
            return Some(SchedOp::ConfigDbGet {
                value_type: cpp_ty,
                inst_path: parts[1].trim_matches('"').to_string(),
                field: parts[2].trim_matches('"').to_string(),
                target_var: parts[3].to_string(),
            });
        }
    }
    None
}

fn parse_factory_override_stmt(txt: &str) -> Option<SchedOp> {
    if let Some(inner) = txt
        .strip_prefix("set_type_override_by_type(")
        .and_then(|r| r.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() >= 2 {
            let orig = parts[0].split("::").next()?.trim().to_string();
            let ovr = parts[1].split("::").next()?.trim().to_string();
            return Some(SchedOp::FactoryTypeOverride {
                orig_type: orig,
                override_type: ovr,
            });
        }
    }
    if let Some(inner) = txt
        .strip_prefix("set_inst_override_by_type(")
        .and_then(|r| r.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() >= 3 {
            let path = parts[0].trim_matches('"').to_string();
            let orig = parts[1].split("::").next()?.trim().to_string();
            let ovr = parts[2].split("::").next()?.trim().to_string();
            return Some(SchedOp::FactoryInstOverride {
                orig_type: orig,
                override_type: ovr,
                inst_path: path,
            });
        }
    }
    if let Some((orig_part, rest)) = txt.split_once("::type_id::set_type_override(") {
        if let Some(inner) = rest.strip_suffix(')') {
            let ovr = inner.split("::").next()?.trim().to_string();
            return Some(SchedOp::FactoryTypeOverride {
                orig_type: orig_part.trim().to_string(),
                override_type: ovr,
            });
        }
    }
    if let Some((orig_part, rest)) = txt.split_once("::type_id::set_inst_override(") {
        if let Some(inner) = rest.strip_suffix(')') {
            let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
            if parts.len() >= 2 {
                let ovr = parts[0].split("::").next()?.trim().to_string();
                let path = parts[1].trim_matches('"').to_string();
                return Some(SchedOp::FactoryInstOverride {
                    orig_type: orig_part.trim().to_string(),
                    override_type: ovr,
                    inst_path: path,
                });
            }
        }
    }
    None
}

fn extract_class_provenance(
    cst_entry: Option<(&Tree, NodeId)>,
    fallback_file: &str,
    fallback_line: u32,
    fallback_col: u32,
    model_macros: &[svcc_svlang::model::MacroUse],
) -> (String, u32, u32, u32, u32, Vec<MacroCallProvenance>) {
    if let Some((tree, cls_node)) = cst_entry {
        if let Some((first, last)) = tree.token_bounds(cls_node) {
            let ta = &tree.tokens[first as usize];
            let tb = &tree.tokens[last as usize];
            let (s_file, s_line, s_col) = origin_location(tree, ta.origin);
            let end_origin = Origin {
                file: tb.origin.file,
                offset: tb.origin.offset + tb.text.len() as u32,
            };
            let (_, e_line, e_col) = origin_location(tree, end_origin);
            let mut uses = Vec::new();
            if !ta.from_macro && !tb.from_macro && ta.origin.file == tb.origin.file {
                let file_idx = ta.origin.file;
                let start_off = ta.origin.offset;
                let end_off = tb.origin.offset + tb.text.len() as u32;
                for mu in &tree.macro_uses {
                    if mu.origin.file == file_idx
                        && mu.origin.offset >= start_off
                        && mu.origin.offset < end_off
                    {
                        let (mfile, mline, mcol) = origin_location(tree, mu.origin);
                        let (mel, mec) = match mu.call_end_origin {
                            Some(eo) => {
                                let (_, el, ec) = origin_location(tree, eo);
                                (el, ec)
                            }
                            None => (mline, mcol),
                        };
                        uses.push(MacroCallProvenance {
                            name: mu.name.to_string(),
                            file: mfile,
                            line: mline,
                            column: mcol,
                            end_line: mel,
                            end_column: mec,
                            args: mu.args.iter().map(|a| a.text.to_string()).collect(),
                            defined: mu.defined,
                        });
                    }
                }
            }
            return (
                if s_file.is_empty() {
                    fallback_file.to_string()
                } else {
                    s_file
                },
                if s_line > 0 { s_line } else { fallback_line },
                s_col,
                e_line,
                e_col,
                uses,
            );
        }
    }
    let uses = model_macros
        .iter()
        .map(|m| MacroCallProvenance {
            name: m.name.clone(),
            file: fallback_file.to_string(),
            line: m.loc.line,
            column: m.loc.column,
            end_line: m.loc.line,
            end_column: m.loc.column,
            args: Vec::new(),
            defined: true,
        })
        .collect();
    (
        fallback_file.to_string(),
        fallback_line,
        fallback_col,
        fallback_line,
        fallback_col,
        uses,
    )
}

fn apply_uvm_field_macros_from_uses(macro_uses: &[MacroCallProvenance], fields: &mut [FieldDecl]) {
    for mu in macro_uses {
        let Some(suffix) = mu.name.strip_prefix("uvm_field_") else {
            continue;
        };
        let is_enum_macro = suffix == "enum" || suffix.ends_with("_enum");
        let (field_idx, flag_idx) = if is_enum_macro { (1, 2) } else { (0, 1) };
        let Some(fname) = mu
            .args
            .get(field_idx)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let flags = mu.args.get(flag_idx).map(String::as_str).unwrap_or("");
        if let Some(f) = fields.iter_mut().find(|f| f.name == fname) {
            if flags.contains("UVM_NOCOMPARE") {
                f.ops.compare = false;
            }
            if flags.contains("UVM_NOCOPY") {
                f.ops.copy = false;
            }
            if flags.contains("UVM_NOPRINT") {
                f.ops.print = false;
            }
            if flags.contains("UVM_NOPACK") {
                f.ops.pack = false;
            }
            if flags.contains("UVM_NORECORD") {
                f.ops.record = false;
            }
            f.macro_use = Some(mu.clone());
        }
    }
}

fn extract_class_constraints(
    tree: &Tree,
    cls_node: NodeId,
    arena: &mut CrvArena,
    enum_consts: &[(String, u64, u32)],
) -> Result<Vec<ConstraintBlock>, SvccError> {
    let mut blocks = Vec::new();
    for ch in tree.children(cls_node) {
        if tree.kind(ch) != SyntaxKind::ConstraintDecl {
            continue;
        }
        let cname = tree
            .child(ch, SyntaxKind::Name)
            .map(|n| tree.bare_text(n).trim().to_string())
            .unwrap_or_else(|| format!("c_{}", blocks.len()));
        let mut clauses = Vec::new();
        if let Some(cblock) = tree.child(ch, SyntaxKind::ConstraintBlock) {
            collect_constraint_clauses(tree, cblock, arena, enum_consts, &mut clauses)?;
        }
        blocks.push(ConstraintBlock {
            name: cname,
            clauses,
        });
    }
    Ok(blocks)
}

fn collect_constraint_clauses(
    tree: &Tree,
    block_node: NodeId,
    arena: &mut CrvArena,
    enum_consts: &[(String, u64, u32)],
    out: &mut Vec<svcc_ir::ConstraintClause>,
) -> Result<(), SvccError> {
    for item in tree.children(block_node) {
        if tree.kind(item) != SyntaxKind::ConstraintItem {
            continue;
        }
        if let Some(nested) = tree.child(item, SyntaxKind::ConstraintBlock) {
            let item_txt = tree.text(item);
            let trimmed = item_txt.trim();
            if trimmed.starts_with('{') {
                collect_constraint_clauses(tree, nested, arena, enum_consts, out)?;
                continue;
            }
        }
        let raw = tree.text(item);
        let stripped_item = strip_sv_comments(&raw);
        let st_trim = stripped_item.trim();
        // IEEE 1800-2023 §18.5.10 `solve ... before ...` is a distribution hint that never changes
        // the satisfiable solution set; skip non-value ordering hints cleanly.
        if st_trim.starts_with("solve ") {
            continue;
        }
        if let Some(clause) = crv_parser::lower_sv_constraint_item(&raw, arena, enum_consts)? {
            out.push(clause);
        }
    }
    Ok(())
}

fn extract_covergroup_from_cst(tree: &Tree, cg_node: NodeId) -> Option<CovergroupDecl> {
    let name = tree
        .child(cg_node, SyntaxKind::Name)
        .map(|n| tree.bare_text(n).trim().to_string())?;
    let mut coverpoints = Vec::new();
    let mut crosses = Vec::new();

    for ch in tree.children(cg_node) {
        match tree.kind(ch) {
            SyntaxKind::Coverpoint => {
                let raw = tree.text(ch);
                let cp = parse_coverpoint_text(&raw, coverpoints.len());
                coverpoints.push(cp);
            }
            SyntaxKind::Cross => {
                let raw = tree.text(ch);
                if let Some(cr) = parse_cross_text(&raw, crosses.len()) {
                    crosses.push(cr);
                }
            }
            _ => {}
        }
    }

    Some(CovergroupDecl {
        name,
        coverpoints,
        crosses,
    })
}

fn parse_coverpoint_text(raw: &str, idx: usize) -> CoverpointDecl {
    let head = raw
        .split('{')
        .next()
        .unwrap_or(raw)
        .trim()
        .trim_end_matches(';');
    let (cp_name, after_kw) = if let Some((lhs, rhs)) = head.split_once("coverpoint") {
        let lbl = lhs
            .trim()
            .trim_end_matches(':')
            .split_whitespace()
            .last()
            .unwrap_or("");
        let name = if lbl.is_empty() {
            format!("cp_{idx}")
        } else {
            lbl.to_string()
        };
        (name, rhs.trim())
    } else {
        (format!("cp_{idx}"), head)
    };

    let (target_expr, iff_guard) = if let Some((expr_part, iff_part)) = after_kw.split_once("iff") {
        let guard = iff_part
            .trim()
            .trim_start_matches('(')
            .trim_end_matches(')')
            .trim()
            .to_string();
        (expr_part.trim().to_string(), Some(guard))
    } else {
        (after_kw.trim().to_string(), None)
    };

    let mut bins = Vec::new();
    if let (Some(lb), Some(rb)) = (raw.find('{'), raw.rfind('}')) {
        let body = &raw[lb + 1..rb];
        for stmt in body.split(';') {
            let s = stmt.trim();
            if s.is_empty() {
                continue;
            }
            if let Some(bin) = parse_bin_stmt(s) {
                bins.push(bin);
            }
        }
    }

    CoverpointDecl {
        name: cp_name,
        target_expr,
        iff_guard,
        bins,
    }
}

fn parse_bin_stmt(stmt: &str) -> Option<CovBin> {
    let (lhs, rhs) = stmt.split_once('=')?;
    let lhs_words: Vec<&str> = lhs.split_whitespace().collect();
    let kind_kw = *lhs_words.first()?;
    let bname = lhs_words.last()?.trim_end_matches("[]").to_string();
    let set_body = rhs
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .trim();

    if set_body.starts_with('[') && set_body.ends_with(']') {
        let inner = &set_body[1..set_body.len() - 1];
        if let Some((lo_s, hi_s)) = inner.split_once(':') {
            let low = crv_parser::parse_sv_literal(lo_s.trim()).ok()?.0 as u64;
            let high = crv_parser::parse_sv_literal(hi_s.trim()).ok()?.0 as u64;
            let kind = if kind_kw == "ignore_bins" {
                BinKind::IgnoreRange { low, high }
            } else {
                BinKind::Range { low, high }
            };
            return Some(CovBin { name: bname, kind });
        }
    }

    let mut vals = Vec::new();
    for part in set_body.split(',') {
        let p = part.trim().trim_start_matches('[').trim_end_matches(']');
        if let Ok((v, _, _)) = crv_parser::parse_sv_literal(p) {
            vals.push(v as u64);
        }
    }
    if vals.is_empty() {
        return None;
    }
    let kind = if kind_kw == "illegal_bins" {
        BinKind::IllegalValues(vals)
    } else {
        BinKind::Values(vals)
    };
    Some(CovBin { name: bname, kind })
}

fn strip_sv_comments(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if raw[i..].starts_with("//") {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if raw[i..].starts_with("/*") {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push(' ');
        } else {
            let ch = raw[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn parse_cross_text(raw: &str, idx: usize) -> Option<CrossDecl> {
    let cleaned = strip_sv_comments(raw);
    let head = cleaned
        .split('{')
        .next()
        .unwrap_or(&cleaned)
        .trim()
        .trim_end_matches(';');
    let (lhs, rhs) = head.split_once("cross")?;
    let lbl = lhs
        .trim()
        .trim_end_matches(':')
        .split_whitespace()
        .last()
        .unwrap_or("");
    let name = if lbl.is_empty() {
        format!("cross_{idx}")
    } else {
        lbl.to_string()
    };
    let cps: Vec<String> = rhs
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    Some(CrossDecl {
        name,
        coverpoints: cps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowers_enum_dist_fork_clocking_and_sva() {
        let sv = r#"
typedef enum bit [1:0] { AXI_FIXED = 0, AXI_INCR = 1, AXI_WRAP = 2 } burst_e;

interface axi_if(input logic clk, input logic rst_n);
  logic req;
  logic ack;
  clocking cb @(posedge clk);
    default input #1step output #0;
    input ack;
    output req;
  endclocking
  ap_handshake: assert property (@(posedge clk) disable iff (!rst_n) req |-> ##[1:3] ack);
endinterface

class axi_item extends uvm_sequence_item;
  rand burst_e burst;
  randc bit [2:0] id;
  rand bit [7:0] len;
  constraint c_burst {
    burst dist { AXI_FIXED := 10, [AXI_INCR : AXI_WRAP] :/ 90 };
  }
endclass

class axi_driver extends uvm_driver #(axi_item);
  uvm_analysis_port #(axi_item) ap;
  virtual task run_phase(uvm_phase phase);
    fork
      begin
        @(cb);
      end
      begin
        #100ns;
      end
    join_any
    disable fork;
  endtask
endclass
"#;
        let (m, metrics) = SvFrontend::new().lower_str("axi.sv", sv).expect("lower");
        assert_eq!(m.enums.len(), 1);
        assert_eq!(m.clockings.len(), 1);
        assert_eq!(metrics.properties_lowered, 1);
        assert_eq!(m.properties[0].min_delay, 1);
        assert_eq!(m.properties[0].max_delay, 3);

        let item = m.find_class("axi_item").unwrap();
        assert!(
            item.fields
                .iter()
                .find(|f| f.name == "id")
                .unwrap()
                .is_randc
        );

        let drv = m.find_class("axi_driver").unwrap();
        assert_eq!(drv.tlm_ports.len(), 1);
        assert_eq!(drv.methods[0].body_ops.len(), 1);
        match &drv.methods[0].body_ops[0] {
            SchedOp::Fork {
                join,
                branches,
                cancel_on_exit,
            } => {
                assert_eq!(*join, JoinKind::JoinAny);
                assert_eq!(branches.len(), 2);
                assert!(*cancel_on_exit);
            }
            other => panic!("expected Fork, got {other:?}"),
        }
    }

    #[test]
    fn extracts_structured_uvm_field_and_utils_macro_uses() {
        let sv = r#"
// Decoy comment: class pkt_item extends uvm_sequence_item; `uvm_field_int(tag, UVM_ALL_ON) endclass
typedef enum bit [1:0] { MODE_A = 0, MODE_B = 1 } mode_e;

class pkt_item extends uvm_sequence_item;
  rand mode_e     mode;
  rand bit [31:0] addr;
  bit [15:0]      tag;

  `uvm_object_utils_begin(pkt_item)
    `uvm_field_enum(mode_e, mode, UVM_NOCOPY | UVM_NOPRINT)
    `uvm_field_int(
      tag,
      UVM_ALL_ON | UVM_NOCOMPARE // ignore tag in compare
    )
    `uvm_field_int(addr, UVM_ALL_ON)
  `uvm_object_utils_end
endclass
"#;
        let (m, _) = SvFrontend::new()
            .lower_str("pkt_item.sv", sv)
            .expect("lower");
        let cls = m.find_class("pkt_item").expect("pkt_item");

        // Exact class span and structured MacroCallProvenance
        assert_eq!(cls.provenance.file, "pkt_item.sv");
        assert_eq!(cls.provenance.line, 5);
        assert!(cls.provenance.column > 0);
        assert!(cls.provenance.end_line >= 18);

        assert!(cls
            .provenance
            .original_macros
            .iter()
            .any(|n| n == "uvm_object_utils_begin"));
        assert!(cls
            .provenance
            .original_macros
            .iter()
            .any(|n| n == "uvm_field_enum"));

        let utils_begin = cls
            .provenance
            .macro_uses
            .iter()
            .find(|u| u.name == "uvm_object_utils_begin")
            .expect("uvm_object_utils_begin macro_use");
        assert_eq!(utils_begin.args, vec!["pkt_item".to_string()]);
        assert!(!utils_begin.defined);
        assert_eq!(utils_begin.line, 10);

        let mode_f = cls.fields.iter().find(|f| f.name == "mode").unwrap();
        assert!(!mode_f.ops.copy);
        assert!(!mode_f.ops.print);
        assert!(mode_f.ops.compare);
        let mode_mu = mode_f.macro_use.as_ref().expect("mode macro_use");
        assert_eq!(mode_mu.name, "uvm_field_enum");
        assert_eq!(mode_mu.line, 11);
        assert_eq!(mode_mu.args[0], "mode_e");
        assert_eq!(mode_mu.args[1], "mode");

        let tag_f = cls.fields.iter().find(|f| f.name == "tag").unwrap();
        assert!(!tag_f.ops.compare);
        assert!(tag_f.ops.copy);
        let tag_mu = tag_f.macro_use.as_ref().expect("tag macro_use");
        assert_eq!(tag_mu.name, "uvm_field_int");
        assert_eq!(tag_mu.line, 12);
        assert_eq!(tag_mu.end_line, 15);
        assert_eq!(tag_mu.args[0], "tag");
    }
}
