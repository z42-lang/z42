//! Package installation and explicit reload invalidate thread lookup caches.
use crate::metadata::statics::StaticFields;
use super::*;
use crate::loader::{eager, package::decode::Registration};
impl RuntimeLoader<'_> {
    /// Detach the VM-wide fallback bindings once alongside worker-local caches.
    /// Callers release both after dropping the namespace write lock.
    fn detach_lookups(&self) -> (
        crate::metadata::ids::type_table::EntryFallbacks,
        Vec<crate::metadata::RetiredLookups>,
    ) {
        (self.metadata.types.detach_entry_fallbacks(), self.hooks.invalidate_lookups(self.cache))
    }

    /// Seed the entry package before registering dependencies, so dependency
    /// registration can find entry definitions and their package ownership.
    pub(crate) fn install_startup_packages(
        &self,
        main_pool_len: usize,
        packages: crate::loader::StartupPackages,
    ) -> anyhow::Result<()> {
        if let Some(entry_aot) = packages.entry_aot {
            let _ = self.state.entry_aot.set(entry_aot);
        }
        if let Some(resolver) = packages.file_resolver {
            self.state.file_resolver
                .set(resolver)
                .map_err(|_| anyhow::anyhow!("package file resolver is already configured"))?;
        }
        if let Some(hint) = packages.search.missing_sdk_hint {
            self.state.missing_sdk_hint
                .set(hint)
                .map_err(|_| anyhow::anyhow!("package search diagnostics are already configured"))?;
        }
        self.install_lazy_loader_with_deps(
            packages.search.dirs,
            main_pool_len,
            packages.declared_candidates,
            packages.initially_loaded,
        );
        if let Some(loader) = self.state.lazy_loader.write().as_mut() {
            loader.entry_identity = packages.entry_identity;
            if let Some(entry) = self.metadata.module.as_deref() {
                loader.seed_types_with_names(
                    &entry.type_registry, entry.functions.iter().map(|f| f.name.as_str()),
                );
                if let Some(mut package) = packages.entry_package {
                    package.types.extend(entry.type_registry.values().map(|td| td.id));
                    package.functions.extend(entry.functions.iter()
                        .filter(|f| crate::loader::contexts::is_free_function(&f.name, &entry.type_registry))
                        .map(|f| f.name.clone()));
                    self.state.context_registry.lock().publish_resident(package);
                }
            }
        }
        let mut paths = packages.program_paths.into_iter();
        for decoded in packages.programs {
            let source_path = paths.next().flatten();
            self.register_eager_program_with_path(decoded, source_path)?;
        }
        self.seed_lazy_loader_impls(&packages.impl_pairs);
        self.seed_lazy_loader_symbol_owners(&packages.entry_dependencies);
        Ok(())
    }

    // ── Lazy loader (delegates to LazyLoader struct) ─────────────────────

    /// Install with no declared dependencies — for tests / single-file
    /// scripts without stdlib references.
    pub fn install_lazy_loader(&self, libs_dir: Option<PathBuf>, main_pool_len: usize) {
        self.install_lazy_loader_with_deps(
            libs_dir.into_iter().collect(), main_pool_len, Vec::new(), Vec::new());
    }

    /// Install with declared deps (see `LazyLoader::new` for parameter docs).
    /// `search_dirs` are consulted in order to resolve transitive dep zpkgs by
    /// file name (typically `[entry-zpkg dir, stdlib libs dir]`).
    pub fn install_lazy_loader_with_deps(
        &self,
        search_dirs: Vec<PathBuf>,
        main_pool_len: usize,
        declared: Vec<(String, ZpkgCandidate)>,
        initially_loaded: Vec<String>,
    ) {
        let mut loader = LazyLoader::new(
            search_dirs, main_pool_len, declared, initially_loaded,
        );
        // fix-crosspkg-static-call-cctor：加载器在类型入表时登记 cctor，须持有同一份 registry。
        loader.set_cctor_registry(Arc::clone(&self.metadata.cctors));
        loader.contexts = Some(Arc::clone(&self.state.context_registry));
        // 惰性包的函数登记在 VmCore 的 FuncTable 里（分配 FnId；它也是加载器的函数名表）。
        loader.set_func_table(Arc::clone(&self.metadata.funcs));
        // 惰性包的类型描述符发布到 VmCore 的 TypeTable（TypeId → 描述符）。
        loader.set_type_table(Arc::clone(&self.metadata.types));
        // 惰性包的字符串池追加到 VmCore 的 StrTable（ConstStr 操作数即其中的 id，永不复用）。
        loader.set_str_table(Arc::clone(&self.metadata.strings));
        // 惰性加载按需读包，走本 VM 的文件系统。
        loader.set_vfs(Arc::clone(&self.state.vfs));
        let mut state = self.state.lazy_loader.write();
        // 再次安装（只有测试会）= 新的名字空间：旧加载器登记的名字不再可见，与两张表合并前一致。
        // 旧槽位与 id 保留（id 永不复用），已缓存的 id 仍指向旧函数。
        self.metadata.funcs.reset_lazy_names();
        self.metadata.types.reset_lazy_names();
        self.state.context_registry.lock().reset_resident();
        *state = Some(loader);
        let retired = self.detach_lookups();
        drop(state);
        // cache-ctorless-objnew: a loader swap can make an absent ctor present.
        crate::metadata::dispatch::note_fn_registration();
        drop(retired);
    }

    /// M1 no-eager-merge track: register an already-decoded dependency
    /// decoded through the lazy loader (the per-package machinery the lazy
    /// path uses for on-demand loads). Requires the loader to be installed.
    pub fn register_eager_program(&self, decoded: crate::loader::DecodedProgram) -> anyhow::Result<()> {
        self.register_eager_program_with_path(decoded, None)
    }

    pub(crate) fn register_eager_program_with_path(
        &self,
        decoded: crate::loader::DecodedProgram,
        source_path: Option<PathBuf>,
    ) -> anyhow::Result<()> {
        let mut state = self.state.lazy_loader.write();
        let loader = state
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("no-eager-merge registration before the lazy loader is installed"))?;
        loader.register_decoded_program_with_path(decoded, source_path)
    }

    pub(crate) fn aot_entry_package(&self) -> Option<&crate::loader::AotEntryPackage> {
        self.state.entry_aot.get()
    }

    pub(crate) fn drain_aot_packages(&self) -> Vec<crate::loader::AotPackageUnit> {
        let mut state = self.state.lazy_loader.write();
        state.as_mut().map_or_else(Vec::new, LazyLoader::drain_aot_packages)
    }

    /// Copy this VM's current package search order under the loader's read lock.
    pub(crate) fn search_dirs_snapshot(&self) -> Vec<PathBuf> {
        self.state
            .lazy_loader
            .read()
            .as_ref()
            .map_or_else(Vec::new, |loader| loader.search_dirs().to_vec())
    }

    pub(crate) fn program_content_identity(&self) -> Option<String> {
        self.state.lazy_loader.read().as_ref()?.program_content_identity()
    }

    /// Clear the lazy loader (used in tests).
    pub fn uninstall_lazy_loader(&self) {
        let mut state = self.state.lazy_loader.write();
        self.metadata.funcs.reset_lazy_names();
        self.metadata.types.reset_lazy_names();
        self.state.context_registry.lock().reset_resident();
        *state = None;
        let retired = self.detach_lookups();
        drop(state);
        crate::metadata::dispatch::note_fn_registration();
        drop(retired);
    }

    /// fix-cross-pkg-subclass-fields : seed the lazy loader's
    /// `type_registry` with TypeDescs from eagerly-loaded modules (e.g. the
    /// merged main module). Used by both the z42vm CLI and the in-process
    /// test runner immediately after `install_lazy_loader_with_deps` so the
    /// fixup pass can find eagerly-loaded base classes when lazy-loading a
    /// subclass.
    /// `func_names`：同包函数 FQN —— 包初始化失败后的归属判定要它（主包的自由函数既不在
    /// `types` 里也不是类型成员）。见 `LazyLoader::seed_types_for_lookup`。
    pub fn seed_lazy_loader_types(
        &self,
        types: &FxHashMap<String, Arc<TypeDesc>>,
        func_names: &[String],
    ) {
        let mut state = self.state.lazy_loader.write();
        if let Some(loader) = state.as_mut() {
            loader.seed_types_for_lookup(types, func_names);
        }
    }

    /// add-crosspkg-impl-reflection: seed `(target_fq, trait_fq)` impl pairs
    /// from an eagerly-loaded decoded (main zpkg / eagerly-loaded deps) into
    /// the lazy loader's impls registry. Companion of `seed_lazy_loader_types`.
    pub fn seed_lazy_loader_impls(&self, pairs: &[(String, String)]) {
        let mut state = self.state.lazy_loader.write();
        if let Some(loader) = state.as_mut() {
            loader.seed_impls(pairs);
        }
    }

    /// precise-pkg-refs: seed the loader's "which package defines this name" table from the
    /// eagerly merged programs' DEPS symbol lists. Companion of `seed_lazy_loader_impls`.
    pub fn seed_lazy_loader_symbol_owners(&self, deps: &[crate::zpkg::format::ZpkgDep]) {
        if deps.is_empty() { return; }
        let mut state = self.state.lazy_loader.write();
        if let Some(loader) = state.as_mut() {
            loader.note_symbol_owners(deps);
        }
    }

    /// precise-pkg-refs: the unique referenced full name for a simple type name, if any
    /// (reflection's dotless lookups — see `make_type_from_name`).
    pub fn referenced_full_name(&self, short: &str) -> Option<String> {
        self.state.lazy_loader.read().as_ref().and_then(|l| l.full_name_for_short(short))
    }

    /// Load a compiled decoded at `path` into the live registries.
    /// Errors if the VM has no lazy loader.
    pub fn load_module_into_vm(&self, path: &str) -> anyhow::Result<()> {
        self.reload_module("LoadModule", Some(path), Registration::from_file(&*self.state.vfs, path)).map(|_| ())
    }

    /// Load packed zpkg or bare zbc bytes into the live registries for the REPL
    /// and other in-memory callers. Existing static values remain available.
    pub fn load_module_bytes_into_vm(&self, raw: &[u8]) -> anyhow::Result<()> {
        self.reload_module("LoadBytecodeInMemory", None, Registration::from_bytes(raw)).map(|_| ())
    }

    pub(super) fn reload_module(
        &self,
        operation: &str,
        path: Option<&str>,
        decoded: anyhow::Result<Registration>,
    ) -> anyhow::Result<Option<String>> {
        // Decode errors must pass through namespace invalidation as well.
        let prepared = decoded.and_then(|module| {
            let Some(resolver) = self.state.file_resolver.get() else { return Ok((module, None)); };
            let mut loaded_names = {
                let state = self.state.lazy_loader.read();
                let loader = state.as_ref().ok_or_else(|| {
                    anyhow::anyhow!("{operation}: no lazy loader installed (cannot register loaded module)")
                })?;
                loader.loaded_zpkgs.iter().cloned().collect()
            };
            // Host callbacks can re-enter the runtime. Resolve without its registry lock.
            let dependencies = eager::load_resolved_dependencies(
                &**resolver, &module.program, None, &mut loaded_names,
            )?;
            Ok((module, Some(dependencies)))
        });

        // Resolution may run host callbacks. Only take the namespace lock afterwards.
        StaticFields::new(&self.metadata.statics, &self.metadata.cctors).forget_owners();
        let mut state = self.state.lazy_loader.write();
        let retired = self.detach_lookups();
        let result = prepared.and_then(|(module, dependencies)| {
            let loader = state.as_mut().ok_or_else(|| {
                anyhow::anyhow!("{operation}: no lazy loader installed (cannot register loaded module)")
            })?;
            let name = module.program.package_name.clone();
            match dependencies {
                Some(dependencies) => loader.register_loaded_program(module)
                    .and_then(|()| loader.register_resolved_dependencies(dependencies)),
                None => match path {
                    Some(path) => loader.register_from_path(path, module),
                    None => loader.register_loaded_program(module),
                },
            }?;
            Ok(name)
        });
        drop(state);
        drop(retired);
        // Pending type-owner loads can take the loader lock again.
        self.drain_pending_type_loads();
        result
    }
}
