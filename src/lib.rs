#![allow(clippy::needless_return)]

pub use failure::ExpandemError;

#[cfg(unix)]
mod daemon;
mod prettify;
#[cfg(test)]
mod tests;
mod workspace;

const DEFAULT_MAX_EXPANSION_DEPTH: usize = 128;

/// What the command line asks for.
#[derive(Debug)]
pub enum Action {
    /// Expand sources, see [`expand`].
    Expand(Options),

    /// Stop every running daemon, see [`stop_daemons`].
    StopDaemons,

    /// Become the daemon listening on a socket, see [`serve_daemon`].
    ServeDaemon(std::path::PathBuf),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Options {
    /// Source files to transform. Files sharing a Cargo workspace share one
    /// analysis of it.
    pub sources: Vec<std::path::PathBuf>,

    /// Directory receiving each result, at the source's path relative to the
    /// current directory. Ignored with [`Self::in_place`].
    pub out_dir: Option<std::path::PathBuf>,

    /// Overwrite each source file with its result.
    pub in_place: bool,

    /// Path to rust-analyzer's proc-macro server
    pub proc_macro_srv: Option<std::path::PathBuf>,

    /// Paths of macros to include or exclude. An empty set selects every macro.
    /// A trailing `::*` matches macros directly on a path; trailing `::**`
    /// also matches macros on nested paths.
    pub macros: std::collections::BTreeSet<String>,

    /// Expand macros defined by the `std` crate. Disabled by default.
    pub include_std: bool,

    /// Expand macros defined by the `core` crate. Disabled by default.
    pub include_core: bool,

    /// Treat [`Self::macro_paths`] as an exclusion list rather than an inclusion list.
    /// Does not affect std and core flags.
    pub negate: bool,

    /// Run Cargo to collect build-script outputs and proc-macro dylibs.
    pub skip_build_scripts: bool,

    /// Skip starting a proc-macro server and loading procedural macros.
    pub skip_proc_macros: bool,

    /// Simplify constant branches, redundant return blocks and parentheses,
    /// and path prefixes.
    pub fix: bool,

    /// Maximum nesting depth of selected macro expansions.
    pub max_depth: usize,

    /// Keep the analysis in a background process and reuse it in later runs.
    /// Starts the current executable with arguments that [`parse_options`]
    /// turns into [`Action::ServeDaemon`].
    pub daemon: bool,
}

/// Expands every source of `options`, handing the results to `sink` as soon
/// as those of a workspace are ready.
pub fn expand(
    options: &Options,
    sink: impl FnMut(&std::path::Path, Result<String, ExpandemError>),
) {
    internal::expand(options, sink);
}

/// Writes the `output` of `source` where `options` direct it: over the source
/// with [`Options::in_place`], below [`Options::out_dir`], else to stdout.
pub fn write_output(
    options: &Options,
    source: &std::path::Path,
    output: &str,
) -> Result<(), ExpandemError> {
    return output::write(options, source, output);
}

/// Stops every daemon started with [`Options::daemon`].
pub fn stop_daemons() -> Result<(), ExpandemError> {
    return daemon::stop();
}

/// Answers requests on `socket` until stopped, idle for some time, or at its request limit.
pub fn serve_daemon(socket: &std::path::Path) -> Result<(), ExpandemError> {
    return daemon::serve(socket);
}

pub fn parse_options(
    bin_name: Option<&str>,
    args: impl Iterator<Item = String>,
) -> Result<Action, (String, i32)> {
    return args::parse(bin_name, args);
}

#[cfg(not(unix))]
mod daemon {
    use super::{
        ExpandemError,
        Options,
    };
    use std::path::{
        Path,
        PathBuf,
    };

