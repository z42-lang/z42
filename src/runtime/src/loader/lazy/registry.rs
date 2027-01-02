//! 注册与加载：把一个 zpkg / 模块的函数、类型、字符串池、impl 对并入 loader 的注册表，
//! 并做跨包继承 fixup（含 `try_fixup_inheritance` 的不动点循环）。解析路径在 `super::resolve`。

use super::*;
use crate::loader::locate::namespace_index::NamespaceLookup;
use crate::loader::package::decode::Registration;
use crate::metadata::statics::CctorRegistry;

/// A package may span namespaces and include free functions. Capture the
/// original definitions, including collisions, before first-wins filtering.
pub(super) fn package_symbols<'a>(
    types: &FxHashMap<String, Arc<TypeDesc>>,
    functions: impl Iterator<Item = &'a str>,
) -> Arc<FxHashSet<String>> {
    Arc::new(types.values().map(|td| td.name.clone())
        .chain(functions.map(str::to_owned)).collect())
}

/// Only packages with initializers need an ownership index. Publish it after
/// both registration loops, when all definitions are visible.
struct PackageInitializers {
    registry: Arc<CctorRegistry>,
    symbols: Arc<FxHashSet<String>>,
    module_descs: Vec<Arc<TypeDesc>>,
}

impl PackageInitializers {
    fn prepare(
        registry: Option<&Arc<CctorRegistry>>,
        types: &FxHashMap<String, Arc<TypeDesc>>,
        functions: &[Function],
    ) -> Option<Self> {
        let registry = registry?;
        let module_descs: Vec<_> = types.values()
            .filter(|td| td.cctor_func().is_some() && crate::metadata::statics::is_module_pseudo_type(&td.name))
            .cloned().collect();
        if module_descs.is_empty() { return None; }
        let symbols = package_symbols(types, functions.iter().map(|f| f.name.as_str()));
        Some(Self { registry: Arc::clone(registry), symbols, module_descs })
    }

    fn register(self) {
        for td in &self.module_descs {
            self.registry.register_type(td);
            self.registry.register_module_init(td, Arc::clone(&self.symbols));
        }
    }
}

/// How a registration reads a name another module already provides.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Redefined {
    /// Another package provides it: keep the first and record the ambiguity for the use site.
    Ambiguous,
    /// The same code loaded again (REPL rounds, the test host): keep the resident one quietly.
    Expected,
}

impl LazyLoader {
    pub(crate) fn register_resolved_dependencies(
        &mut self,
        dependencies: Vec<(String, DecodedProgram, Option<u64>)>,
    ) -> Result<()> {
        for (name, program, _) in dependencies {
            // Another explicit load may have registered it while the resolver ran.
            if !self.loaded_zpkgs.contains(&name) {
                self.register_loaded_program(program)?;
                self.mark_zpkg_loaded_both(&name);
            }
        }
        Ok(())
    }

