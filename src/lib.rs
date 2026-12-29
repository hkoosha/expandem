#![allow(clippy::needless_return)]

pub use failure::ExpandemError;
pub use internal::Expansion;

#[cfg(unix)]
mod daemon;
mod format;
mod glob;
mod prettify;
#[cfg(test)]
mod tests;
mod workspace;

/// What the command line asks for.
#[derive(Debug)]
pub enum Action {
    /// Expand sources, see [`expand`].
    Expand(Options),

    /// Stop every running daemon, see [`stop_daemons`].
    StopDaemons,

    /// Become the daemon listening on a socket, see [`serve_daemon`].
    ServeDaemon(std::path::PathBuf),

    /// Print this completion script.
    Autocomplete(String),
}

/// A source file, and where its result goes.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct Source {
    pub path: std::path::PathBuf,

    /// The file to write; stdout if there is none.
    pub destination: Option<std::path::PathBuf>,
}

// The documentation of the fields is also the help of the command line, and
// `display_order` is their order there. The gaps are for the related options in
// `args::Cli`.
#[derive(Debug, Clone, clap::Args, serde::Serialize, serde::Deserialize)]
pub struct Options {
    /// Files to transform. Those sharing a Cargo workspace share one analysis
    /// of it.
    #[arg(skip)]
    pub sources: Vec<Source>,

    /// Path to rust-analyzer's proc-macro server.
    #[arg(long, value_name = "PATH", display_order = 50)]
    pub proc_macro_srv: Option<std::path::PathBuf>,

    /// Paths of macros to include or exclude. An empty set selects every macro.
    /// A trailing `::*` matches macros directly on a path; trailing `::**`
    /// also matches macros on nested paths. A path starting with `crate` or the
    /// name of a dependency also matches macros the source uses by another
    /// path, such as an import.
    #[arg(skip)]
    pub macros: std::collections::BTreeSet<String>,

    /// Expand macros defined by the `std` crate.
    #[arg(long, overrides_with = "_without_std", display_order = 60)]
    pub with_std: bool,

    /// Expand macros defined by the `core` crate.
    #[arg(long, overrides_with = "_without_core", display_order = 70)]
    pub with_core: bool,

    /// Expand macros defined by the `alloc` crate, such as `vec!` and `format!`.
    /// The expansion compiles only in a crate that has `extern crate alloc`.
    #[arg(long, overrides_with = "_without_alloc", display_order = 80)]
    pub with_alloc: bool,

    /// Treat the macro paths as exclusions rather than inclusions. Does not
    /// affect macros of `std`, `core`, and `alloc`.
    #[arg(short, long, display_order = 90)]
    pub negate: bool,

    /// Cargo feature to enable, besides the default ones; repeatable or
    /// separated by commas. `PACKAGE/FEATURE` enables that of one package.
    /// `test` enables `cfg(test)`, to expand macros in tests.
    #[arg(
        short = 'r',
        long = "feature",
        value_name = "FEATURE",
        value_delimiter = ',',
        display_order = 95
    )]
    pub features: Vec<String>,

    /// Skip running build.rs scripts and proc macros.
    #[arg(long, display_order = 100)]
    pub skip_build_scripts: bool,

    /// Do not start the proc-macro server or expand proc macros.
    #[arg(long, display_order = 110)]
    pub skip_proc_macros: bool,

    /// Simplify branches, return blocks, parentheses, and paths. Then drop
    /// trailing blanks and run rustfmt with the configuration of the source.
    /// If that needs a nightly rustfmt, use the one of rustup's `nightly`.
    #[arg(short = 'x', long, display_order = 120)]
    pub fix: bool,

    /// Maximum nesting depth of selected macro expansions; 0 means no limit.
    #[arg(
        long,
        value_name = "N",
        default_value = "128",
        value_parser = args::max_depth,
        display_order = 130,
    )]
    pub max_depth: usize,

    /// Keep the analysis in a background process, to make later runs faster.
    /// Every run still rereads all inputs. The daemon runs until
    /// `--daemon-stop`, unless limited by the environment variables below.
    #[arg(short, long, display_order = 140)]
    pub daemon: bool,

    /// Print to stderr how long each source and the whole run took. Sources are
    /// expanded in parallel, and loading their workspace counts only towards
    /// the whole run.
    #[arg(short, long, overrides_with = "_no_timed", display_order = 150)]
    pub timed: bool,
}

/// Expands every source of `options`, handing the results to `sink` as soon
/// as those of a workspace are ready.
///
/// Returns those of [`Options::macros`] that matched no macro in any source, or
/// nothing if a source failed, as what they match there is not known.
pub fn expand(
    options: &Options,
    sink: impl FnMut(&Source, Result<Expansion, ExpandemError>),
) -> Vec<&str> {
    return internal::expand(options, sink);
}

impl Source {
    /// Writes `output` to the destination.
    pub fn write(
        &self,
        output: &str,
    ) -> Result<(), ExpandemError> {
        let Some(destination) = &self.destination
        else {
            print!("{output}");
            return Ok(());
        };
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent).map_err(ExpandemError::wrap)?;
        }
        return std::fs::write(destination, output)
            .map_err(ExpandemError::wrap);
    }
}

/// Stops every daemon started with [`Options::daemon`].
pub fn stop_daemons() -> Result<(), ExpandemError> {
    return daemon::stop();
}

/// Answers requests on `socket` until stopped, idle for some time, or at its request limit.
pub fn serve_daemon(socket: &std::path::Path) -> Result<(), ExpandemError> {
    return daemon::serve(socket);
}

/// Parses the arguments of a process, the first of which is its name. The error
/// may be a request for help; [`clap::Error::exit`] handles both.
pub fn parse_options(
    args: impl IntoIterator<Item = impl Into<std::ffi::OsString> + Clone>
) -> Result<Action, clap::Error> {
    return args::parse(args);
}

#[cfg(not(unix))]
mod daemon {
    use super::{
        ExpandemError,
        Options,
        internal::Expansion,
    };
    use std::path::{
        Path,
        PathBuf,
    };

    pub(crate) const SERVE_FLAG: &str = "serve-daemon";

    const UNSUPPORTED: &str = "the daemon requires a Unix system";

    pub(crate) struct Limits;

    impl Limits {
        pub(crate) fn from_env() -> Result<Self, String> {
            return Ok(Limits);
        }
    }

    pub(crate) fn request(
        _: Vec<PathBuf>,
        _: &Options,
    ) -> Result<Vec<(usize, Result<Expansion, String>)>, ExpandemError> {
        return ExpandemError::fail(UNSUPPORTED);
    }

    pub(crate) fn stop() -> Result<(), ExpandemError> {
        return ExpandemError::fail(UNSUPPORTED);
    }

    pub(crate) fn serve(_: &Path) -> Result<(), ExpandemError> {
        return ExpandemError::fail(UNSUPPORTED);
    }
}

mod internal {
    use super::*;
    use std::fmt::Display;

    use crate::prettify::prettify_macro_expansion;
    use crate::workspace::Workspace;
    use ast::MacroCall;
    use log::{
        error,
        trace,
        warn,
    };
    use ra_ap_hir::{
        CfgExpr,
        Crate,
        Macro,
        ModuleDef,
        PathResolution,
        ScopeDef,
    };
    use ra_ap_hir_expand::attrs::expand_cfg_attr;
    use ra_ap_ide::{
        Edition,
        RootDatabase,
        Semantics,
        TextEdit,
        TextRange,
    };
    use ra_ap_ide_db::base_db::{
        CrateOrigin,
        LangCrateOrigin,
        SourceDatabase,
        relevant_crates,
    };
    use ra_ap_ide_db::prime_caches::parallel_prime_caches;
    use ra_ap_ide_db::syntax_helpers::LexedStr;
    use ra_ap_ide_db::{
        FxHashMap,
        FxHashSet,
        line_index,
    };
    use ra_ap_syntax::{
        AstNode,
        NodeOrToken,
        SourceFile,
        SyntaxNode,
        SyntaxToken,
        ast::{
            self,
            HasAttrs,
            HasGenericArgs,
            RangeItem,
        },
    };
    use ra_ap_vfs::{
        AbsPathBuf,
        FileId,
        Vfs,
        VfsPath,
    };
    use std::cell::RefCell;
    use std::collections::{
        BTreeSet,
        VecDeque,
    };
    use std::fs;
    use std::ops::{
        ControlFlow,
        Range,
    };
    use std::panic::resume_unwind;
    use std::sync::atomic::{
        AtomicUsize,
        Ordering,
    };
    use std::time::{
        Duration,
        Instant,
    };

