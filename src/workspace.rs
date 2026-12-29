//! A Cargo workspace whose analysis can be brought up to date with the disk.
//!
//! Staleness rule: [`Workspace::refresh`] gathers every input from scratch,
//! exactly as the first load does. It asks Cargo again, reads every source file
//! again, and starts a new proc-macro server. Only rust-analyzer's results
//! derived from those inputs are reused, and only while the inputs are equal.

use crate::{
    ExpandemError,
    Options,
};
use crossbeam_channel::unbounded;
use log::trace;
use ra_ap_hir::ChangeWithProcMacros;
use ra_ap_hir_expand::proc_macro::{
    ProcMacroExpander,
    ProcMacroExpansionError,
    ProcMacroLoadResult,
};
use ra_ap_hir_expand::tt::TopSubtree;
use ra_ap_ide::RootDatabase;
use ra_ap_ide_db::base_db::{
    CrateBuilderId,
    CrateGraphBuilder,
    Env,
    ProcMacroLoadingError,
    SourceDatabase,
    SourceRoot,
    SourceRootId,
};
use ra_ap_ide_db::span::Span;
use ra_ap_ide_db::{
    FxHashMap,
    FxHashSet,
};
use ra_ap_load_cargo::{
    ProjectFolders,
    load_proc_macro,
};
use ra_ap_proc_macro_api::client::ProcMacroClient;
use ra_ap_project_model::{
    CargoConfig,
    CargoFeatures,
    ProjectManifest,
    ProjectWorkspace,
    ProjectWorkspaceKind,
    RustLibSource,
};
use ra_ap_vfs::file_set::FileSetConfig;
use ra_ap_vfs::loader::{
    Config,
    Handle,
    LoadingProgress,
    Message,
};
use ra_ap_vfs::{
    AbsPath,
    AbsPathBuf,
    Change,
    FileContents,
    FileExcluded,
    Vfs,
    VfsPath,
};
use ra_ap_vfs_notify::NotifyHandle;
use std::any::Any;
use std::fs;
use std::sync::Arc;

pub(crate) struct Workspace {
    pub(crate) db: RootDatabase,
    pub(crate) vfs: Vfs,

    /// Number of source roots set in `db`.
    source_roots: usize,

    /// Number of times the workspace was read from the disk.
    generation: u64,
}

impl Workspace {
    pub(crate) fn new() -> Self {
        let lru_cap = std::env::var("RA_LRU_CAP")
            .ok()
            .and_then(|it| it.parse().ok());
        let mut db = RootDatabase::new(lru_cap);
        db.enable_proc_attr_macros();
        return Workspace {
            db,
            vfs: Vfs::default(),
            source_roots: 0,
            generation: 0,
        };
    }