    /// Load a zpkg file, merge its functions / types / strings, and expand
    /// its own `ZpkgDep` list into `declared_zpkgs` for future transitive
    /// lookups.
    ///
    /// Cycle-safe: inserts into `loaded_zpkgs` **before** loading the
    /// decoded, so a re-entrant call (A depends on B, B depends on A)
    /// returns immediately on the second visit.
    pub(crate) fn load_zpkg_file(&mut self, file_name: &str) -> Result<()> {
        if self.loaded_zpkgs.contains(file_name) {
            return Ok(());
        }
        let file_path = match self.declared_zpkgs.get(file_name) {
            Some(c) => c.file_path.clone(),
            None    => return Ok(()),
        };

        // Decision 4: pre-insert to break cycles before recursive dep expansion
        // (both idempotency keys — see `mark_zpkg_loaded_both`).
        self.mark_zpkg_loaded_both(file_name);

        let path_str = file_path.to_string_lossy().into_owned();
        let mut registration = Registration::from_file(&*self.vfs, &path_str)?;
        if let Some(identity) = crate::loader::package_identity::PackageIdentity::from_program(&registration.program) {
            self.package_identities.insert(file_name.to_owned(), identity);
        }

        let dependencies = std::mem::take(&mut registration.program.dependencies);
        self.merge_symbols(registration, file_name, Redefined::Ambiguous)?;
        self.fixup_and_publish(file_name);

        // Transitively expand `ZpkgDep` list into the declared set. Each dep is
        // resolved across all `search_dirs` (entry-zpkg dir + stdlib libs), so a
        // colocated package dep is found even when it isn't in `libs/`.
        if !self.search_dirs.is_empty() {
            let dirs = self.search_dirs.clone();
            for dep in &dependencies {
                if self.loaded_zpkgs.contains(&dep.file)
                    || self.declared_zpkgs.contains_key(&dep.file)
                {
                    continue;
                }
                match ZpkgCandidate::build_in_dirs(&*self.vfs, &dirs, &dep.file) {
                    Ok(cand) => {
                        self.declared_zpkgs.insert(dep.file.clone(), cand);
                    }
                    // A missing transitive dep here is benign: this is an eager
                    // prefetch of the dep closure, not a hard requirement. If the
                    // dep is genuinely needed, the call into it surfaces a clear
                    // `undefined function` at runtime — the real gate. A preemptive
                    // miss can legitimately happen after a package is merged/renamed
                    // (e.g. z42.io.binary → z42.io, whose types still resolve via the
                    // merged package): the stale dep filename lingers in older zpkgs'
                    // dep lists but nothing loads it. Must stay off stdout/stderr —
                    // it otherwise pollutes golden-comparison test output for every
                    // module that transitively references the merged package.
                    Err(e) => crate::tracing::debug!(
                        "transitive dep zpkg `{}` not prefetched (resolves lazily / merged away): {e}",
                        dep.file
                    ),
                }
            }
        }

        crate::tracing::debug!("lazy-loaded zpkg `{file_name}` from {path_str}");
        Ok(())
    }

    /// Load Z42 code from an arbitrary **path** (not a declared dep)
    /// and merge its functions / types / strings into the live registries. Powers
    /// `__load_module` (`Std.Runtime.ModuleLoader.Load`): components, hooks, analyzers and
    /// the test runner (which then discovers `[Test]` functions by reflection). Registers
    /// through the same `merge_symbols` / `fixup_and_publish` as `load_zpkg_file`; idempotent
    /// per package name (module name for bare bytecode).
    pub fn load_module_from_path(&mut self, path: &str) -> Result<()> {
        let module = Registration::from_file(&*self.vfs, path)?;
        self.register_from_path(path, module)
    }