    fn substr(it: impl Display) -> String {
        let max = 30;

        let it = it.to_string();
        return if it.len() <= max {
            it
        }
        else {
            format!("{}...", &it[0..max])
        };
    }

    /// The result of a source file.
    #[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
    pub struct Expansion {
        pub output: String,

        /// Time spent on this source alone, which excludes loading its
        /// workspace. Those of sources expanded in parallel overlap.
        pub elapsed: Duration,

        /// Why `--fix` could not format the output as configured.
        pub warning: Option<String>,

        /// Those of [`Options::macros`] that matched a macro.
        pub(crate) matched: BTreeSet<String>,
    }

    pub(crate) fn expand(
        options: &Options,
        mut sink: impl FnMut(&Source, Result<Expansion, ExpandemError>),
    ) -> Vec<&str> {
        let mut unmatched = options
            .macros
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let mut sink =
            |source: &Source, result: Result<Expansion, ExpandemError>| {
                match &result {
                    Ok(it) => {
                        unmatched.retain(|name| !it.matched.contains(*name))
                    }
                    Err(_) => unmatched.clear(),
                }
                sink(source, result);
            };

        let mut pending = VecDeque::with_capacity(options.sources.len());
        for source in &options.sources {
            match fs::canonicalize(&source.path) {
                Ok(path) => {
                    pending.push_back((source, AbsPathBuf::assert_utf8(path)))
                }
                Err(err) => sink(source, Err(ExpandemError::wrap(err))),
            }
        }

        while !pending.is_empty() {
            if options.daemon {
                let paths =
                    pending.iter().map(|(_, it)| it.clone().into()).collect();
                match daemon::request(paths, options) {
                    Ok(response) => {
                        let mut index = 0..;
                        let mut unanswered = pending.clone();
                        unanswered.retain(|_| {
                            let index = index.next();
                            !response.iter().any(|(it, _)| Some(*it) == index)
                        });
                        for (index, result) in response {
                            sink(
                                pending[index].0,
                                result.map_err(ExpandemError::of_string),
                            );
                        }
                        pending = unanswered;
                        continue;
                    }
                    Err(err) => {
                        error!("continuing without the daemon: {err}");
                    }
                }
            }
            expand_next(
                &mut Workspace::new(),
                &mut pending,
                options,
                &mut sink,
            );
        }

        return unmatched;
    }

    /// Expands the first of the `pending` sources and every other one its
    /// workspace owns, and removes them from `pending`.
    pub(crate) fn expand_next<S: Copy + Sync>(
        workspace: &mut Workspace,
        pending: &mut VecDeque<(S, AbsPathBuf)>,
        options: &Options,
        sink: &mut impl FnMut(S, Result<Expansion, ExpandemError>),
    ) {
        let paths =
            pending.iter().map(|(_, it)| it.clone()).collect::<Vec<_>>();
        let Some((source, path)) = pending.pop_front()
        else {
            return;
        };
        if let Err(err) = workspace.refresh(&paths, options) {
            sink(source, Err(err));
            return;
        }
        let Some((file_id, _)) = workspace.vfs.file_id(&VfsPath::from(path))
        else {
            sink(
                source,
                Err(ExpandemError::of_str(
                    "not a source file owned by its discovered workspace",
                )),
            );
            return;
        };

        // Every other pending file this workspace owns reuses its analysis.
        let mut files = vec![(source, file_id)];
        pending.retain(|(source, path)| {
            match workspace.vfs.file_id(&VfsPath::from(path.clone())) {
                Some((file_id, _)) => {
                    files.push((*source, file_id));
                    false
                }
                None => true,
            }
        });

        workspace.expand(&files, options, sink);
    }

    #[derive(Debug, Clone, Copy)]
    enum MacroOrigin {
        Core,
        Std,
        Alloc,
        Other,
    }

    /// Expands the selected macros of `file_id`, without `--fix` cleanup.
    pub(super) fn expand_file(
        db: &RootDatabase,
        file_id: FileId,
        options: &Options,
    ) -> Result<Expansion, ExpandemError> {
        trace!("opening context");
        let ctx = Context::new(db, options, file_id)?;

        trace!("ekran...");
        let output = ctx.ekran()?;
        let matched = ctx.editor.matched.into_inner();
        return Ok(Expansion {
            output,
            elapsed: Duration::ZERO,
            warning: None,
            matched: matched.into_iter().map(str::to_owned).collect(),
        });
    }

