//! Package installation and explicit reload invalidate thread lookup caches.
use crate::metadata::statics::StaticFields;
use super::*;
use crate::loader::{eager, package, DecodedProgram};
impl RuntimeLoader<'_> {
    /// Seed the entry package before registering dependencies, so dependency
    /// registration can find entry definitions and their package ownership.
    pub(crate) fn install_startup_packages(
        &self,
        main_pool_len: usize,
        packages: crate::loader::StartupPackages,
    ) -> anyhow::Result<()> {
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
        }
        if let Some(entry) = self.metadata.module.as_deref() {
            let func_names: Vec<_> = entry.functions.iter().map(|f| f.name.clone()).collect();
            self.seed_lazy_loader_types(&entry.type_registry, &func_names);
        }
        for decoded in packages.programs {
            self.register_eager_program(decoded)?;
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
        let mut loader = LazyLoader::with_fusion_inputs(
            search_dirs, main_pool_len, declared, initially_loaded, self.state.fusion_inputs,
        );
        // fix-crosspkg-static-call-cctor：加载器在类型入表时登记 cctor，须持有同一份 registry。
        loader.set_cctor_registry(Arc::clone(&self.metadata.cctors));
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
        *state = Some(loader);
        let retired = self.hooks.invalidate_lookups(self.cache);
        drop(state);
        // cache-ctorless-objnew: a loader swap can make an absent ctor present.
        crate::metadata::dispatch::note_fn_registration();
        drop(retired);
    }

    /// M1 no-eager-merge track: register an already-decoded dependency
    /// decoded through the lazy loader (the per-package machinery the lazy
    /// path uses for on-demand loads). Requires the loader to be installed.
    pub fn register_eager_program(&self, decoded: crate::loader::DecodedProgram) -> anyhow::Result<()> {
        let mut state = self.state.lazy_loader.write();
        let loader = state
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("no-eager-merge registration before the lazy loader is installed"))?;
        loader.register_decoded_program(decoded)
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
        *state = None;
        let retired = self.hooks.invalidate_lookups(self.cache);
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
        self.reload_module(
            "LoadModule",
            |loader| loader.load_module_from_path(path),
            || package::decode_program_file_with_fusion(&*self.state.vfs, path, self.state.fusion_inputs),
        )
    }

    /// Load packed zpkg or bare zbc bytes into the live registries for the REPL
    /// and other in-memory callers. Existing static values remain available.
    pub fn load_module_bytes_into_vm(&self, raw: &[u8]) -> anyhow::Result<()> {
        self.reload_module(
            "LoadBytecodeInMemory",
            |loader| loader.load_module_from_bytes(raw),
            || package::decode_program_bytes_with_fusion(raw, self.state.fusion_inputs),
        )
    }

    fn reload_module(
        &self,
        operation: &str,
        load: impl FnOnce(&mut LazyLoader) -> anyhow::Result<()>,
        decode: impl FnOnce() -> anyhow::Result<DecodedProgram>,
    ) -> anyhow::Result<()> {
        let prepared = self.state.file_resolver.get().map(|resolver| {
            let mut loaded_names = {
                let state = self.state.lazy_loader.read();
                let loader = state.as_ref().ok_or_else(|| {
                    anyhow::anyhow!("{operation}: no lazy loader installed (cannot register loaded module)")
                })?;
                loader.loaded_zpkgs.iter().cloned().collect()
            };
            let module = decode()?;
            // Host callbacks can re-enter the runtime. Resolve without its registry lock.
            let dependencies = eager::load_resolved_dependencies(
                &**resolver, &module, None, &mut loaded_names, self.state.fusion_inputs,
            )?;
            Ok::<_, anyhow::Error>((module, dependencies))
        }).transpose();

        // Resolution may run host callbacks. Only take the namespace lock afterwards.
        StaticFields::new(&self.metadata.statics, &self.metadata.cctors).forget_owners();
        let mut state = self.state.lazy_loader.write();
        let retired = self.hooks.invalidate_lookups(self.cache);
        let result = prepared.and_then(|prepared| {
            let loader = state.as_mut().ok_or_else(|| {
                anyhow::anyhow!("{operation}: no lazy loader installed (cannot register loaded module)")
            })?;
            match prepared {
                Some((module, dependencies)) => loader.register_decoded_program(module)
                    .and_then(|()| loader.register_resolved_dependencies(dependencies)),
                None => load(loader),
            }
        });
        drop(state);
        drop(retired);
        // Pending type-owner loads can take the loader lock again.
        self.drain_pending_type_loads();
        result
    }
}