    /// Makes the analysis reflect the current state of the workspace owning the
    /// first of `sources`. Only those `sources` can be expanded afterwards. An
    /// error leaves the previous state intact.
    pub(crate) fn refresh(
        &mut self,
        sources: &[AbsPathBuf],
        options: &Options,
    ) -> Result<(), ExpandemError> {
        let project = load_project(&sources[0], options)?;
        let server = proc_macro_server(&project, options)?;

        // Nothing below may fail: a change taken from `vfs` but not applied to
        // `db` would be lost.
        self.generation += 1;
        let folders =
            ProjectFolders::new(std::slice::from_ref(&project), &[], None);
        let (sender, receiver) = unbounded();
        let mut loader = NotifyHandle::spawn(sender);
        loader.set_config(Config {
            version: 0,
            load: folders.load,
            watch: Vec::new(),
        });

        let vfs = &mut self.vfs;
        let mut present = FxHashSet::default();
        let mut read = |path: VfsPath, contents: Option<Vec<u8>>| {
            vfs.set_file_contents(path.clone(), contents);
            let (file_id, excluded) = vfs.file_id(&path)?;
            present.insert(file_id);
            return (excluded == FileExcluded::No).then_some(file_id);
        };

        let (mut crate_graph, proc_macro_paths) = project.to_crate_graph(
            &mut |path| read(path.to_path_buf().into(), loader.load_sync(path)),
            &Default::default(),
        );
        for message in receiver {
            match message {
                Message::Progress {
                    n_done: LoadingProgress::Finished,
                    ..
                } => break,
                Message::Progress { .. } => {}
                Message::Loaded { files } | Message::Changed { files } => {
                    for (path, contents) in files {
                        read(path.into(), contents);
                    }
                }
            }
        }

        let deleted = vfs
            .iter()
            .filter(|(file_id, _)| !present.contains(file_id))
            .map(|(_, path)| path.clone())
            .collect::<Vec<_>>();
        for path in deleted {
            vfs.set_file_contents(path, None);
        }

        let kept = keep_relevant_crates(
            &mut crate_graph,
            sources,
            &folders.source_root_config.fsc,
            vfs,
        );
        let proc_macros = proc_macro_paths
            .into_iter()
            .filter_map(|(krate, path)| {
                let krate = kept[krate.into_raw().into_u32() as usize]?;
                let loaded = path.and_then(|(_, path)| {
                    let server = server.as_ref().map_err(Clone::clone)?;
                    return load_proc_macro(server, &path, &[]);
                });
                Some((krate, uncached(loaded, self.generation)))
            })
            .collect();

        let mut change = ChangeWithProcMacros::default();
        let changes = vfs.take_changes();
        trace!("{} of {} files changed", changes.len(), present.len());
        for (file_id, file) in changes {
            let text = match file.change {
                Change::Create(FileContents::Text { text, .. }, _)
                | Change::Modify(FileContents::Text { text, .. }, _) => {
                    Some(text)
                }
                Change::Create(FileContents::Binary(_), _)
                | Change::Modify(FileContents::Binary(_), _)
                | Change::Delete => None,
            };
            change.change_file(file_id, text);
        }

        // Setting equal source roots would invalidate results derived from them.
        let source_roots = folders.source_root_config.partition(vfs);
        if !self.has_source_roots(&source_roots) {
            self.source_roots = source_roots.len();
            change.set_roots(source_roots);
        }
        change.set_crate_graph(crate_graph);
        change.set_proc_macros(proc_macros);
        self.db.apply_change(change);
        return Ok(());
    }

    fn has_source_roots(
        &self,
        roots: &[SourceRoot],
    ) -> bool {
        return self.source_roots == roots.len()
            && (0..).zip(roots).all(|(id, root)| {
                let current = self.db.source_root(SourceRootId(id));
                *current.source_root(&self.db) == *root
            });
    }
}

/// Removes every crate that no crate next to one of `sources` depends on, and
/// returns the new ids by old id.
///
/// To resolve a macro, rust-analyzer analyses all crates of the package that
/// defines it. Among them are its tests, which may use the macro a lot.
fn keep_relevant_crates(
    crate_graph: &mut CrateGraphBuilder,
    sources: &[AbsPathBuf],
    source_roots: &FileSetConfig,
    vfs: &Vfs,
) -> Vec<Option<CrateBuilderId>> {
    let relevant = sources
        .iter()
        .map(|it| source_roots.classify_path(&it.clone().into()))
        .collect::<FxHashSet<_>>();
    let keep = crate_graph
        .iter()
        .filter(|&krate| {
            let root = vfs.file_path(crate_graph[krate].basic.root_file_id);
            relevant.contains(&source_roots.classify_path(root))
        })
        .flat_map(|krate| crate_graph.transitive_deps(krate))
        .collect::<FxHashSet<_>>();
    return crate_graph
        .remove_crates_except(&keep.into_iter().collect::<Vec<_>>());
}