    struct Context<'db> {
        editor: Editor<'db>,
        file_id: FileId,
        krate: Crate,
    }

    impl<'db> Context<'db> {
        fn new(
            db: &'db RootDatabase,
            options: &'db Options,
            file_id: FileId,
        ) -> Result<Self, ExpandemError> {
            let sema = Semantics::new(db);
            let krate = sema.first_crate(file_id).ok_or_else(|| {
                ExpandemError::of_str("the source file belongs to no crate")
            })?;

            return Ok(Context {
                editor: Editor {
                    sema,
                    options,
                    macros: resolve_selectors(db, krate, &options.macros),
                    matched: RefCell::default(),
                },
                file_id,
                krate,
            });
        }

        fn ekran(&self) -> Result<String, ExpandemError> {
            let root = self.root();
            let syntax = root.syntax();

            let attribute_edits = selected_attribute_edits(
                &self.editor,
                &self.krate,
                syntax,
                syntax,
                0,
            )?;

            let ranges = attribute_edits
                .iter()
                .map(|edit| edit.range)
                .collect::<Vec<_>>();

            let derive_edits = self.editor.selected_derive_edits(
                &self.krate,
                syntax,
                &ranges,
                0,
            )?;

            let function_edits = self.editor.outermost_selected_calls_edits(
                &self.krate,
                syntax,
                syntax,
                ranges,
                0,
            )?;

            let mut edits = attribute_edits;
            edits.extend(derive_edits);
            edits.extend(function_edits);
            edits.sort_unstable_by_key(|edit| {
                std::cmp::Reverse((edit.range.start(), edit.range.end()))
            });
            if !is_disjoint(&edits) {
                return ExpandemError::fail(
                    "selected macro expansions overlap",
                );
            }

            let mut output = self.output();
            for it in edits {
                trace!("{:?}", it);
                output.replace_range(it.to_range(), &it.replacement);
            }

            return Ok(output);
        }

        fn output(&self) -> String {
            return self
                .editor
                .sema
                .db
                .file_text(self.file_id)
                .text(self.editor.sema.db)
                .to_string();
        }

        fn root(&self) -> SourceFile {
            trace!("reading file: {:?}", self.file_id);
            return self.editor.sema.parse_guess_edition(self.file_id);
        }
    }

    pub(super) fn simplify_syntax(output: String) -> String {
        let output = remove_redundant_delimiters(output);
        let output = unwrap_literal_true_branches(output);
        return remove_redundant_delimiters(output);
    }

    pub(super) fn remove_redundant_delimiters(mut output: String) -> String {
        loop {
            let parsed = SourceFile::parse(&output, Edition::CURRENT);
            let mut pending = vec![parsed.tree().syntax().clone()];
            let mut edits = TextEdit::builder();
            let mut changed = false;

            while let Some(node) = pending.pop() {
                let delimiters = if let Some(parens) =
                    ast::ParenExpr::cast(node.clone())
                {
                    parens
                        .expr()
                        .zip(node.parent())
                        .filter(|(expr, parent)| {
                            parens.attrs().next().is_none()
                                && !expr.needs_parens_in_place_of(parent, &node)
                                && !needs_parens_at_statement_start(&node, expr)
                        })
                        .and_then(|_| {
                            parens.l_paren_token().zip(parens.r_paren_token())
                        })
                }
                else if let Some(parens) = ast::ParenType::cast(node.clone())
                {
                    parens
                        .ty()
                        .zip(node.parent())
                        .filter(|(ty, parent)| !ty.needs_parens_in(parent))
                        .and_then(|_| {
                            parens.l_paren_token().zip(parens.r_paren_token())
                        })
                }
                else if let Some(block) = ast::BlockExpr::cast(node.clone())
                    && node.parent().is_some_and(|parent| {
                        ast::ReturnExpr::can_cast(parent.kind())
                    })
                {
                    redundant_return_block_delimiters(block)
                }
                else {
                    None
                };

                if let Some((left, right)) = delimiters {
                    remove_delimiter(&mut edits, left);
                    remove_delimiter(&mut edits, right);
                    changed = true;
                    // Recheck nested delimiters against their new parent next pass.
                }
                else {
                    pending.extend(node.children());
                }
            }

            if !changed {
                return output;
            }
            edits.finish().apply(&mut output);
        }
    }

    /// Rust parses a block-like expression that starts a statement, a tail
    /// expression, or a match arm body as that whole statement, so
    /// `({ f })(x)` must not become `{ f }(x)` and `({ s }).len()` must not
    /// become `{ s }.len()`.
    fn needs_parens_at_statement_start(
        parens: &SyntaxNode,
        expr: &ast::Expr,
    ) -> bool {
        let mut node = parens.clone();
        let mut is_operand = false;
        let start = loop {
            let Some(parent) = node.parent()
            else {
                return false;
            };
            let Some(parent_expr) = ast::Expr::cast(parent.clone())
            else {
                break parent;
            };
            if leftmost_operand(&parent_expr)
                .is_none_or(|operand| operand.syntax() != &node)
            {
                return false;
            }
            is_operand = true;
            node = parent;
        };
        // An expression child of these is never a non-tail statement.
        if !(ast::ExprStmt::can_cast(start.kind())
            || ast::StmtList::can_cast(start.kind())
            || ast::MatchArm::can_cast(start.kind()))
        {
            return false;
        }

        // A whole statement may be block-like; its leftmost operand may not.
        let mut first = if is_operand {
            Some(expr.clone())
        }
        else {
            leftmost_operand(expr)
        };
        while let Some(it) = first {
            if is_block_like(&it) {
                return true;
            }
            first = leftmost_operand(&it);
        }
        return false;
    }

    /// The operand printed first, if it is not delimited by the expression.
    fn leftmost_operand(expr: &ast::Expr) -> Option<ast::Expr> {
        return match expr {
            ast::Expr::AwaitExpr(it) => it.expr(),
            ast::Expr::BinExpr(it) => it.lhs(),
            ast::Expr::CallExpr(it) => it.expr(),
            ast::Expr::CastExpr(it) => it.expr(),
            ast::Expr::FieldExpr(it) => it.expr(),
            ast::Expr::IndexExpr(it) => it.base(),
            ast::Expr::MethodCallExpr(it) => it.receiver(),
            ast::Expr::RangeExpr(it) => it.start(),
            ast::Expr::TryExpr(it) => it.expr(),
            _ => None,
        };
    }

    /// Expressions that form a complete statement without a semicolon.
    fn is_block_like(expr: &ast::Expr) -> bool {
        return match expr {
            ast::Expr::BlockExpr(_)
            | ast::Expr::ForExpr(_)
            | ast::Expr::IfExpr(_)
            | ast::Expr::LoopExpr(_)
            | ast::Expr::MatchExpr(_)
            | ast::Expr::WhileExpr(_) => true,
            ast::Expr::MacroExpr(it) => it
                .macro_call()
                .and_then(|call| call.token_tree())
                .is_some_and(|tree| tree.l_curly_token().is_some()),
            _ => false,
        };
    }

    fn redundant_return_block_delimiters(
        block: ast::BlockExpr
    ) -> Option<(SyntaxToken, SyntaxToken)> {
        if block.modifier().is_some() || block.attrs_with_doc().next().is_some()
        {
            return None;
        }
        let statements = block.stmt_list()?;
        if statements.statements().next().is_some()
            || statements.attrs_with_doc().next().is_some()
        {
            return None;
        }
        let expr = statements.tail_expr()?;
        if expr.attrs_with_doc().next().is_some() {
            return None;
        }
        // Inner attributes are allowed in a tail block, not a return operand.
        if let ast::Expr::BlockExpr(inner) = expr
            && inner.stmt_list()?.attrs_with_doc().next().is_some()
        {
            return None;
        }
        return statements.l_curly_token().zip(statements.r_curly_token());
    }

    fn remove_delimiter(
        edits: &mut ra_ap_ide_db::text_edit::TextEditBuilder,
        token: SyntaxToken,
    ) {
        let separates_tokens = token
            .prev_token()
            .zip(token.next_token())
            .is_some_and(|(left, right)| needs_separator(&left, &right));
        if separates_tokens {
            edits.replace(token.text_range(), " ".to_owned());
        }
        else {
            edits.delete(token.text_range());
        }
    }

    fn needs_separator(
        left: &SyntaxToken,
        right: &SyntaxToken,
    ) -> bool {
        if left.kind().is_trivia() || right.kind().is_trivia() {
            return false;
        }
        let mut joined =
            String::with_capacity(left.text().len() + right.text().len());
        joined.push_str(left.text());
        joined.push_str(right.text());
        let lexed = LexedStr::new(Edition::CURRENT, &joined);
        return !(0..lexed.len())
            .any(|index| lexed.text_start(index) == left.text().len());
    }

    /// Shortens paths in the outputs of `files`, analysing each output in place
    /// of its file. Leaves the files in `db` unchanged.
    pub(super) fn simplify_path_prefixes(
        db: &mut RootDatabase,
        files: &mut [(FileId, Expansion)],
    ) {
        for group in independent_groups(db, files) {
            let originals = group
                .iter()
                .map(|&it| db.file_text(files[it].0).text(db).clone())
                .collect::<Vec<_>>();
            for &it in &group {
                db.set_file_text(files[it].0, &files[it].1.output);
            }
            let edits = parallel_map(db, &group, |db, &it| {
                let started = Instant::now();
                let edits =
                    path_prefix_edits(db, files[it].0, &files[it].1.output);
                return (edits, started.elapsed());
            });
            for ((it, (edits, elapsed)), original) in
                group.into_iter().zip(edits).zip(originals)
            {
                db.set_file_text(files[it].0, &original);
                edits.apply(&mut files[it].1.output);
                files[it].1.elapsed += elapsed;
            }
        }
    }

    /// Splits `files` into groups, by index. Within a group, no file belongs to
    /// a crate that a crate of another file depends on, so replacing the text
    /// of one does not affect the analysis of the others.
    fn independent_groups(
        db: &RootDatabase,
        files: &[(FileId, Expansion)],
    ) -> Vec<Vec<usize>> {
        #[derive(Default)]
        struct Group {
            files: Vec<usize>,
            crates: FxHashSet<ra_ap_ide_db::base_db::Crate>,
            dependencies: FxHashSet<ra_ap_ide_db::base_db::Crate>,
        }

        let sema = Semantics::new(db);
        let mut groups = Vec::<Group>::new();
        for (index, &(file_id, _)) in files.iter().enumerate() {
            let crates = sema
                .file_to_module_defs(file_id)
                .map(|it| it.krate(db).into())
                .collect::<FxHashSet<ra_ap_ide_db::base_db::Crate>>();
            let dependencies = crates
                .iter()
                .flat_map(|it| it.transitive_deps(db))
                .collect::<FxHashSet<_>>();
            // Nothing is known about a file without crates; keep it alone.
            let group = groups.iter_mut().find(|it| {
                !crates.is_empty()
                    && !it.crates.is_empty()
                    && it.crates.is_disjoint(&dependencies)
                    && it.dependencies.is_disjoint(&crates)
            });
            let group = match group {
                Some(it) => it,
                None => groups.push_mut(Group::default()),
            };
            group.files.push(index);
            group.crates.extend(crates);
            group.dependencies.extend(dependencies);
        }
        return groups.into_iter().map(|it| it.files).collect();
    }

    /// Results are in the order of `items`.
    fn parallel_map<T: Sync, R: Send>(
        db: &RootDatabase,
        items: &[T],
        map: impl Fn(&RootDatabase, &T) -> R + Sync,
    ) -> Vec<R> {
        /// That of the main thread; rust-analyzer recurses deeply.
        const STACK_SIZE: usize = 8 * 1024 * 1024;

        if let [item] = items {
            return vec![map(db, item)];
        }
        let next = AtomicUsize::new(0);
        let (next, map) = (&next, &map);
        let work = |db: RootDatabase| {
            let mut results = Vec::new();
            loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(item) = items.get(index)
                else {
                    return results;
                };
                results.push((index, map(&db, item)));
            }
        };
        let mut results = std::thread::scope(|scope| {
            let threads = (0..items.len().min(threads()))
                .map(|_| {
                    let db = db.clone();
                    std::thread::Builder::new()
                        .stack_size(STACK_SIZE)
                        .spawn_scoped(scope, move || work(db))
                        .expect("failed to spawn thread")
                })
                .collect::<Vec<_>>();
            threads
                .into_iter()
                .flat_map(|it| it.join().unwrap_or_else(|it| resume_unwind(it)))
                .collect::<Vec<_>>()
        });
        results.sort_unstable_by_key(|(index, _)| *index);
        return results.into_iter().map(|(_, it)| it).collect();
    }

    fn threads() -> usize {
        return std::thread::available_parallelism()
            .map_or(1, std::num::NonZero::get);
    }

    fn path_prefix_edits(
        db: &RootDatabase,
        file_id: FileId,
        output: &str,
    ) -> TextEdit {
        return ra_ap_hir::attach_db(db, || {
            let sema = Semantics::new(db);
            let root = sema.parse_guess_edition(file_id);
            let mut edits = TextEdit::builder();

            for path in root.syntax().descendants().filter_map(ast::Path::cast)
            {
                if path.parent_path().is_some() {
                    continue;
                }
                let in_import = path
                    .syntax()
                    .ancestors()
                    .any(|node| ast::Use::can_cast(node.kind()));
                let mut last_segment = None;
                for (index, segment) in path.segments().enumerate() {
                    if index > 0 && in_import {
                        break;
                    }
                    let stop = segment.generic_arg_list().is_some()
                        || segment.type_anchor().is_some();
                    last_segment = Some(segment);
                    // Dropping generic arguments or a type anchor changes substitutions.
                    if stop {
                        break;
                    }
                }
                let Some(mut segment) = last_segment
                else {
                    continue;
                };
                let Some(name) = segment.name_ref()
                else {
                    continue;
                };
                if name.syntax().text_range().start()
                    == path.syntax().text_range().start()
                {
                    continue;
                }
                let Some(scope) = sema.scope(path.syntax())
                else {
                    continue;
                };

                loop {
                    let Some(name) = segment.name_ref()
                    else {
                        break;
                    };
                    let prefix = TextRange::new(
                        path.syntax().text_range().start(),
                        name.syntax().text_range().start(),
                    );
                    if prefix.is_empty() {
                        break;
                    }
                    let contains_comment = path
                        .syntax()
                        .descendants_with_tokens()
                        .any(|element| {
                            element.kind() == ra_ap_syntax::SyntaxKind::COMMENT
                                && prefix.contains_range(element.text_range())
                        });
                    if !contains_comment {
                        let suffix = &output[usize::from(prefix.end())
                            ..usize::from(segment.syntax().text_range().end())];
                        let candidate = ast::make::path_from_text(suffix);
                        if let Some(resolution) =
                            sema.resolve_path(&segment.parent_path())
                            && scope.speculative_resolve(&candidate)
                                == Some(resolution)
                        {
                            let separates_tokens = path
                                .syntax()
                                .first_token()
                                .and_then(|token| token.prev_token())
                                .zip(name.syntax().first_token())
                                .is_some_and(|(left, right)| {
                                    needs_separator(&left, &right)
                                });
                            if separates_tokens {
                                edits.replace(prefix, " ".to_owned());
                            }
                            else {
                                edits.delete(prefix);
                            }
                            break;
                        }
                    }
                    let Some(previous) = segment
                        .parent_path()
                        .qualifier()
                        .and_then(|path| path.segment())
                    else {
                        break;
                    };
                    segment = previous;
                }
            }

            return edits.finish();
        });
    }

    pub(super) fn unwrap_literal_true_branches(mut output: String) -> String {
        let parsed = SourceFile::parse(&output, Edition::CURRENT);
        let mut pending = vec![parsed.tree().syntax().clone()];
        let mut edits = TextEdit::builder();

        while let Some(node) = pending.pop() {
            if let Some(if_expr) = ast::IfExpr::cast(node.clone())
                && matches!(
                    if_expr.condition(),
                    Some(ast::Expr::Literal(literal))
                        if literal.syntax().text() == "true"
                )
                && let Some(if_token) = if_expr.if_token()
                && let Some(branch) = if_expr.then_branch()
            {
                // Keep the block's scope and any attributes before `if`.
                edits.delete(TextRange::new(
                    if_token.text_range().start(),
                    branch.syntax().text_range().start(),
                ));
                let discarded = TextRange::new(
                    branch.syntax().text_range().end(),
                    if_expr.syntax().text_range().end(),
                );
                if !discarded.is_empty() {
                    edits.delete(discarded);
                }
                // Do not collect overlapping edits inside a discarded else.
                pending.push(branch.syntax().clone());
            }
            else {
                pending.extend(node.children());
            }
        }

        edits.finish().apply(&mut output);
        return output;
    }

    fn selected_attribute_edits(
        editor: &Editor<'_>,
        krate: &Crate,
        semantic_root: &SyntaxNode,
        output_root: &SyntaxNode,
        depth: usize,
    ) -> Result<Vec<Edit>, ExpandemError> {
        trace!("finding edit candidates");
        let mut output_items =
            output_root.descendants().filter_map(ast::Item::cast);
        let mut candidates = Vec::new();

        for item in semantic_root.descendants().filter_map(ast::Item::cast) {
            trace!("trying to expand: {}", substr(&item));
            let output_item = output_items.next().ok_or_else(|| {
                ExpandemError::of_str(
                    "macro expansion prettification changed item structure",
                )
            })?;

            let m_def = match editor.sema.resolve_attr_macro_call(&item) {
                Some(it) => it,
                None => continue,
            };

            let find_attr = |meta: &ast::Meta| {
                let path = meta.path()?;
                return matches!(
                    editor.sema.resolve_path(&path),
                    Some(PathResolution::Def(ModuleDef::Macro(it)))
                        if it == m_def
                )
                .then_some(path);
            };
            let Some((m_attr, m_path)) = item
                .attrs()
                .flat_map(|attr| active_metas(editor.sema.db, krate, &attr))
                .find_map(|meta| find_attr(&meta).map(|path| (meta, path)))
            else {
                continue;
            };

            if !editor.selects(&m_path.to_string(), Some(m_def)) {
                trace!("not selected: {}", m_path);
                continue;
            }

            let expansion = match editor.sema.expand_attr_macro(&item) {
                None => {
                    trace!("did not expand: {}", substr(&item));
                    continue;
                }
                Some(it) => it,
            };

            if let Some(err) = expansion.err {
                warn!("expansion error: {:?}", err);
            }

            let withheld =
                withheld_attributes(editor.sema.db, krate, &item, &m_attr);

            candidates.push((
                output_item.syntax().text_range(),
                expansion.value.value,
                withheld,
                editor.next_level(depth)?,
            ));
        }

        if output_items.next().is_some() {
            return ExpandemError::fail(
                "macro expansion prettification changed item structure",
            );
        }

        candidates.sort_unstable_by_key(|(range, _, _, _)| {
            (range.start(), std::cmp::Reverse(range.end()))
        });

        trace!("candidates: {:?}", candidates);

        let mut edits = Vec::new();
        for (range, expansion, withheld, expansion_depth) in candidates {
            if !edits.iter().any(|it: &Edit| covers(it.range, range)) {
                let mut replacement = editor.expand_selected_node(
                    krate,
                    &expansion,
                    expansion_depth,
                )?;
                if !withheld.is_empty() {
                    replacement =
                        format!("{}\n{}", withheld.join("\n"), replacement);
                }

                edits.push(Edit { range, replacement });
            }
        }

        trace!("edits: {:?}", edits);
        return Ok(edits);
    }

    impl Workspace {
        fn expand<S: Copy + Sync>(
            &mut self,
            files: &[(S, FileId)],
            options: &Options,
            sink: &mut impl FnMut(S, Result<Expansion, ExpandemError>),
        ) {
            prime_dependencies(
                &self.db,
                files.iter().map(|&(_, file_id)| file_id),
            );

            // `--fix` edits the database; expand every file before that so
            // none of them invalidates the analysis the others need.
            let expansions =
                parallel_map(&self.db, files, |db, &(_, file_id)| {
                    let started = Instant::now();
                    let mut expansion = expand_file(db, file_id, options)?;
                    if options.fix {
                        expansion.output = simplify_syntax(expansion.output);
                    }
                    expansion.elapsed = started.elapsed();
                    return Ok(expansion);
                });

            let mut expanded = Vec::with_capacity(files.len());
            for (&(source, file_id), expansion) in files.iter().zip(expansions)
            {
                match expansion {
                    Ok(it) => expanded.push((source, (file_id, it))),
                    Err(err) => sink(source, Err(err)),
                }
            }
            let (sources, mut expansions): (Vec<_>, Vec<_>) =
                expanded.into_iter().unzip();
            if options.fix {
                let sema = Semantics::new(&self.db);
                let editions = expansions
                    .iter()
                    .map(|&(file_id, _)| {
                        sema.first_crate(file_id)
                            .map_or(Edition::CURRENT, |it| it.edition(&self.db))
                    })
                    .collect::<Vec<_>>();
                simplify_path_prefixes(&mut self.db, &mut expansions);
                format_outputs(&self.db, &self.vfs, &mut expansions, &editions);
            }
            for (source, (_, expansion)) in sources.into_iter().zip(expansions)
            {
                sink(source, Ok(expansion));
            }
        }
    }

    /// Formats the outputs of `files`, given the edition of each.
    fn format_outputs(
        db: &RootDatabase,
        vfs: &Vfs,
        files: &mut [(FileId, Expansion)],
        editions: &[Edition],
    ) {
        let items = files.iter().zip(editions).collect::<Vec<_>>();
        let results =
            parallel_map(db, &items, |_, ((file_id, it), edition)| {
                let started = Instant::now();
                let dir = vfs
                    .file_path(*file_id)
                    .as_path()
                    .and_then(|it| it.parent())
                    .expect("sources are files on the disk");
                let (output, warning) =
                    format::format(&it.output, dir.as_ref(), **edition);
                return (output, warning, started.elapsed());
            });
        for ((_, it), (output, warning, elapsed)) in
            files.iter_mut().zip(results)
        {
            it.output = output;
            it.warning = warning;
            it.elapsed += elapsed;
        }
    }

    /// rust-analyzer computes def maps lazily and, from a single thread,
    /// one crate at a time; computing those of every crate the source files
    /// depend on dominates the runtime. Compute them up front, in parallel.
    fn prime_dependencies(
        db: &RootDatabase,
        files: impl Iterator<Item = FileId>,
    ) {
        let mut scope = files
            .flat_map(|file_id| relevant_crates(db, file_id))
            .flat_map(|krate| krate.transitive_deps(db))
            .collect::<Vec<_>>();
        scope.sort_unstable();
        scope.dedup();

        let threads = threads();
        trace!("priming {} crates on {threads} threads", scope.len());
        parallel_prime_caches(db, &scope, threads, &|_| {});
    }

    struct Editor<'a> {
        sema: Semantics<'a, RootDatabase>,
        options: &'a Options,
        /// What the paths in [`Options::macros`] resolve to, with those paths.
        macros: FxHashMap<Macro, Vec<&'a str>>,
        /// Those of [`Options::macros`] that matched a macro so far.
        matched: RefCell<BTreeSet<&'a str>>,
    }

    //noinspection DuplicatedCode
    impl Editor<'_> {
        fn next_level(
            &self,
            depth: usize,
        ) -> Result<usize, ExpandemError> {
            let next = depth.checked_add(1).unwrap();
            if next > self.options.max_depth {
                return ExpandemError::fail(format!(
                    "macro expansion depth exceeds the configured limit of {}",
                    self.options.max_depth,
                ));
            }

            return Ok(next);
        }

        fn expand_selected_node(
            &self,
            krate: &Crate,
            expanded: &SyntaxNode,
            depth: usize,
        ) -> Result<String, ExpandemError> {
            trace!("loading HIR: {expanded}");

            let output = self
                .sema
                .hir_file_for(expanded)
                .macro_file()
                .map(|macro_file| {
                    trace!("prettify_macro_expansion: {expanded}");
                    prettify_macro_expansion(
                        self.sema.db,
                        expanded,
                        macro_file.expansion_span_map(self.sema.db),
                        (*krate).into(),
                    )
                })
                .unwrap_or_else(|| expanded.clone());

            let mut edits = selected_attribute_edits(
                self, krate, expanded, &output, depth,
            )?;
            let attribute_ranges =
                edits.iter().map(|edit| edit.range).collect::<Vec<_>>();
            edits.extend(self.outermost_selected_calls_edits(
                krate,
                expanded,
                &output,
                attribute_ranges,
                depth,
            )?);

            edits.sort_unstable_by_key(|edit| {
                std::cmp::Reverse((edit.range.start(), edit.range.end()))
            });
            if !is_disjoint(&edits) {
                return ExpandemError::fail("macro expansions overlap");
            }

            let mut output = output.text().to_string();
            for replacement in edits {
                output.replace_range(
                    usize::from(replacement.range.start())
                        ..usize::from(replacement.range.end()),
                    &replacement.replacement,
                );
            }

            return Ok(output);
        }

        fn selected_derive_edits(
            &self,
            krate: &Crate,
            root: &SyntaxNode,
            attribute_ranges: &[TextRange],
            depth: usize,
        ) -> Result<Vec<Edit>, ExpandemError> {
            trace!("derive edits...");

            let mut edits = Vec::new();

            for item in root.descendants().filter_map(ast::Item::cast) {
                let item_range = item.syntax().text_range();

                let is_expanded = attribute_ranges
                    .iter()
                    .any(|range| covers(*range, item_range));

                let mut generated = Vec::new();

                for attr in item.attrs() {
                    let mut is_changed = false;
                    let mut kept = Vec::new();

                    for meta in active_metas(self.sema.db, krate, &attr) {
                        if !is_derive(&meta) {
                            kept.push(format!("#[{meta}]"));
                            continue;
                        }

                        // One entry per derive, in the order rust-analyzer
                        // resolves and expands them.
                        let entries = derive_entries(&meta);
                        let resolved = self
                            .sema
                            .resolve_derive_macro(&meta)
                            .unwrap_or_default();
                        let selected = entries
                            .iter()
                            .enumerate()
                            .filter(|(index, entry)| {
                                let def =
                                    resolved.get(*index).copied().flatten();
                                self.selects(entry, def)
                            })
                            .map(|(index, _)| index)
                            .collect::<Vec<_>>();
                        if is_expanded || selected.is_empty() {
                            kept.push(format!("#[{meta}]"));
                            continue;
                        }

                        let Some(expansions) =
                            self.sema.expand_derive_macro(&meta)
                        else {
                            if self.is_disabled(krate, meta.syntax()) {
                                trace!("disabled: {meta}");
                                kept.push(format!("#[{meta}]"));
                                continue;
                            }
                            return Err(self.not_expanded(
                                &meta,
                                meta.syntax(),
                                None,
                            ));
                        };
                        if expansions.len() != entries.len() {
                            return ExpandemError::fail(
                                "could not match derive macros to their expansions",
                            );
                        }

                        for &index in &selected {
                            let Some(Some(expansion)) = expansions.get(index)
                            else {
                                return ExpandemError::fail(format!(
                                    "derive macro has no expansion: {}",
                                    entries[index],
                                ));
                            };

                            generated.push(self.expand_selected_node(
                                krate,
                                &expansion.value,
                                self.next_level(depth)?,
                            )?);
                        }

                        is_changed = true;
                        let remaining = entries
                            .iter()
                            .enumerate()
                            .filter(|(index, _)| !selected.contains(index))
                            .map(|(_, entry)| entry.as_str())
                            .collect::<Vec<_>>();
                        if !remaining.is_empty() {
                            kept.push(format!(
                                "#[derive({})]",
                                remaining.join(", "),
                            ));
                        }
                    }

                    if is_changed {
                        edits.push(Edit {
                            range: attr.syntax().text_range(),
                            replacement: kept.join("\n"),
                        });
                    }
                }

                if !generated.is_empty() {
                    edits.push(Edit {
                        range: TextRange::empty(item_range.end()),
                        replacement: format!("\n{}", generated.join("\n")),
                    });
                }
            }

            Ok(edits)
        }

        fn outermost_selected_calls_edits(
            &self,
            krate: &Crate,
            semantic_node: &SyntaxNode,
            output_node: &SyntaxNode,
            attribute_ranges: Vec<TextRange>,
            depth: usize,
        ) -> Result<Vec<Edit>, ExpandemError> {
            trace!(
                "outermost_selected_calls_edits: crate={:?}, node={:?}, attribute={:?}",
                krate, semantic_node, attribute_ranges,
            );

            let mut semantic_calls =
                semantic_node.descendants().filter_map(MacroCall::cast);

            let mut output_calls =
                output_node.descendants().filter_map(MacroCall::cast);

            let mut edits = Vec::new();

            loop {
                let (semantic_call, output_call) = match (
                    semantic_calls.next(),
                    output_calls.next(),
                ) {
                    (None, None) => return Ok(edits),
                    (Some(semantic_call), Some(output_call)) => {
                        (semantic_call, output_call)
                    }
                    _ => {
                        return ExpandemError::fail(
                            "macro expansion prettification changed macro call structure",
                        );
                    }
                };

                if !self.is_selected_call(&semantic_call)
                    || semantic_call
                        .syntax()
                        .ancestors()
                        .skip(1)
                        .filter_map(MacroCall::cast)
                        .any(|ancestor| self.is_selected_call(&ancestor))
                    || attribute_ranges.iter().any(|range| {
                        covers(*range, semantic_call.syntax().text_range())
                    })
                {
                    trace!("skip: {semantic_call:?}");
                    continue;
                }

                let Some(expansion) =
                    self.sema.expand_macro_call(&semantic_call)
                else {
                    if self.is_disabled(krate, semantic_call.syntax()) {
                        trace!("disabled: {semantic_call:?}");
                        continue;
                    }
                    // Selected calls have a path.
                    let path = semantic_call.path().unwrap();
                    return Err(self.not_expanded(
                        format_args!("{path}!"),
                        path.syntax(),
                        Some(&path),
                    ));
                };
                edits.push(Edit {
                    range: output_call.syntax().text_range(),
                    replacement: self.expand_selected_node(
                        krate,
                        &expansion.value,
                        self.next_level(depth)?,
                    )?,
                });
            }
        }

        /// Whether a `cfg` removes `node`. rust-analyzer expands no macro
        /// there, nor would the compiler, so they stay as written.
        fn is_disabled(
            &self,
            krate: &Crate,
            node: &SyntaxNode,
        ) -> bool {
            let options = krate.cfg(self.sema.db);
            let attributes = node
                .ancestors()
                .flat_map(|it| it.children())
                .filter_map(ast::Attr::cast);
            return expand_cfg_attr(
                attributes,
                || options,
                |meta, _| {
                    if let ast::Meta::CfgMeta(meta) = meta
                        && let Some(it) = meta.cfg_predicate()
                        && options.check(&CfgExpr::parse_from_ast(it))
                            == Some(false)
                    {
                        return ControlFlow::Break(());
                    }
                    return ControlFlow::Continue(());
                },
            )
            .is_some();
        }

        /// The error for a macro that rust-analyzer recorded no expansion of.
        /// `node` is where it is used, possibly in the expansion of another
        /// macro. `path` is that of a function-like macro.
        fn not_expanded(
            &self,
            name: impl Display,
            node: &SyntaxNode,
            path: Option<&ast::Path>,
        ) -> ExpandemError {
            let db = self.sema.db;
            let position = self.sema.original_range(node);
            let line = line_index(db, position.file_id.file_id(db))
                .line_col(position.range.start())
                .line
                + 1;

            // `resolve_macro_call` finds nothing without an expansion.
            let is_missing = path.is_some_and(|it| {
                self.sema
                    .resolve_path_per_ns(it)
                    .is_none_or(|it| it.macro_ns.is_none())
            });
            let reason = if is_missing {
                "no such macro in scope"
            }
            else {
                "rust-analyzer did not analyze this use of it"
            };

            return ExpandemError::of_string(format!(
                "could not expand `{name}` on line {line}: {reason}",
            ));
        }

        fn is_selected_call(
            &self,
            call: &MacroCall,
        ) -> bool {
            return call.path().is_some_and(|path| {
                self.selects(
                    &path.to_string(),
                    self.sema.resolve_macro_call(call),
                )
            });
        }

        fn origin(
            &self,
            it: Macro,
        ) -> MacroOrigin {
            return match it
                .module(self.sema.db)
                .krate(self.sema.db)
                .origin(self.sema.db)
            {
                CrateOrigin::Lang(LangCrateOrigin::Core) => MacroOrigin::Core,
                CrateOrigin::Lang(LangCrateOrigin::Std) => MacroOrigin::Std,
                CrateOrigin::Lang(LangCrateOrigin::Alloc) => MacroOrigin::Alloc,
                _ => MacroOrigin::Other,
            };
        }

        /// Whether to expand a macro the source refers to by `path`, and which
        /// resolves to `def`. Records the selectors that match it.
        fn selects(
            &self,
            path: &str,
            def: Option<Macro>,
        ) -> bool {
            let resolved = def.and_then(|it| self.macros.get(&it));
            let written = self
                .options
                .macros
                .iter()
                .filter(|selector| macro_path_matches(selector, path));
            let mut selected = self.options.macros.is_empty();
            for selector in resolved
                .into_iter()
                .flatten()
                .copied()
                .chain(written.map(String::as_str))
            {
                self.matched.borrow_mut().insert(selector);
                selected = true;
            }

            let origin = def.map_or(MacroOrigin::Other, |it| self.origin(it));
            return match origin {
                MacroOrigin::Std => self.options.with_std,
                MacroOrigin::Core => self.options.with_core,
                MacroOrigin::Alloc => self.options.with_alloc,
                MacroOrigin::Other => selected != self.options.negate,
            };
        }
    }

    /// Finds the macros that `selectors` name, so that they are selected by
    /// whichever path the source uses. Paths are resolved from the root of
    /// `krate`; those that start with neither `crate` nor a dependency are
    /// skipped, and match only as written.
    fn resolve_selectors<'a>(
        db: &RootDatabase,
        krate: Crate,
        selectors: &'a BTreeSet<String>,
    ) -> FxHashMap<Macro, Vec<&'a str>> {
        let root = krate.root_module(db);
        let dependencies = krate.dependencies(db);
        let mut macros = FxHashMap::<_, Vec<&str>>::default();

        for selector in selectors {
            let path = selector.strip_prefix("::").unwrap_or(selector);
            let segments = path.split("::").collect::<Vec<_>>();
            let [first, parents @ .., last] = segments.as_slice()
            else {
                continue;
            };

            let is_local = *first == "crate";
            let start = if is_local {
                root
            }
            else if let Some(it) =
                dependencies.iter().find(|it| it.name.as_str() == *first)
            {
                it.krate.root_module(db)
            }
            else {
                continue;
            };

            // Private items of a dependency are not on its path.
            let visible_from = (!is_local).then_some(root);
            let parent = parents.iter().try_fold(start, |module, name| {
                module.scope(db, visible_from).into_iter().find_map(
                    |(it, def)| match def {
                        ScopeDef::ModuleDef(ModuleDef::Module(module))
                            if it.as_str() == *name =>
                        {
                            Some(module)
                        }
                        _ => None,
                    },
                )
            });
            let Some(parent) = parent
            else {
                continue;
            };

            let is_wildcard = matches!(*last, "*" | "**");
            let mut seen = FxHashSet::from_iter([parent]);
            let mut pending = vec![parent];
            while let Some(module) = pending.pop() {
                for (name, def) in module.scope(db, visible_from) {
                    match def {
                        // `crate::*` means the macros of this crate, not the
                        // ones it imports.
                        ScopeDef::ModuleDef(ModuleDef::Macro(it))
                            if name.as_str() == *last
                                || is_wildcard
                                    && (!is_local
                                        || it.module(db).krate(db)
                                            == krate) =>
                        {
                            macros.entry(it).or_default().push(selector);
                        }
                        // Do not wander into other crates it re-exports.
                        ScopeDef::ModuleDef(ModuleDef::Module(it))
                            if *last == "**"
                                && it.krate(db) == parent.krate(db)
                                && seen.insert(it) =>
                        {
                            pending.push(it);
                        }
                        _ => {}
                    }
                }
            }
        }

        return macros;
    }

    pub(super) fn macro_path_matches(
        selector: &str,
        path: &str,
    ) -> bool {
        if selector == path {
            return true;
        }

        if selector == "**" {
            return true;
        }
        if selector == "*" {
            return !path.contains("::");
        }

        if let Some(prefix) = selector.strip_suffix("::**") {
            return path
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with("::") && rest.len() > 2);
        }
        if let Some(prefix) = selector.strip_suffix("::*") {
            return path.strip_prefix(prefix).is_some_and(|rest| {
                rest.starts_with("::")
                    && rest.len() > 2
                    && !rest[2..].contains("::")
            });
        }

        false
    }

    #[derive(Debug)]
    struct Edit {
        range: TextRange,
        replacement: String,
    }

    impl Edit {
        fn to_range(&self) -> Range<usize> {
            return usize::from(self.range.start())
                ..usize::from(self.range.end());
        }
    }

    /// The attributes that `attr` stands for: those a `cfg_attr` adds, or
    /// `attr` itself. A `cfg_attr` whose condition is false stays as it is.
    fn active_metas(
        db: &RootDatabase,
        krate: &Crate,
        attr: &ast::Attr,
    ) -> Vec<ast::Meta> {
        let mut metas = Vec::new();
        let mut pending = Vec::from_iter(attr.meta());
        while let Some(meta) = pending.pop() {
            if let ast::Meta::CfgAttrMeta(it) = &meta
                && let Some(condition) = it.cfg_predicate()
                && krate.cfg(db).check(&CfgExpr::parse_from_ast(condition))
                    != Some(false)
            {
                let start = pending.len();
                pending.extend(it.metas());
                pending[start..].reverse();
            }
            else {
                metas.push(meta);
            }
        }
        return metas;
    }

    fn is_derive(meta: &ast::Meta) -> bool {
        return meta.path().is_some_and(|it| it.to_string() == "derive");
    }

    /// The attributes of `item` that its attribute macro `invoked` does not get
    /// to see, so that they are missing from the expansion without the macro
    /// having removed them: conditions, and derives before the macro.
    fn withheld_attributes(
        db: &RootDatabase,
        krate: &Crate,
        item: &ast::Item,
        invoked: &ast::Meta,
    ) -> Vec<String> {
        let start = invoked.syntax().text_range().start();
        return item
            .attrs()
            .flat_map(|attr| active_metas(db, krate, &attr))
            .filter(|meta| {
                matches!(
                    meta,
                    ast::Meta::CfgMeta(_) | ast::Meta::CfgAttrMeta(_)
                ) || meta.syntax().text_range().start() < start
                    && is_derive(meta)
            })
            .map(|meta| format!("#[{meta}]"))
            .collect();
    }

    /// Paths listed by a `derive` attribute, e.g. `["Debug", "serde::Serialize"]`.
    fn derive_entries(meta: &ast::Meta) -> Vec<String> {
        let ast::Meta::TokenTreeMeta(meta) = meta
        else {
            return Vec::new();
        };
        let Some(token_tree) = meta.token_tree()
        else {
            return Vec::new();
        };

        let mut entries = Vec::new();
        let mut entry = String::new();
        for token in token_tree
            .token_trees_and_tokens()
            .filter_map(NodeOrToken::into_token)
        {
            if token.kind().is_trivia() {
                continue;
            }
            match token.text() {
                "(" | ")" => {}
                "," => entries.push(std::mem::take(&mut entry)),
                text => entry.push_str(text),
            }
        }
        entries.push(entry);
        entries.retain(|entry| !entry.is_empty());
        return entries;
    }

    fn covers(
        outer: TextRange,
        inner: TextRange,
    ) -> bool {
        outer.start() <= inner.start() && inner.end() <= outer.end()
    }

    fn is_disjoint(edits: &[Edit]) -> bool {
        for pair in edits.windows(2) {
            if pair[1].range.end() > pair[0].range.start() {
                return false;
            }
        }

        return true;
    }
}