    pub(in crate::loader) fn register_from_path(&mut self, path: &str, mut module: Registration) -> Result<()> {
        if module.source_path.is_none() {
            module.source_path = self.vfs.local_path(path).map(std::path::Path::to_path_buf);
        }
        // support-colocated-zpkg-deps for mid-run loads: a module loaded by an
        // absolute/foreign path (e.g. z42.scripting's REPL injector loading
        // z42c.pipeline.zbin from the SDK's programs/z42c/) carries a transitive dep
        // closure (z42c.semantics + siblings) that sits NEXT TO it — outside the VM's
        // startup search_dirs (app entry dir + Z42_LIBS). Add the loaded decoded's
        // own directory to search_dirs so those siblings resolve. Appended
        // (lowest priority) + deduped so it never
        // shadows the app dir / Z42_LIBS; harmless when path has no colocated deps.
        if let Some(parent) = std::path::Path::new(path).parent() {
            let dir = if parent.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                parent.to_path_buf()
            };
            let is_dir = dir.to_str()
                .map(|s| self.vfs.is_dir(s))
                .unwrap_or(false);
            if is_dir && !self.search_dirs.iter().any(|d| d == &dir) {
                self.search_dirs.push(dir);
            }
        }
        self.register_loaded_program(module)
    }

    /// In-memory sibling of [`load_module_from_path`]: load a compiled decoded
    /// from raw bytes (packed zpkg or bare zbc, detected by magic) and merge it
    /// into the live registries. Backs the `__load_bytecode_in_memory` builtin
    /// used by `z42.scripting` (REPL): `PackageCompile` produces packed zpkg
    /// bytes in memory, which are loaded here with zero disk I/O so the freshly
    /// compiled `$Eval_N()` becomes reflectively invocable. (add-z42-repl)
    /// unify-static-init-into-cctor（7.4）：此前返回本模块的 `*.__static_init__` 名字，
    /// 供调用方「只跑本轮」（跑全量会清空所有静态字段、毁掉 REPL 跨轮 carry-forward）。
    /// 静态初始化器现已是**每类型的类型初始化器**、按首次使用惰性触发 —— 本轮的
    /// `Vars{N}` 在被读/写时自然初始化，且天然只初始化本轮的类型，不再需要这条通道。
    pub fn load_module_from_bytes(&mut self, raw: &[u8]) -> Result<()> {
        self.register_loaded_program(Registration::from_bytes(raw)?)
    }

    /// Shared registration body for [`load_module_from_path`] /
    /// [`load_module_from_bytes`]: merge functions / types / string pool,
    /// register dep + namespace candidates, force-load the declared closure,
    /// run inheritance fixup.
    pub(in crate::loader) fn register_loaded_program(
        &mut self, input: impl Into<Registration>,
    ) -> Result<()> {
        let registration = input.into();
        let decoded = &registration.program;
        if let (Some(contexts), Some(name)) = (&self.contexts, &decoded.package_name) {
            let registry = contexts.lock();
            if let Some(id) = registry.package_assembly(crate::loader::contexts::ContextId::ROOT, name) {
                let existing = &registry.resident[&id];
                anyhow::ensure!(existing.version == decoded.package_version && existing.digest == decoded.content_id,
                    "Package {name} conflicts with Default assembly {} version {:?}", id.0, existing.version);
                return Ok(());
            }
        }
        // A packed module takes its name from the first namespace, which can
        // be shared by unrelated packages. Match the by-name loader's package
        // key so each package contributes its symbols exactly once.
        let name = decoded.package_name.as_deref().unwrap_or(&decoded.module.name);
        let mod_key = format!("__loaded_path__{name}");

        // Register the loaded module's dependencies as lazy-loader candidates so
        // cross-zpkg calls FROM the test module — including virtual (instance-
        // method) dispatch into a dep like z42.collections — resolve. A bare
        // `--emit-zbc` test unit carries NO `dependencies` list (only a packed
        // zpkg does), so we must ALSO resolve the test's `import_namespaces`
        // (its `using` clauses, e.g. `Std.Collections`) to candidate zpkgs.
        // Mirrors the dedicated test-runner bootstrap's `build_declared_candidates`
        // (which covered both); without the namespace path a test calling
        // `SortedSet.Add` (a dep's instance method) hits "VCall not found".
        self.note_symbol_owners(&decoded.dependencies);   // precise-pkg-refs
        if !self.search_dirs.is_empty() {
            let dirs = &self.search_dirs;
            for dep in &decoded.dependencies {
                if self.loaded_zpkgs.contains(&dep.file)
                    || self.declared_zpkgs.contains_key(&dep.file)
                {
                    continue;
                }
                match ZpkgCandidate::build_in_dirs(&*self.vfs, dirs, &dep.file) {
                    Ok(cand) => {
                        self.declared_zpkgs.insert(dep.file.clone(), cand);
                    }
                    Err(e) => crate::tracing::warn!(
                        "ModuleLoader: cannot read dep zpkg meta `{}`: {e}", dep.file
                    ),
                }
            }
            // A bare ZBC can locate dependencies by namespace. Retain the
            // candidate at the path that actually declared the namespace.
            let mut lookup = NamespaceLookup::new(&*self.vfs, dirs);
            for ns in &decoded.import_namespaces {
                for cand in lookup.matching(ns) {
                    let Some(file) = cand.file_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(str::to_owned)
                    else {
                        continue;
                    };
                    if self.loaded_zpkgs.contains(&file)
                        || self.declared_zpkgs.contains_key(&file)
                    {
                        continue;
                    }
                    self.declared_zpkgs.insert(file, cand.clone());
                }
            }
        }

        // Idempotent: a re-load of the same module is a no-op.
        if self.loaded_zpkgs.contains(&mod_key) {
            return Ok(());
        }
        self.mark_zpkg_loaded(mod_key.clone());

        // Mark this package's canonical zpkg file name as resident. A later-loaded
        // dependent records deps by file name (`<pkg>.zbin`), so without this a
        // cross-round REPL reference (R2 uses `Repl.R1.A`) makes the dep loop above
        // probe disk for `repl_r1.zbin` — which never existed on disk (compiled to
        // bytes in memory) — and emit a spurious "cannot read dep zpkg meta" WARN.
        // Registering it here lets the dep loop short-circuit on `loaded_zpkgs`.
        // (fix-repl-inmemory-dep-warn)
        if let Some(pkg) = &decoded.package_name {
            let file = crate::loader::compiled_name(pkg);
            self.mark_zpkg_loaded(file.clone());
            if let Some(identity) = crate::loader::package_identity::PackageIdentity::from_program(decoded) {
                self.package_identities.entry(file).or_insert(identity);
            }
        }

        self.merge_symbols(registration, &mod_key, Redefined::Expected)?;

        // Eagerly load the test module's full declared-dependency closure
        // (functions + types + vtables). Lazy on-demand resolution suffices for
        // static calls, but virtual (instance-method) dispatch into a dep —
        // `set.Add(x)` on a `Std.Collections.SortedSet` — needs the dep's
        // TypeDesc *and* its method bodies present up front. Force-loading the
        // closure here matches the dedicated test-runner bootstrap's effect
        // (its candidates were resolved before any test ran).
        self.force_load_all_declared();

        self.fixup_and_publish(&mod_key);

        Ok(())
    }

    /// Merge a decoded program into the live registries: impl pairs, string pool, functions
    /// and types together with the ownership set the package-initializer barriers ask.
    /// First-wins on a collision; `redefined` says what the resident entry is. Every load
    /// path registers through here, so none can skip a step.
    fn merge_symbols(
        &mut self,
        registration: Registration,
        source: &str,
        redefined: Redefined,
    ) -> Result<()> {
        // add-crosspkg-impl-reflection: `impl Trait for Type` pairs back GetInterfaces across
        // packages, whichever path loaded the program.
        self.seed_impls(&registration.program.impl_pairs);
        let aot_pkg_name = registration.program.package_name.clone();
        let aot_hash = registration
            .program
            .content_id
            .as_deref()
            .and_then(crate::loader::parse_content_hash_16);
        let aot_source_path = registration.source_path;
        let mut package = crate::loader::contexts::ResidentPackage::from_program(&registration.program);
        let module = registration.program.module;
        if let Some(meta) = module.mmap_meta().cloned() {
            self.mmap_metas.push(meta);
        }
        let (module_data, functions, types) = module.into_registration_parts();
        let offset = match registration.packed {
            Some(pool) => {
                // Type descriptors already own their data. Release the class definitions
                // before growing the VM's string slots and symbol registries.
                drop(module_data);
                self.strings.append_packed(pool)
            }
            None => {
                // Public programs can be edited between decoding and registration.
                let packed = functions.first().and_then(|f| f.lazy_bodies()).map(|b| b.strings());
                self.strings.append_module(module_data, packed)
            }
        }.ok_or_else(|| anyhow::anyhow!("string id space exhausted"))?;

        // Decision 6: first-wins on function / type name collisions.
        //
        // harden-crosspkg-gates: **deliberately still first-wins, not a hard error.**
        // Loading is lazy and per-package, so two packages can collide on a name the program
        // never touches (package A is loaded for `A.X`, package B for `B.Y`, and they happen to
        // share `Ns.W`). The right escalation is a use-site error, which needs resolution to
        // *fail* for an ambiguous name — kept as Deferred
        // `runtime-ambiguous-symbol-use-site-error`. What compile time already covers: any
        // collision both packages were *visible* for is rejected there (E0601 / E0606 / E0456).
        // A warning here usually means a stale copy of a renamed package in a libs dir.
        let initializers = PackageInitializers::prepare(self.cctors.as_ref(), &types, &functions);
        let mut aot_bound_funcs = Vec::new();
        for (local_idx, mut fn_) in functions.into_iter().enumerate() {
            fn_.set_str_base(offset);
            let function = Arc::new(fn_);
            // The table decides first-wins under its name lock. Only a collision
            // needs the resident definition for ambiguity diagnostics.
            if self.register_function(&function) {
                if aot_hash.is_some() {
                    if let Some(fn_id) = function.id.get() {
                        aot_bound_funcs.push((local_idx as u32, fn_id.0, Arc::clone(&function)));
                    }
                }
                if let Some(package) = &mut package {
                    if crate::loader::contexts::is_free_function(&function.name, &types) {
                        package.functions.push(function.name.clone());
                    }
                }
                continue;
            }
            let name = &function.name;
            // complete-generic-instantiation D4-fix：合成实例化产物的**第二次到达不是歧义**——
            // 每个用到 `Std.ValueTuple2<Int32,String>` 的包都会各合成一份它的成员，两份是
            // (定义, 类型实参) 的确定性函数；不区分的话歧义函数**一调用就抛**。
            if is_generic_instantiation(name)
                && self.registered_function(name).is_some_and(|prev| same_function_shape(&prev, &function))
            {
                continue;
            }
            self.note_redefined_function(name, source, redefined);
        }
        if let Some(content_hash) = aot_hash {
            self.aot_packages.push(crate::loader::AotPackageUnit {
                source_path: aot_source_path,
                package_name: aot_pkg_name,
                content_hash,
                bound_funcs: aot_bound_funcs,
            });
        }
        for (name, desc) in types {
            // complete-generic-instantiation D4-fix：同上，类型侧。结构**不**一致时仍按歧义
            // 处理（两个消费方对着不同版本的生产方编出来的布局真会不同），不静默取第一份。
            if let Some(prev) = self.type_registry.get(&name) {
                let generated = is_generic_instantiation(&name)
                    || crate::object::value::is_storage_name(&name);
                if !(generated && same_type_shape(prev, &desc)) {
                    self.note_redefined_type(&name, source, redefined);
                }
                continue;
            }
            if let Some(package) = &mut package { package.types.push(desc.id); }
            self.insert_type(name, desc);   // fix-crosspkg-static-call-cctor：入表即登记 cctor
        }
        if let Some(initializers) = initializers {
            initializers.register();
        }
        if let (Some(contexts), Some(package)) = (&self.contexts, package) {
            contexts.lock().publish_resident(package);
        }
        Ok(())
    }

    fn note_redefined_function(&mut self, name: &str, source: &str, redefined: Redefined) {
        match redefined {
            // runtime-ambiguous-use-site: remember it for the use site; registration stays first-wins.
            Redefined::Ambiguous => {
                self.note_ambiguous_function(name);
                crate::tracing::warn!(
                    "duplicate function `{name}` from `{source}`: already provided by an \
                     earlier-loaded package; keeping the first-loaded one. Which package wins is \
                     decided by load order — remove or rename one of them (a stale copy of a \
                     renamed package in a libs dir is the usual cause)."
                );
            }
            Redefined::Expected => crate::tracing::debug!(
                "function `{name}` from `{source}` already registered; keeping the resident one \
                 (ad-hoc module load — redefinition is expected here)"
            ),
        }
    }

    fn note_redefined_type(&mut self, name: &str, source: &str, redefined: Redefined) {
        match redefined {
            Redefined::Ambiguous => {
                self.note_ambiguous_type(name);   // runtime-ambiguous-use-site：同上
                crate::tracing::warn!(
                    "duplicate type `{name}` from `{source}`: already provided by an \
                     earlier-loaded package; keeping the first-loaded one. Which package wins is \
                     decided by load order — remove or rename one of them (a stale copy of a \
                     renamed package in a libs dir is the usual cause)."
                );
            }
            Redefined::Expected => crate::tracing::debug!(
                "type `{name}` from `{source}` already registered; keeping the resident one \
                 (ad-hoc module load — redefinition is expected here)"
            ),
        }
    }

    /// Inheritance fixup (subclasses whose base lives in an already-loaded package), then
    /// publication. The fixed-point loop converges in at most the base-chain depth, bounded by
    /// the type count; a correct `needs_fixup` makes the cap unreachable. It is
    /// defense-in-depth, so a metadata defect can never hang the loader: bail loudly instead.
    fn fixup_and_publish(&mut self, source: &str) {
        let fixup_cap = self.type_registry.len() + 8;
        let checked = self.inheritance_snapshot_exact.then_some(self.types.as_ref());
        let mut converged = false;
        for round in 0.. {
            let n = crate::metadata::types::try_fixup_inheritance_after_publication(
                &mut self.type_registry, checked,
            );
            if n == 0 {
                converged = true;
                break;
            }
            if round >= fixup_cap {
                crate::tracing::error!(
                    "inheritance fixup did not converge after {fixup_cap} rounds while \
                     loading `{source}` (still fixing {n}/round); likely duplicate \
                     field names or a base-class cycle. Unconverged: {:?}",
                    crate::metadata::types::unconverged_type_names(&self.type_registry)
                );
                break;
            }
        }
        self.publish_types();
        self.inheritance_snapshot_exact = converged;
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// complete-generic-instantiation D4-fix：这个名字是**合成的泛型实例化产物**吗？
///
/// 判据是「名字里有 `<`」，可靠性来自：用户源码写不出带尖括号的类型名 —— 泛型**定义**按
/// 裸名发（`GBox`），arity mangle 走 `Name$N`，而实参仍是型参的伪实例化（`ListEnumerator<T>`）
/// 在编译器侧已被 `_isConcreteTypeArg` 排除。故带尖括号的名字只可能出自实例化合成。
///
/// 成员函数名同判：它们的 owner 前缀就是实例化名
/// （`Std.ValueTuple2<Int32,String>.ValueTuple2$2`）。
pub(super) fn is_generic_instantiation(name: &str) -> bool {
    name.contains('<')
}

/// D4-fix 的兜底断言（类型侧）：两份同名描述符是不是同一件东西。
///
/// 合成产物是 `(定义, 类型实参)` 的确定性函数，正常情况下必然一致。**不一致意味着两个消费方
/// 是对着不同版本的生产方编的** —— 那种情况下静默取第一份会让后来者按错布局读写，所以这里
/// 返回 false，让调用方退回既有的歧义处理（记歧义 + 告警）。
pub(super) fn same_type_shape(a: &TypeDesc, b: &TypeDesc) -> bool {
    if a.base_name != b.base_name
        || a.class_flags != b.class_flags
        || a.fields.len() != b.fields.len()
    {
        return false;
    }
    let layouts = (a.struct_layout_ref(), b.struct_layout_ref());
    if crate::object::value::is_storage_name(&a.name) {
        // The consumer's embedded layout must agree on the branches as well as the offsets.
        return matches!(layouts, (Some(x), Some(y)) if x.union_layout.is_some() && x == y);
    }
    match layouts {
        (None, None) => true,
        (Some(x), Some(y)) => {
            x.size == y.size && x.ref_offsets == y.ref_offsets && x.ref_kinds == y.ref_kinds
        }
        _ => false,
    }
}

/// D4-fix 的兜底断言（函数侧）。比的是**形状指纹**（签名 + 块数 + 指令总数），不是逐指令
/// 相等 —— 后者要在每次重复到达时遍历整个函数体，而这条路径在每个 zpkg 加载时都会走。
/// 指纹不符即退回歧义处理；指纹相符而体不同，需要两个消费方对着不同版本的生产方编出
/// **同签名同块数同指令数**的体，由包身份/版本门（`fix-package-identity-gate`）在上游拦。
pub(super) fn same_function_shape(a: &Function, b: &Function) -> bool {
    if a.param_count != b.param_count || a.ret_type != b.ret_type || a.is_static != b.is_static {
        return false;
    }
    let ab = &a.body().blocks;
    let bb = &b.body().blocks;
    ab.len() == bb.len()
        && ab.iter().map(|x| x.instructions.len()).sum::<usize>()
            == bb.iter().map(|x| x.instructions.len()).sum::<usize>()
}