fn load_project(
    source: &AbsPath,
    options: &Options,
) -> Result<ProjectWorkspace, ExpandemError> {
    trace!("reading workspace: {source}");
    // `test` is a `cfg`; a feature of that name has to be `PACKAGE/test`.
    let (test, features) = options
        .features
        .iter()
        .cloned()
        .partition::<Vec<_>, _>(|it| it == "test");
    let config = CargoConfig {
        sysroot: Some(RustLibSource::Discover),
        all_targets: true,
        set_test: !test.is_empty(),
        // Without these, build scripts and procedural macros would be built
        // without the features of packages outside of the workspace.
        extra_args: features
            .iter()
            .flat_map(|it| ["--features".to_owned(), it.clone()])
            .collect(),
        features: CargoFeatures::Selected {
            features,
            no_default_features: false,
        },
        ..Default::default()
    };
    let manifest = ProjectManifest::discover_single(source)
        .map_err(|it| ExpandemError::Other(it.into_boxed_dyn_error()))?;
    let mut project = ProjectWorkspace::load(manifest, &config, &|_| {})
        .map_err(|it| ExpandemError::Other(it.into_boxed_dyn_error()))?;
    // The fallback of rust-analyzer has neither features nor dependencies.
    if test.len() < options.features.len()
        && let ProjectWorkspaceKind::Cargo {
            error: Some(err), ..
        } = &project.kind
    {
        return Err(ExpandemError::of_string(err.to_string()));
    }
    if !options.skip_build_scripts {
        let build_scripts = project
            .run_build_scripts(&config, &|_| {})
            .map_err(|it| ExpandemError::Other(it.into_boxed_dyn_error()))?;
        if let Some(err) = build_scripts.error() {
            trace!("errors while running build scripts: {err}");
        }
        project.set_build_scripts(build_scripts);
    }
    return Ok(project);
}

/// The outer error is a wrong `--proc-macro-srv`; the inner one disables
/// procedural macros only.
fn proc_macro_server(
    project: &ProjectWorkspace,
    options: &Options,
) -> Result<Result<ProcMacroClient, ProcMacroLoadingError>, ExpandemError> {
    if options.skip_proc_macros {
        return Ok(Err(ProcMacroLoadingError::Disabled));
    }
    let failed =
        |it: String| ProcMacroLoadingError::ProcMacroSrvError(it.into());
    let path = match options.proc_macro_srv.as_deref() {
        Some(path) => AbsPathBuf::assert_utf8(
            fs::canonicalize(path).map_err(ExpandemError::wrap)?,
        ),
        None => match project.find_sysroot_proc_macro_srv() {
            Some(Ok(path)) => path,
            Some(Err(err)) => return Ok(Err(failed(err.to_string()))),
            None => {
                return Ok(Err(failed(
                    "workspace is missing a sysroot".into(),
                )));
            }
        },
    };
    return Ok(ProcMacroClient::spawn(
        &path,
        &FxHashMap::<String, Option<String>>::default(),
        project.toolchain.as_ref(),
        1,
    )
    .map_err(|it| failed(it.to_string())));
}

/// Procedural macros may read files, the clock or the network without telling
/// anyone, so an expansion is never reused across refreshes. rust-analyzer
/// considers a macro unchanged while its dylib is; [`Uncached`] does not.
fn uncached(
    loaded: ProcMacroLoadResult,
    generation: u64,
) -> ProcMacroLoadResult {
    return loaded.map(|mut macros| {
        for it in &mut macros {
            it.expander = Arc::new(Uncached {
                expander: it.expander.clone(),
                generation,
            });
        }
        macros
    });
}

#[derive(Debug)]
struct Uncached {
    expander: Arc<dyn ProcMacroExpander>,
    generation: u64,
}

impl ProcMacroExpander for Uncached {
    fn expand(
        &self,
        db: &dyn SourceDatabase,
        subtree: &TopSubtree,
        attrs: Option<&TopSubtree>,
        env: &Env,
        def_site: Span,
        call_site: Span,
        mixed_site: Span,
        current_dir: String,
    ) -> Result<TopSubtree, ProcMacroExpansionError> {
        return self.expander.expand(
            db,
            subtree,
            attrs,
            env,
            def_site,
            call_site,
            mixed_site,
            current_dir,
        );
    }

    fn eq_dyn(
        &self,
        other: &dyn ProcMacroExpander,
    ) -> bool {
        return (other as &dyn Any)
            .downcast_ref::<Self>()
            .is_some_and(|it| {
                self.generation == it.generation
                    && *self.expander == *it.expander
            });
    }
}