mod args {
    use super::{
        Action,
        Options,
        Source,
        daemon,
        glob,
    };
    use clap::error::ErrorKind;
    use clap::{
        CommandFactory,
        Parser,
        ValueHint,
    };
    use clap_complete::Shell;
    use std::collections::HashSet;
    use std::ffi::OsString;
    use std::fs;
    use std::num::ParseIntError;
    use std::path::{
        Component,
        Path,
        PathBuf,
    };

    const NAME: &str = "expandem";

    const USAGE: &str = "expandem [OPTIONS] <SOURCE> [MACROS]...
       expandem [OPTIONS] <--file <PATH>...|--glob <GLOB>...> [MACROS]...";

    const ENVIRONMENT: &str = "\
Environment:
  EXPANDEM_DAEMON_IDLE_SECS     Seconds without requests after which a daemon
                                exits. Default 0, never
  EXPANDEM_DAEMON_MAX_REQUESTS  Requests after which a daemon exits to free
                                memory; the next run starts a new one and is
                                slow. Default 0, never";

    #[derive(Parser)]
    #[command(
        name = NAME,
        version,
        about = "Expand rust macros",
        override_usage = USAGE,
        after_help = ENVIRONMENT,
        args_override_self = true,
        // Options without a `display_order` come last, before `--help` at 999.
        next_display_order = 900,
    )]
    struct Cli {
        /// Source file to transform. Omit when passing `--file` or `--glob`;
        /// every positional is then a macro.
        #[arg(
            required_unless_present_any = ["file", "glob"],
            value_hint = ValueHint::FilePath,
        )]
        source: Option<String>,

        /// Macro paths to expand, without `!`; omit to expand all macros. A
        /// trailing `*` matches that path and a trailing `**` also matches
        /// nested paths. Paths starting with `crate` or a dependency also match
        /// macros used through an import.
        macros: Vec<String>,

        /// Source file to transform; repeatable. Sources sharing a Cargo
        /// workspace load it once.
        #[arg(
            short,
            long,
            value_name = "PATH",
            conflicts_with = "glob",
            display_order = 10
        )]
        file: Vec<PathBuf>,

        /// Like `--file` for every file the glob matches; quote it. `*` and `?`
        /// match within a name, and `**` also matches nested directories. Each
        /// result is written next to its source, or below `--out-dir`, with
        /// SUFFIX inserted before the extension. Without SUFFIX, results
        /// overwrite their sources unless `--out-dir` is given.
        #[arg(
            short,
            long,
            value_name = "GLOB[:[SUFFIX]]",
            value_parser = parse_glob,
            value_hint = ValueHint::FilePath,
            display_order = 20,
        )]
        glob: Vec<Glob>,

        /// Directory receiving each result, at the source's path relative to
        /// the current directory.
        #[arg(short, long, value_name = "DIR", display_order = 30)]
        out_dir: Option<PathBuf>,

        /// Write each result to the directory of its source. Several `--file`
        /// require this or `--out-dir`.
        #[arg(short, long, conflicts_with = "out_dir", display_order = 40)]
        in_place: bool,

        #[command(flatten)]
        options: Options,

        /// Undo an earlier `--timed`.
        #[arg(
            long = "no-timed",
            overrides_with = "timed",
            display_order = 151
        )]
        _no_timed: bool,

        /// Undo an earlier `--with-std`.
        #[arg(
            long = "without-std",
            overrides_with = "with_std",
            display_order = 61
        )]
        _without_std: bool,

        /// Undo an earlier `--with-core`.
        #[arg(
            long = "without-core",
            overrides_with = "with_core",
            display_order = 71
        )]
        _without_core: bool,

        /// Undo an earlier `--with-alloc`.
        #[arg(
            long = "without-alloc",
            overrides_with = "with_alloc",
            display_order = 81
        )]
        _without_alloc: bool,

        /// Neither use nor change a background process that may be running, and
        /// leave none behind.
        #[arg(
            long = "daemon-ignore",
            conflicts_with = "daemon",
            display_order = 141
        )]
        _daemon_ignore: bool,

        /// Stop all background processes.
        #[arg(long, exclusive = true, display_order = 142)]
        daemon_stop: bool,

        /// Print a completion script for the shell.
        #[arg(long, value_name = "SHELL", exclusive = true)]
        autocomplete: Option<Shell>,

        #[arg(long = daemon::SERVE_FLAG, exclusive = true, hide = true)]
        serve_daemon: Option<PathBuf>,
    }

    #[derive(Debug, Clone)]
    struct Glob {
        pattern: String,
        suffix: String,
    }

    /// The last `:` starts the suffix, so a trailing one allows others in the
    /// pattern.
    fn parse_glob(it: &str) -> Result<Glob, String> {
        let (pattern, suffix) = it.rsplit_once(':').unwrap_or((it, ""));
        if suffix.contains(std::path::is_separator) {
            return Err(format!("the suffix `{suffix}` contains a separator"));
        }
        return Ok(Glob {
            pattern: pattern.to_owned(),
            suffix: suffix.to_owned(),
        });
    }

    pub(super) fn max_depth(it: &str) -> Result<usize, ParseIntError> {
        return it.parse().map(|it| if it == 0 { usize::MAX } else { it });
    }

    pub(super) fn parse(
        args: impl IntoIterator<Item = impl Into<OsString> + Clone>
    ) -> Result<Action, clap::Error> {
        let cli = Cli::try_parse_from(args)?;
        if cli.daemon_stop {
            return Ok(Action::StopDaemons);
        }
        if let Some(socket) = cli.serve_daemon {
            return Ok(Action::ServeDaemon(socket));
        }
        if let Some(shell) = cli.autocomplete {
            let mut script = Vec::new();
            let mut command = Cli::command();
            clap_complete::generate(shell, &mut command, NAME, &mut script);
            return Ok(Action::Autocomplete(
                String::from_utf8_lossy(&script).into_owned(),
            ));
        }

        let mut options = cli.options;
        let mut files = cli.file;
        options.macros.extend(cli.macros);
        if let Some(it) = cli.source {
            if files.is_empty() && cli.glob.is_empty() {
                files.push(PathBuf::from(it));
            }
            else {
                options.macros.insert(it);
            }
        }

        if options.daemon {
            daemon::Limits::from_env()
                .map_err(|it| error(ErrorKind::ValueValidation, it))?;
        }
        let out_dir = cli.out_dir;
        if files.len() > 1 && !cli.in_place && out_dir.is_none() {
            return Err(error(
                ErrorKind::MissingRequiredArgument,
                "several sources require --out-dir or --in-place",
            ));
        }
        if let Some(bad) = options.macros.iter().find(|it| it.ends_with('!')) {
            return Err(error(
                ErrorKind::ValueValidation,
                format!("macro paths must not end with `!`: {bad}"),
            ));
        }

        options.sources = files
            .into_iter()
            .map(|path| {
                let destination = match &out_dir {
                    Some(dir) => Some(dir.join(relative_to_cwd(&path))),
                    None => cli.in_place.then(|| path.clone()),
                };
                Source { path, destination }
            })
            .collect();
        let mut matches = Vec::new();
        for Glob { pattern, suffix } in &cli.glob {
            let paths = glob::expand(pattern);
            if paths.is_empty() {
                return Err(error(
                    ErrorKind::ValueValidation,
                    format!("no file matches the glob `{pattern}`"),
                ));
            }
            matches.extend(paths.into_iter().map(|path| {
                let destination = match &out_dir {
                    Some(dir) => dir.join(relative_to_cwd(&path)),
                    None => path.clone(),
                };
                Source {
                    path,
                    destination: Some(with_suffix(destination, suffix)),
                }
            }));
        }

        // A glob may match the results of an earlier run. Expanding them again
        // would add results of results on every run.
        let results = matches
            .iter()
            .filter_map(|it: &Source| {
                let result = fs::canonicalize(it.destination.as_ref()?).ok()?;
                (fs::canonicalize(&it.path).ok()? != result).then_some(result)
            })
            .collect::<HashSet<_>>();
        matches.retain(|it| {
            fs::canonicalize(&it.path).is_ok_and(|it| !results.contains(&it))
        });
        options.sources.extend(matches);
        let mut seen = HashSet::new();
        options.sources.retain(|it| seen.insert(it.clone()));

        return Ok(Action::Expand(options));
    }

    /// Inserts `suffix` before the extension.
    fn with_suffix(
        path: PathBuf,
        suffix: &str,
    ) -> PathBuf {
        let mut name = path.file_stem().unwrap_or_default().to_owned();
        name.push(suffix);
        if let Some(extension) = path.extension() {
            name.push(".");
            name.push(extension);
        }
        return path.with_file_name(name);
    }

    /// Sources outside the current directory keep their full path, so no
    /// destination escapes the output directory.
    fn relative_to_cwd(source: &Path) -> PathBuf {
        let is_below_cwd = source
            .components()
            .all(|it| matches!(it, Component::Normal(_) | Component::CurDir));
        // Expanding a source that cannot be resolved fails, wherever it goes.
        let source = if is_below_cwd {
            source.to_owned()
        }
        else {
            fs::canonicalize(source).unwrap_or_else(|_| source.to_owned())
        };
        let cwd = std::env::current_dir()
            .and_then(fs::canonicalize)
            .unwrap_or_default();
        return source
            .strip_prefix(&cwd)
            .unwrap_or(&source)
            .components()
            .filter(|it| matches!(it, Component::Normal(_)))
            .collect();
    }

    fn error(
        kind: ErrorKind,
        message: impl std::fmt::Display,
    ) -> clap::Error {
        return Cli::command().error(kind, message);
    }
}