    pub(crate) const SERVE_FLAG: &str = "--serve-daemon";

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
    ) -> Result<Vec<(usize, Result<String, String>)>, ExpandemError> {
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
        Crate,
        Macro,
        ModuleDef,
        PathResolution,
    };
    use ra_ap_ide::{
        Edition,
        RootDatabase,
        Semantics,
        TextEdit,
        TextRange,
    };
    use ra_ap_ide_db::FxHashSet;
    use ra_ap_ide_db::base_db::{
        CrateOrigin,
        LangCrateOrigin,
        SourceDatabase,
        relevant_crates,
    };
    use ra_ap_ide_db::prime_caches::parallel_prime_caches;
    use ra_ap_ide_db::syntax_helpers::LexedStr;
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
        VfsPath,
    };
    use std::collections::VecDeque;
    use std::fs;
    use std::ops::Range;
    use std::panic::resume_unwind;
    use std::path::Path;
    use std::sync::atomic::{
        AtomicUsize,
        Ordering,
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

    pub(crate) fn expand(
        options: &Options,
        mut sink: impl FnMut(&Path, Result<String, ExpandemError>),
    ) {
        let mut pending = VecDeque::with_capacity(options.sources.len());
        for source in &options.sources {
            match fs::canonicalize(source) {
                Ok(path) => pending.push_back((
                    source.as_path(),
                    AbsPathBuf::assert_utf8(path),
                )),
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
    }

    /// Expands the first of the `pending` sources and every other one its
    /// workspace owns, and removes them from `pending`.
    pub(crate) fn expand_next<S: Copy + Sync>(
        workspace: &mut Workspace,
        pending: &mut VecDeque<(S, AbsPathBuf)>,
        options: &Options,
        sink: &mut impl FnMut(S, Result<String, ExpandemError>),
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
        Other,
    }

    /// Expands the selected macros of `file_id`, without `--fix` cleanup.
    pub(super) fn expand_file(
        db: &RootDatabase,
        file_id: FileId,
        options: &Options,
    ) -> Result<String, ExpandemError> {
        trace!("creating editor");
        let editor = Editor {
            sema: Semantics::new(db),
            options,
        };

        trace!("opening context");
        let ctx = Context::new(editor, file_id)?;

        trace!("ekran...");
        return ctx.ekran();
    }

    struct Context<'db> {
        editor: Editor<'db>,
        file_id: FileId,
        krate: Crate,
    }

    impl<'db> Context<'db> {
        fn new(
            editor: Editor<'db>,
            file_id: FileId,
        ) -> Result<Self, ExpandemError> {
            let krate = editor.sema.first_crate(file_id).ok_or_else(|| {
                ExpandemError::of_str("the source file belongs to no crate")
            })?;

            return Ok(Context {
                editor,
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
        files: &mut [(FileId, String)],
    ) {
        for group in independent_groups(db, files) {
            let originals = group
                .iter()
                .map(|&it| db.file_text(files[it].0).text(db).clone())
                .collect::<Vec<_>>();
            for &it in &group {
                db.set_file_text(files[it].0, &files[it].1);
            }
            let edits = parallel_map(db, &group, |db, &it| {
                path_prefix_edits(db, files[it].0, &files[it].1)
            });
            for ((it, edits), original) in
                group.into_iter().zip(edits).zip(originals)
            {
                db.set_file_text(files[it].0, &original);
                edits.apply(&mut files[it].1);
            }
        }
    }

    /// Splits `files` into groups, by index. Within a group, no file belongs to
    /// a crate that a crate of another file depends on, so replacing the text
    /// of one does not affect the analysis of the others.
    fn independent_groups(
        db: &RootDatabase,
        files: &[(FileId, String)],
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

            let m_attr = match item.attrs().find(|attr| {
                let Some(path) = attr.meta().and_then(|meta| meta.path())
                else {
                    return false;
                };

                matches!(
                    editor.sema.resolve_path(&path),
                    Some(PathResolution::Def(ModuleDef::Macro(it)))
                        if it == m_def
                )
            }) {
                Some(it) => it,
                None => continue,
            };

            let m_path = match m_attr.meta().and_then(|meta| meta.path()) {
                Some(it) => it,
                None => continue,
            };

            if !editor.selects(&m_path.to_string(), editor.origin(m_def)) {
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

            let attributes = item
                .attrs()
                .filter(|it| {
                    if it.syntax().text_range() == m_attr.syntax().text_range()
                    {
                        return false;
                    }

                    let Some(path) = it.meta().and_then(|meta| meta.path())
                    else {
                        return true;
                    };

                    let Some(PathResolution::Def(ModuleDef::Macro(def))) =
                        editor.sema.resolve_path(&path)
                    else {
                        return false;
                    };

                    !editor.selects(&path.to_string(), editor.origin(def))
                })
                .collect::<Vec<_>>();

            candidates.push((
                output_item.syntax().text_range(),
                expansion.value.value,
                attributes,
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
        for (range, expansion, attributes, expansion_depth) in candidates {
            if !edits.iter().any(|it: &Edit| covers(it.range, range)) {
                let preserved = missing_attributes(&attributes, &expansion);
                let mut replacement = editor.expand_selected_node(
                    krate,
                    &expansion,
                    expansion_depth,
                )?;
                if !preserved.is_empty() {
                    replacement =
                        format!("{}\n{}", preserved.join("\n"), replacement);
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
            sink: &mut impl FnMut(S, Result<String, ExpandemError>),
        ) {
            prime_dependencies(
                &self.db,
                files.iter().map(|&(_, file_id)| file_id),
            );

            // `--fix` edits the database; expand every file before that so
            // none of them invalidates the analysis the others need.
            let outputs = parallel_map(&self.db, files, |db, &(_, file_id)| {
                let output = expand_file(db, file_id, options)?;
                return Ok(if options.fix {
                    simplify_syntax(output)
                }
                else {
                    output
                });
            });

            let mut expanded = Vec::with_capacity(files.len());
            for (&(source, file_id), output) in files.iter().zip(outputs) {
                match output {
                    Ok(it) => expanded.push((source, (file_id, it))),
                    Err(err) => sink(source, Err(err)),
                }
            }
            let (sources, mut outputs): (Vec<_>, Vec<_>) =
                expanded.into_iter().unzip();
            if options.fix {
                simplify_path_prefixes(&mut self.db, &mut outputs);
            }
            for (source, (_, output)) in sources.into_iter().zip(outputs) {
                sink(source, Ok(output));
            }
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

                if attribute_ranges
                    .iter()
                    .any(|range| covers(*range, item_range))
                {
                    continue;
                }

                let mut generated = Vec::new();

                for attr in item.attrs() {
                    let Some(meta) = attr.meta()
                    else {
                        continue;
                    };
                    if !meta
                        .path()
                        .is_some_and(|path| path.to_string() == "derive")
                    {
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
                            let origin = resolved
                                .get(*index)
                                .copied()
                                .flatten()
                                .map_or(MacroOrigin::Other, |it| {
                                    self.origin(it)
                                });
                            self.selects(entry, origin)
                        })
                        .map(|(index, _)| index)
                        .collect::<Vec<_>>();
                    if selected.is_empty() {
                        continue;
                    }

                    let expansions =
                        self.sema.expand_derive_macro(&meta).ok_or_else(
                            || ExpandemError::of_str("could not expand macro"),
                        )?;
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

                    let remaining = entries
                        .iter()
                        .enumerate()
                        .filter(|(index, _)| !selected.contains(index))
                        .map(|(_, entry)| entry.as_str())
                        .collect::<Vec<_>>();
                    let replacement = if remaining.is_empty() {
                        String::new()
                    }
                    else {
                        format!("#[derive({})]", remaining.join(", "))
                    };

                    edits.push(Edit {
                        range: attr.syntax().text_range(),
                        replacement,
                    });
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

                edits.push(Edit {
                    range: output_call.syntax().text_range(),
                    replacement: self.expand_selected_node(
                        krate,
                        &self
                            .sema
                            .expand_macro_call(&semantic_call)
                            .ok_or_else(|| {
                                ExpandemError::of_str(
                                    "could not expand macro call",
                                )
                            })?
                            .value,
                        self.next_level(depth)?,
                    )?,
                });
            }
        }

        fn is_selected_call(
            &self,
            call: &MacroCall,
        ) -> bool {
            return call
                .path()
                .map(|it| it.to_string())
                .map(|it| {
                    let origin = self
                        .sema
                        .resolve_macro_call(call)
                        .map(|mac| self.origin(mac))
                        .unwrap_or(MacroOrigin::Other);
                    self.selects(it.as_str(), origin)
                })
                .unwrap_or(false);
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
                _ => MacroOrigin::Other,
            };
        }

        fn selects(
            &self,
            path: &str,
            origin: MacroOrigin,
        ) -> bool {
            return match origin {
                MacroOrigin::Std => self.options.include_std,
                MacroOrigin::Core => self.options.include_core,
                _ => {
                    let mut cond = self.options.macros.is_empty()
                        || self.options.macros.contains(path)
                        || self
                            .options
                            .macros
                            .iter()
                            .filter(|selector| selector.ends_with('*'))
                            .any(|selector| macro_path_matches(selector, path));
                    if self.options.negate {
                        cond = !cond;
                    }
                    cond
                }
            };
        }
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

    fn missing_attributes(
        attributes: &[ast::Attr],
        expansion: &SyntaxNode,
    ) -> Vec<String> {
        let output_item = ast::Item::cast(expansion.clone())
            .or_else(|| expansion.descendants().find_map(ast::Item::cast));
        let mut output_attributes = output_item
            .into_iter()
            .flat_map(|item| item.attrs())
            .map(|attr| attribute_key(&attr))
            .collect::<Vec<_>>();

        attributes
            .iter()
            .filter_map(|attr| {
                let key = attribute_key(attr);
                if let Some(index) =
                    output_attributes.iter().position(|output| *output == key)
                {
                    output_attributes.remove(index);
                    None
                }
                else {
                    Some(attr.syntax().text().to_string())
                }
            })
            .collect()
    }

    fn attribute_key(attr: &ast::Attr) -> String {
        attr.syntax()
            .descendants_with_tokens()
            .filter_map(NodeOrToken::into_token)
            .filter(|token| !token.kind().is_trivia())
            .map(|token| token.text().to_string())
            .collect()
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
        DEFAULT_MAX_EXPANSION_DEPTH,
        Options,
        daemon,
    };
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    const HELP_PREFIX: &str = "\
expand Rust macros

usage:
";

    const HELP_SUFFIX: &str = concat!("\
arguments:
  <SOURCE>     source file to transform. omit when passing --file; every positional is then a macro.
  [MACROS]...  macro paths to expand; trailing `*` matches that path and trailing `**` also matches nested paths.
               do not include `!`. omit to expand all macros.

options:
  -f, --file <PATH>              source file to transform; repeatable. sources sharing a workspace load it once.
  -o, --out-dir <DIR>            write each result to DIR/<source path relative to the current directory>.
  -i, --in-place                 overwrite each source with its result; takes precedence over --out-dir.
                                 several sources require --out-dir or --in-place.
      --include-std              expand macros defined by the `std` crate.
      --include-core             expand macros defined by the `core` crate.
  -n, --negate                   treat MACROS as exclusions rather than inclusions.
      --skip-build-scripts       skip running build.rs scripts and proc macros.
      --skip-proc-macros         do not start the proc-macro server or expand proc macros.
      --proc-macro-srv <PATH>    path to rust-analyzer's proc-macro server.
  -x, --fix                      simplify branches, return blocks, parentheses, and paths.
      --max-depth <N>            maximum expansion depth.
  -d, --daemon                   keep the analysis in a background process, to make later runs faster.
                                 every run still rereads all inputs. the daemon runs until --stop-daemon,
                                 unless limited by the environment variables below.
      --stop-daemon              stop all background processes.
  -h, --help                     print help.

environment:
  EXPANDEM_DAEMON_IDLE_SECS      seconds without requests after which a daemon exits. default 0, never.
  EXPANDEM_DAEMON_MAX_REQUESTS   requests after which a daemon exits to free memory; the next run starts a new
                                 one and is slow. default 0, never.

  Version: ", env!("CARGO_PKG_VERSION"));

    fn help_text(bin_name: Option<&str>) -> String {
        let bin_name = bin_name.unwrap_or("expandem");
        format!(
            "{HELP_PREFIX} {bin_name} [OPTIONS] <SOURCE> [MACROS]...\n \
             {bin_name} [OPTIONS] (--file <SOURCE>)... [MACROS]...\n\n\
             {HELP_SUFFIX}"
        )
    }

    pub(super) fn parse(
        bin_name: Option<&str>,
        args: impl Iterator<Item = String>,
    ) -> Result<Action, (String, i32)> {
        let mut positionals = Vec::new();
        let mut this = Options {
            sources: Vec::new(),
            out_dir: None,
            in_place: false,
            macros: BTreeSet::new(),
            include_std: false,
            include_core: false,
            negate: false,
            skip_build_scripts: false,
            skip_proc_macros: false,
            fix: false,
            proc_macro_srv: None,
            max_depth: DEFAULT_MAX_EXPANSION_DEPTH,
            daemon: false,
        };

        let mut positional_only = false;
        let mut args = args.peekable();

        while let Some(arg) = args.next() {
            if positional_only || !arg.starts_with('-') || arg == "-" {
                positionals.push(arg);
                continue;
            }

            match arg.as_str() {
                "-h" | "--help" => return Err((help_text(bin_name), 0)),
                "--" => positional_only = true,
                "-i" | "--in-place" => this.in_place = true,
                "-d" | "--daemon" => this.daemon = true,
                "--stop-daemon" => return Ok(Action::StopDaemons),
                daemon::SERVE_FLAG => {
                    let val = args.next().ok_or_else(|| {
                        (format!("{arg} requires a value"), 2)
                    })?;
                    return Ok(Action::ServeDaemon(PathBuf::from(val)));
                }
                "-f" | "--file" => {
                    let val = args.next().ok_or_else(|| {
                        (format!("{arg} requires a value"), 2)
                    })?;
                    this.sources.push(PathBuf::from(val));
                }
                "-o" | "--out-dir" => {
                    let val = args.next().ok_or_else(|| {
                        (format!("{arg} requires a value"), 2)
                    })?;
                    this.out_dir = Some(PathBuf::from(val));
                }
                "--include-std" => this.include_std = true,
                "--include-core" => this.include_core = true,
                "-n" | "--negate" => this.negate = true,
                "--skip-build-scripts" => this.skip_build_scripts = true,
                "--skip-proc-macros" => this.skip_proc_macros = true,
                "-x" | "--fix" => this.fix = true,
                "--proc-macro-srv" => {
                    let val = args.next().ok_or_else(|| {
                        ("--proc-macro-srv requires a value".to_string(), 2)
                    })?;
                    this.proc_macro_srv = Some(PathBuf::from(val));
                }
                "--max-depth" => {
                    let val = args.next().ok_or_else(|| {
                        ("--max-depth requires a value".to_string(), 2)
                    })?;
                    this.max_depth = val
                        .parse()
                        .map(|it| match it {
                            0 => usize::MAX,
                            _ => it,
                        })
                        .map_err(|_| {
                            (
                                "--max-depth must be a non-negative integer"
                                    .to_string(),
                                2,
                            )
                        })?;
                }
                _ => return Err((format!("unexpected argument '{arg}'"), 2)),
            }
        }

        let mut positionals = positionals.into_iter();
        if this.sources.is_empty() {
            let source = positionals.next().ok_or_else(|| {
                (format!(
                    "the following required argument was not provided: <SOURCE>\n\n{}",
                    help_text(bin_name)
                ), 2)
            })?;
            this.sources.push(PathBuf::from(source));
        }
        this.macros.extend(positionals);

        if this.daemon {
            daemon::Limits::from_env().map_err(|it| (it, 2))?;
        }

        if this.sources.len() > 1 && !this.in_place && this.out_dir.is_none() {
            return Err((
                "several sources require --out-dir or --in-place".to_string(),
                2,
            ));
        }

        if let Some(bad) = this.macros.iter().find(|it| it.ends_with('!')) {
            return Err((
                format!("macro paths must not end with `!`: {bad}"),
                2,
            ));
        }

        return Ok(Action::Expand(this));
    }
}

mod output {
    use super::{
        ExpandemError,
        Options,
    };
    use std::fs;
    use std::path::{
        Component,
        Path,
        PathBuf,
    };

    pub(super) fn write(
        options: &Options,
        source: &Path,
        output: &str,
    ) -> Result<(), ExpandemError> {
        if options.in_place {
            return fs::write(source, output).map_err(ExpandemError::wrap);
        }
        let Some(dir) = &options.out_dir
        else {
            print!("{output}");
            return Ok(());
        };

        let destination =
            dir.join(relative_to_cwd(source).map_err(ExpandemError::wrap)?);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(ExpandemError::wrap)?;
        }
        return fs::write(destination, output).map_err(ExpandemError::wrap);
    }

    /// Sources outside the current directory keep their full path, so no
    /// destination escapes the output directory.
    fn relative_to_cwd(source: &Path) -> std::io::Result<PathBuf> {
        let source = fs::canonicalize(source)?;
        let cwd = fs::canonicalize(std::env::current_dir()?)?;
        return Ok(source
            .strip_prefix(&cwd)
            .unwrap_or(&source)
            .components()
            .filter(|it| matches!(it, Component::Normal(_)))
            .collect());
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