mod failure {
    use std::error::Error;
    use std::fmt::{
        Display,
        Formatter,
    };

    #[derive(Debug)]
    pub enum ExpandemError {
        ExpandemError(String),
        Other(Box<dyn Error + Send + Sync>),
    }

    impl ExpandemError {
        pub(crate) fn wrap<E>(it: E) -> Self
        where
            E: Error + Send + Sync + 'static,
        {
            return ExpandemError::Other(Box::new(it));
        }

        pub(crate) fn of_str<E>(it: E) -> Self
        where
            E: AsRef<str>,
        {
            return Self::of_string(it.as_ref().to_string());
        }

        pub(crate) fn of_string(it: String) -> Self {
            return ExpandemError::ExpandemError(it);
        }

        pub(crate) fn fail<T, E>(it: E) -> Result<T, Self>
        where
            E: AsRef<str>,
        {
            return Err(Self::of_str(it));
        }
    }

    impl From<&str> for ExpandemError {
        fn from(value: &str) -> Self {
            return Self::of_str(value);
        }
    }

    impl From<String> for ExpandemError {
        fn from(value: String) -> Self {
            return Self::of_string(value);
        }
    }

    impl Display for ExpandemError {
        fn fmt(
            &self,
            f: &mut Formatter<'_>,
        ) -> std::fmt::Result {
            match self {
                ExpandemError::ExpandemError(it) => write!(f, "{}", it),
                ExpandemError::Other(it) => write!(f, "{}", it),
            }
        }
    }

    impl Error for ExpandemError {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            return match self {
                Self::ExpandemError(_) => None,
                Self::Other(error) => Some(error.as_ref()),
            };
        }
    }
}
