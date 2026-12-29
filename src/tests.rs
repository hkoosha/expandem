#[cfg(test)]
mod tests {
    use crate::Source;
    use crate::format::drop_trailing_blanks;
    use crate::glob;
    use crate::internal::{
        Expansion,
        expand_file,
        macro_path_matches,
        remove_redundant_delimiters,
        simplify_path_prefixes,
        simplify_syntax,
        unwrap_literal_true_branches,
    };
    use ra_ap_ide::RootDatabase;
    use ra_ap_ide_db::base_db::SourceDatabase;
    use ra_ap_syntax::{
        AstNode,
        Edition,
        NodeOrToken,
        SourceFile,
        SyntaxNode,
        ast::{
            self,
            HasGenericArgs,
            HasName,
        },
    };
    use ra_ap_test_fixture::WithFixture;
    use ra_ap_vfs::FileId;
    use std::fs;
    use std::path::{
        Path,
        PathBuf,
    };

    fn parse(args: &[&str]) -> Result<crate::Options, clap::Error> {
        let args = [&["expandem"], args].concat();
        return crate::parse_options(args).map(|it| match it {
            crate::Action::Expand(options) => options,
            other => panic!("expected options, got {other:?}"),
        });
    }

    fn paths(options: &crate::Options) -> Vec<&Path> {
        return options.sources.iter().map(|it| it.path.as_path()).collect();
    }

    #[test]
    fn drops_trailing_blanks_except_in_literals_and_documentation() {
        let source = "/// kept  \n//! kept  \nfn f() { \t\n  \n    // gone  \n    \
                      /* gone \n */ \r\n    g(\"kept  \n\", r#\"kept \n\"#); // gone ";
        assert_eq!(
            drop_trailing_blanks(source),
            "/// kept  \n//! kept  \nfn f() {\n\n    // gone\n    \
             /* gone\n */\r\n    g(\"kept  \n\", r#\"kept \n\"#); // gone",
        );
        // Neither valid syntax nor terminated.
        assert_eq!(drop_trailing_blanks("} fn ( \n\"a \n"), "} fn (\n\"a \n");
        assert_eq!(drop_trailing_blanks("a  \n  "), "a\n");
    }

    #[test]
    fn file_flags_make_every_positional_a_macro() {
        let options =
            parse(&["-f", "a.rs", "--file", "b.rs", "-o", "out", "x::m"])
                .unwrap();
        assert_eq!(paths(&options), ["a.rs", "b.rs"].map(Path::new));
        assert_eq!(options.macros, ["x::m".to_owned()].into());

        let options = parse(&["-g", "src/main.rs", "x::m"]).unwrap();
        assert_eq!(paths(&options), ["src/main.rs"].map(Path::new));
        assert_eq!(options.macros, ["x::m".to_owned()].into());

        let options = parse(&["a.rs", "x::m"]).unwrap();
        assert_eq!(paths(&options), ["a.rs"].map(Path::new));
        assert_eq!(options.macros, ["x::m".to_owned()].into());
    }

    /// An empty directory, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let name = format!("expandem-{name}-{}", std::process::id());
            // Resolved, as the current directory may be compared to it.
            let dir =
                fs::canonicalize(std::env::temp_dir()).unwrap().join(name);
            _ = fs::remove_dir_all(&dir);
            fs::create_dir(&dir).unwrap();
            return TempDir(dir);
        }

        fn files(
            &self,
            paths: &[&str],
        ) {
            for path in paths {
                let path = self.0.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, "").unwrap();
            }
        }

        fn glob(
            &self,
            pattern: &str,
        ) -> Vec<String> {
            let pattern = format!("{}/{pattern}", self.0.display());
            return glob::expand(&pattern)
                .into_iter()
                .map(|it| {
                    let path = it.strip_prefix(&self.0).unwrap();
                    path.to_str().unwrap().to_owned()
                })
                .collect();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn globs_match_as_in_bash() {
        let dir = TempDir::new("globs");
        dir.files(&[
            "top.rs",
            "topxrs",
            "a/1.rs",
            "a/22.rs",
            "a/[1].rs",
            "a/.dot.rs",
            "a/b/c/3.rs",
            ".hidden/4.rs",
        ]);

        // A dot is literal, a directory is not a file.
        assert_eq!(dir.glob("*.rs"), ["top.rs"]);
        assert_eq!(dir.glob("*"), ["top.rs", "topxrs"]);
        assert_eq!(dir.glob("a/?.rs"), ["a/1.rs"]);
        assert_eq!(dir.glob("a/*?2*.rs"), ["a/22.rs"]);
        // Neither a class nor a brace expansion.
        assert_eq!(dir.glob("a/[1]*"), ["a/[1].rs"]);
        assert!(dir.glob("a/{1,22}.rs").is_empty());
        // Only `**` as a whole name recurses, also into no directory at all.
        assert_eq!(dir.glob("a/**/3.rs"), ["a/b/c/3.rs"]);
        assert_eq!(dir.glob("a/**/1.rs"), ["a/1.rs"]);
        assert!(dir.glob("a**3.rs").is_empty());
        assert_eq!(dir.glob("a/b/**"), ["a/b/c/3.rs"]);
        assert_eq!(
            dir.glob("**/**/*.rs"),
            ["a/1.rs", "a/22.rs", "a/[1].rs", "a/b/c/3.rs", "top.rs"],
        );
        // Names with a leading dot need one in the glob.
        assert_eq!(dir.glob("a/.*"), ["a/.dot.rs"]);
        assert_eq!(dir.glob(".h*/*.rs"), [".hidden/4.rs"]);
        assert!(dir.glob("*/").is_empty());
        assert!(dir.glob("*.rs/.").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn recursive_globs_do_not_follow_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new("symlinks");
        dir.files(&["a/1.rs", "a/b/2.rs"]);
        symlink(&dir.0, dir.0.join("a/b/loop")).unwrap();
        symlink("1.rs", dir.0.join("a/file.rs")).unwrap();

        assert_eq!(dir.glob("**/*.rs"), ["a/1.rs", "a/b/2.rs", "a/file.rs"]);
        assert_eq!(dir.glob("a/b/*/a/?.rs"), ["a/b/loop/a/1.rs"]);
    }

    #[test]
    fn globs_write_next_to_their_sources_or_below_the_output_directory() {
        let destination = |args: &[&str]| {
            let mut options = parse(args).unwrap();
            assert_eq!(options.sources.len(), 1);
            return options.sources.remove(0).destination.unwrap();
        };
        let main = Path::new("src/main.rs");
        assert_eq!(destination(&["-g", "src/m?in.rs"]), main);
        assert_eq!(destination(&["-g", "src/m?in.rs:"]), main);
        assert_eq!(
            destination(&["--glob", "src/m?in.rs:_exp"]),
            Path::new("src/main_exp.rs"),
        );
        assert_eq!(
            destination(&["-g", "src/m?in.rs", "-o", "out"]),
            Path::new("out/src/main.rs"),
        );
        assert_eq!(
            destination(&["-g", "./src/../src/m?in.rs:_exp", "-o", "out"]),
            Path::new("out/src/main_exp.rs"),
        );
        // Before the last extension, or at the end without one.
        assert_eq!(
            destination(&["-g", "tests/../LICENS?:.x"]),
            Path::new("tests/../LICENSE.x"),
        );

        for args in [["-g", "src/absent*.rs"], ["-g", "src/main.rs:a/b"]] {
            assert_eq!(parse(&args).unwrap_err().exit_code(), 2);
        }
    }

    #[test]
    fn globs_skip_the_results_of_other_sources() {
        let dir = TempDir::new("results");
        dir.files(&["a.b.rs", "a.b_exp.rs", "c.rs", "d_exp.rs"]);
        let source = |path: &str, destination: &str| Source {
            path: dir.0.join(path),
            destination: Some(dir.0.join(destination)),
        };
        let glob = format!("{}/*.rs", dir.0.display());

        let options = parse(&["-g", &format!("{glob}:_exp")]).unwrap();
        assert_eq!(
            options.sources,
            [
                source("a.b.rs", "a.b_exp.rs"),
                source("c.rs", "c_exp.rs"),
                source("d_exp.rs", "d_exp_exp.rs"),
            ],
        );
        // Without a suffix, nothing is the result of another source. A file
        // that two globs match is expanded once.
        let options = parse(&["-g", &glob, "-g", &glob]).unwrap();
        assert_eq!(options.sources.len(), 4);
    }

    #[test]
    fn last_of_timed_and_no_timed_wins() {
        let timed = |args: &[&str]| parse(args).unwrap().timed;
        assert!(!timed(&["a.rs"]));
        assert!(timed(&["a.rs", "-t"]));
        assert!(!timed(&["a.rs", "--timed", "--no-timed"]));
        assert!(timed(&["a.rs", "--no-timed", "--timed"]));
    }

    #[test]
    fn last_of_with_and_without_wins() {
        let included = |args: &[&str]| {
            let it = parse(&[&["a.rs"], args].concat()).unwrap();
            return [it.with_std, it.with_core, it.with_alloc];
        };
        let all = ["--with-std", "--with-core", "--with-alloc"];
        assert_eq!(included(&[]), [false; 3]);
        assert_eq!(included(&all), [true; 3]);

        let excludes = ["--without-std", "--without-core", "--without-alloc"];
        for (index, (include, exclude)) in
            all.into_iter().zip(excludes).enumerate()
        {
            let only = std::array::from_fn(|it| it == index);
            assert_eq!(included(&[exclude]), [false; 3]);
            assert_eq!(included(&[include, exclude]), [false; 3]);
            assert_eq!(included(&[exclude, include]), only);
            assert_eq!(included(&[include, exclude, include]), only);
            assert_eq!(included(&[exclude, include, exclude]), [false; 3]);

            // The others stay included.
            let others = std::array::from_fn(|it| it != index);
            assert_eq!(included(&[&all[..], &[exclude]].concat()), others);
        }
    }

    #[test]
    fn autocomplete_excludes_other_options() {
        let parse = |args: &[&str]| {
            crate::parse_options([&["expandem"], args].concat())
        };
        let script = parse(&["--autocomplete", "bash"]).unwrap();
        assert!(
            matches!(&script, crate::Action::Autocomplete(it) if it.contains("--glob")),
            "{script:?}",
        );
        for args in [
            ["--autocomplete", "bash", "--fix"].as_slice(),
            &["--autocomplete", "bash", "-f", "a.rs"],
            &["--autocomplete", "bash", "a.rs"],
            &["--autocomplete", "bash", "--daemon-stop"],
            &["--autocomplete", "nonsense"],
            &["--autocomplete"],
        ] {
            assert_eq!(parse(args).unwrap_err().exit_code(), 2, "{args:?}");
        }
    }

    #[test]
    fn zero_max_depth_means_no_limit() {
        let depth = |args| parse(args).map(|it| it.max_depth);
        assert_eq!(depth(&["a.rs"]).unwrap(), 128);
        assert_eq!(depth(&["a.rs", "--max-depth", "3"]).unwrap(), 3);
        assert_eq!(depth(&["a.rs", "--max-depth", "0"]).unwrap(), usize::MAX);
        assert_eq!(
            depth(&["a.rs", "--max-depth", "x"])
                .unwrap_err()
                .exit_code(),
            2
        );
    }

    #[test]
    fn several_sources_require_a_destination() {
        let error = parse(&["-f", "a.rs", "-f", "b.rs"]).unwrap_err();
        assert_eq!(error.exit_code(), 2);
        assert!(parse(&["-f", "a.rs", "-f", "b.rs", "-i"]).is_ok());
        assert!(parse(&["-f", "a.rs", "-f", "b.rs", "-o", "out"]).is_ok());
        assert!(parse(&["-f", "a.rs"]).is_ok());
    }

    #[test]
    fn rejects_conflicting_options() {
        for args in [
            ["-f", "a.rs", "-i", "-o", "out"].as_slice(),
            &["-g", "src/main.rs", "-o", "out", "-i"],
            &["a.rs", "--in-place", "--out-dir", "out"],
            &["-f", "a.rs", "-g", "src/main.rs"],
            &["--glob", "src/main.rs", "--file", "a.rs"],
            &["a.rs", "-d", "--daemon-ignore"],
            &["a.rs", "--daemon-ignore", "--daemon"],
            &["-d", "--daemon-stop"],
            &["--daemon-stop", "-d"],
            &["--daemon-ignore", "--daemon-stop"],
            &["--daemon-stop", "--daemon-ignore"],
        ] {
            let error = parse(args).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{args:?}: {error}",
            );
        }

        assert!(!parse(&["a.rs", "--daemon-ignore"]).unwrap().daemon);
        let action =
            crate::parse_options(["expandem", "--daemon-stop"]).unwrap();
        assert!(matches!(action, crate::Action::StopDaemons));
    }

    fn unwrap_true_branches(source: &str) -> String {
        return unwrap_literal_true_branches(source.to_owned());
    }

    #[test]
    fn matches_exact_macro_paths() {
        assert!(macro_path_matches(
            "crate::module::mac",
            "crate::module::mac"
        ));
        assert!(!macro_path_matches(
            "crate::module::mac",
            "crate::module::other"
        ));
    }

    #[test]
    fn single_wildcard_matches_only_macros_directly_on_path() {
        assert!(macro_path_matches("crate::module::*", "crate::module::mac"));
        assert!(!macro_path_matches(
            "crate::module::*",
            "crate::module::nested::mac",
        ));
        assert!(!macro_path_matches("crate::module::*", "crate::module"));
        assert!(!macro_path_matches(
            "crate::module::*",
            "crate::modules::mac"
        ));
        assert!(macro_path_matches("*", "mac"));
        assert!(!macro_path_matches("*", "module::mac"));
    }

    #[test]
    fn double_wildcard_matches_macros_on_or_below_path() {
        assert!(macro_path_matches(
            "crate::module::**",
            "crate::module::mac"
        ));
        assert!(macro_path_matches(
            "crate::module::**",
            "crate::module::nested::mac",
        ));
        assert!(!macro_path_matches("crate::module::**", "crate::module"));
        assert!(!macro_path_matches(
            "crate::module::**",
            "crate::modules::mac"
        ));
        assert!(macro_path_matches("**", "mac"));
        assert!(macro_path_matches("**", "module::mac"));
    }

    #[test]
    fn wildcard_is_special_only_as_the_last_path_element() {
        assert!(!macro_path_matches("crate::*::mac", "crate::module::mac"));
        assert!(!macro_path_matches("crate::mod*", "crate::module"));
    }

    #[test]
    fn simplifies_literal_true_in_expression_positions() {
        let source = r#"const _: () = {
    struct Value;
    impl Value {
        fn result() -> Option<u32> {
            return if true {
                Some(if true { 1 } else { 2 })
            } else {
                if true { None } else { unreachable!() }
            };
        }
    }
};

const NUMBER: u32 = if true { 3 } else { 4 };

fn main() {
    let number = if true { 5 } else { 6 };
    consume(if true { number } else { 7 });
    let closure = || if true { 8 } else { 9 };
    let sum = 10 + if true { 11 } else { 12 };
    if true { consume(sum); }
}
"#;
        let output = unwrap_true_branches(source);
        let parsed = SourceFile::parse(&output, Edition::CURRENT);

        assert!(parsed.errors().is_empty(), "{output}");
        assert!(
            !parsed
                .tree()
                .syntax()
                .descendants()
                .any(|node| { ast::IfExpr::can_cast(node.kind()) })
        );
    }

    #[test]
    fn preserves_selected_block_scope() {
        let source = r#"fn main() {
    let value = 1;
    if true {
        let value = 2;
        consume(value);
    } else {
        discarded();
    }
    consume(value);
}
"#;
        let output = unwrap_true_branches(source);
        let parsed = SourceFile::parse(&output, Edition::CURRENT);
        assert!(parsed.errors().is_empty(), "{output}");
        let function = parsed
            .tree()
            .syntax()
            .descendants()
            .find_map(ast::Fn::cast)
            .unwrap();
        let statements = function.body().unwrap().stmt_list().unwrap();
        let declarations = statements
            .syntax()
            .children()
            .filter_map(ast::LetStmt::cast)
            .count();
        let selected = statements
            .syntax()
            .descendants()
            .find_map(ast::BlockExpr::cast)
            .unwrap();

        assert_eq!(declarations, 1);
        assert!(selected.stmt_list().unwrap().statements().any(|statement| {
            ast::LetStmt::can_cast(statement.syntax().kind())
        }));
    }

    #[test]
    fn preserves_outer_condition_when_simplifying_else_if() {
        let source = r#"fn value(condition: bool) -> u32 {
    if condition {
        1
    } else if true {
        2
    } else {
        3
    }
}
"#;
        let output = unwrap_true_branches(source);
        let parsed = SourceFile::parse(&output, Edition::CURRENT);
        assert!(parsed.errors().is_empty(), "{output}");
        let conditions = parsed
            .tree()
            .syntax()
            .descendants()
            .filter_map(ast::IfExpr::cast)
            .collect::<Vec<_>>();

        assert_eq!(conditions.len(), 1);
        assert!(matches!(
            conditions[0].condition(),
            Some(ast::Expr::PathExpr(_))
        ));
        assert!(ast::BlockExpr::can_cast(
            conditions[0].else_branch().unwrap().syntax().kind()
        ));
    }

    #[test]
    fn preserves_attributes_on_selected_branches() {
        use ast::HasAttrs;

        let source = r#"fn main() {
    #[cfg(feature = "selected")]
    if true { selected(); } else { discarded(); }
}
"#;
        let output = unwrap_true_branches(source);
        let parsed = SourceFile::parse(&output, Edition::CURRENT);
        assert!(parsed.errors().is_empty(), "{output}");
        let selected = parsed
            .tree()
            .syntax()
            .descendants()
            .filter_map(ast::BlockExpr::cast)
            .find(|block| block.attrs().next().is_some())
            .unwrap();

        assert_eq!(selected.attrs().count(), 1);
    }

    #[test]
    fn leaves_non_literal_true_conditions_unchanged() {
        let source = r#"fn value(condition: bool) -> i32 {
    if condition {
        1
    } else if false {
        2
    } else {
        3
    }
}
"#;

        assert_eq!(unwrap_true_branches(source), source);
    }

    fn syntax_shape(
        node: &SyntaxNode,
        shape: &mut Vec<String>,
    ) {
        let parenthesized = ast::ParenExpr::can_cast(node.kind())
            || ast::ParenType::can_cast(node.kind());
        if !parenthesized {
            shape.push(format!("{:?}", node.kind()));
        }
        for element in node.children_with_tokens() {
            match element {
                NodeOrToken::Node(child) => syntax_shape(&child, shape),
                NodeOrToken::Token(token) if !token.kind().is_trivia() => {
                    if !parenthesized || !matches!(token.text(), "(" | ")") {
                        shape.push(token.text().to_owned());
                    }
                }
                _ => {}
            }
        }
        if !parenthesized {
            shape.push("end".to_owned());
        }
    }

    #[test]
    fn removes_redundant_parentheses_without_changing_expression_structure() {
        let source = r#"struct Callable { invoke: fn() -> i32 }
fn value(x: i32, y: i32, p: &i32, callable: Callable) {
    let _ = (((x)));
    let _ = (x * y) + 1;
    let _ = x - (y - 1);
    let _ = ((x + 1)) * y;
    let _ = (x as u32) < (y as u32);
    let _ = (x..y).contains(&2);
    let _ = (|| x)();
    let _ = (callable.invoke)();
    let _ = x/(*p);
    let _ = (x)as u32;
    let _ = (x,);
    if(x > 0) { consume(x); }
}
"#;
        let output = remove_redundant_delimiters(source.to_owned());
        let original = SourceFile::parse(source, Edition::CURRENT);
        let parsed = SourceFile::parse(&output, Edition::CURRENT);
        assert!(original.errors().is_empty(), "{source}");
        assert!(parsed.errors().is_empty(), "{output}");
        let mut before = Vec::new();
        let mut after = Vec::new();
        syntax_shape(original.tree().syntax(), &mut before);
        syntax_shape(parsed.tree().syntax(), &mut after);
        assert_eq!(before, after);
        for parens in parsed
            .tree()
            .syntax()
            .descendants()
            .filter_map(ast::ParenExpr::cast)
        {
            assert!(parens.expr().unwrap().needs_parens_in_place_of(
                &parens.syntax().parent().unwrap(),
                parens.syntax(),
            ));
        }
    }

    #[test]
    fn removes_type_parentheses_but_preserves_trait_object_bounds() {
        let source =
            "type Plain = (((u32))); type Object = &((dyn Trait + Send));";
        let output = remove_redundant_delimiters(source.to_owned());
        let original = SourceFile::parse(source, Edition::CURRENT);
        let parsed = SourceFile::parse(&output, Edition::CURRENT);
        assert!(parsed.errors().is_empty(), "{output}");
        let mut before = Vec::new();
        let mut after = Vec::new();
        syntax_shape(original.tree().syntax(), &mut before);
        syntax_shape(parsed.tree().syntax(), &mut after);
        assert_eq!(before, after);
        for parens in parsed
            .tree()
            .syntax()
            .descendants()
            .filter_map(ast::ParenType::cast)
        {
            assert!(
                parens
                    .ty()
                    .unwrap()
                    .needs_parens_in(&parens.syntax().parent().unwrap())
            );
        }
    }

    #[test]
    fn retains_attributes_and_comments_during_parentheses_cleanup() {
        let source = r#"fn value() {
    let _ = #[cfg(any())] (1 + 2);
    let _ = (/* keep this */ 3);
    example!((untouched));
}
"#;
        let output = remove_redundant_delimiters(source.to_owned());
        let original = SourceFile::parse(source, Edition::CURRENT);
        let parsed = SourceFile::parse(&output, Edition::CURRENT);
        assert!(parsed.errors().is_empty(), "{output}");
        let original_comments = original
            .tree()
            .syntax()
            .descendants_with_tokens()
            .filter(|token| token.kind() == ra_ap_syntax::SyntaxKind::COMMENT)
            .map(|token| token.to_string())
            .collect::<Vec<_>>();
        let comments = parsed
            .tree()
            .syntax()
            .descendants_with_tokens()
            .filter(|token| token.kind() == ra_ap_syntax::SyntaxKind::COMMENT)
            .map(|token| token.to_string())
            .collect::<Vec<_>>();
        assert_eq!(comments, original_comments);
        let mut before = Vec::new();
        let mut after = Vec::new();
        syntax_shape(original.tree().syntax(), &mut before);
        syntax_shape(parsed.tree().syntax(), &mut after);
        assert_eq!(before, after);
    }

    #[test]
    fn removes_redundant_return_blocks() {
        let source = r#"struct Counter(core::num::Wrapping<u32>);
impl Counter {
    fn try_map(value: u32) -> Result<Self, u32> {
        return{Ok(Self(core::num::Wrapping(value)))};
    }
}
fn nested(value: u32) -> u32 { return{{(value)}}; }
fn commented(value: u32) -> u32 {
    return{/* before */value/* after */};
}
"#;
        let output = simplify_syntax(source.to_owned());
        let parsed = SourceFile::parse(&output, Edition::CURRENT);
        assert!(parsed.errors().is_empty(), "{output}");
        let expressions = parsed
            .tree()
            .syntax()
            .descendants()
            .filter_map(ast::ReturnExpr::cast)
            .map(|expr| expr.expr().unwrap())
            .collect::<Vec<_>>();
        assert!(matches!(expressions[0], ast::Expr::CallExpr(_)));
        assert!(matches!(expressions[1], ast::Expr::PathExpr(_)));
        assert!(matches!(expressions[2], ast::Expr::PathExpr(_)));
        let comments = parsed
            .tree()
            .syntax()
            .descendants_with_tokens()
            .filter(|token| token.kind() == ra_ap_syntax::SyntaxKind::COMMENT)
            .map(|token| token.to_string())
            .collect::<Vec<_>>();
        assert_eq!(comments, ["/* before */", "/* after */"]);
        assert_eq!(simplify_syntax(output.clone()), output);
    }

    #[test]
    fn preserves_required_return_blocks() {
        let source = r#"fn statements(value: u32) -> u32 {
    return { let value = value + 1; value };
}
fn items() -> u32 { return { const VALUE: u32 = 1; VALUE }; }
fn unit() { return { consume(); }; }
fn empty() { return {}; }
fn unsafe_value(pointer: *const u32) -> u32 { return unsafe { *pointer }; }
fn constant() -> u32 { return const { 1 }; }
fn future() -> impl Future<Output = u32> { return async move { 1 }; }
fn fallible() -> Result<u32, ()> { return try { operation()? }; }
fn labeled() -> u32 { return 'value: { break 'value 1 }; }
fn outer() -> u32 { return { #[allow(unused)] { 1 } }; }
fn inner() -> u32 { return { { #![allow(unused)] 1 } }; }
fn documented() -> u32 { return { { //! keep scope
    1 } }; }
fn attributed_tail() -> u32 { return { #[allow(unused)] 1 }; }
fn operand(value: u32) -> u32 { return { value } + 1; }
fn unexpanded() { example!(return { untouched }); }
"#;
        let output = simplify_syntax(source.to_owned());
        let original = SourceFile::parse(source, Edition::CURRENT);
        let parsed = SourceFile::parse(&output, Edition::CURRENT);
        assert!(
            original.errors().is_empty(),
            "{:?}\n{source}",
            original.errors(),
        );
        assert!(parsed.errors().is_empty(), "{output}");
        let mut before = Vec::new();
        let mut after = Vec::new();
        syntax_shape(original.tree().syntax(), &mut before);
        syntax_shape(parsed.tree().syntax(), &mut after);
        assert_eq!(before, after);
    }

    #[test]
    fn combines_parentheses_and_literal_branch_cleanup() {
        let source =
            "fn value() -> u32 { return (if ((true)) { ((1)) } else { 2 }); }";
        let output = simplify_syntax(source.to_owned());
        let parsed = SourceFile::parse(&output, Edition::CURRENT);
        assert!(parsed.errors().is_empty(), "{output}");
        assert!(!parsed.tree().syntax().descendants().any(|node| {
            ast::IfExpr::can_cast(node.kind())
                || ast::ParenExpr::can_cast(node.kind())
        }));
        let returned = parsed
            .tree()
            .syntax()
            .descendants()
            .find_map(ast::ReturnExpr::cast)
            .unwrap();
        assert!(matches!(returned.expr(), Some(ast::Expr::Literal(_))));
    }

    /// Runs the `--fix` cleanup on `source` as the single file of a crate.
    fn fixed(source: &str) -> String {
        let (mut db, files) = RootDatabase::with_many_files(&format!(
            "//- /main.rs crate:main\n{source}"
        ));
        let file_id = files[0].file_id(&db);
        let source = db.file_text(file_id).text(&db).to_string();
        return shorten_paths(&mut db, file_id, simplify_syntax(source));
    }

    fn shorten_paths(
        db: &mut RootDatabase,
        file_id: FileId,
        output: String,
    ) -> String {
        let expansion = Expansion {
            output,
            ..Expansion::default()
        };
        let mut files = [(file_id, expansion)];
        simplify_path_prefixes(db, &mut files);
        let [(_, expansion)] = files;
        return expansion.output;
    }

    struct Unparenthesize;

    impl syn::visit_mut::VisitMut for Unparenthesize {
        fn visit_expr_mut(
            &mut self,
            expr: &mut syn::Expr,
        ) {
            while let syn::Expr::Paren(parens) = expr {
                *expr = (*parens.expr).clone();
            }
            syn::visit_mut::visit_expr_mut(self, expr);
        }

        fn visit_type_mut(
            &mut self,
            ty: &mut syn::Type,
        ) {
            while let syn::Type::Paren(parens) = ty {
                *ty = (*parens.elem).clone();
            }
            syn::visit_mut::visit_type_mut(self, ty);
        }
    }

    fn syn_ast(source: &str) -> syn::File {
        use syn::visit_mut::VisitMut;

        let mut file = syn::parse_file(source)
            .unwrap_or_else(|error| panic!("{error}\n{source}"));
        Unparenthesize.visit_file_mut(&mut file);
        return file;
    }

    fn assert_fix_preserves_syntax(source: &str) -> String {
        let output = fixed(source);
        assert!(
            syn_ast(source) == syn_ast(&output),
            "{source}\n=>\n{output}"
        );
        return output;
    }

    #[test]
    fn keeps_parentheses_around_block_like_callees_at_statement_start() {
        let cases = [
            "fn tail(x: u8) -> bool { ({ use super::*; f })(x) }",
            "fn ret(x: u8) -> bool { return ({ use super::*; f })(x); }",
            "fn init(x: u8) { let y = ({ use super::*; f })(x); }",
            "fn cond(x: u8) { if !(({ use super::*; f })(x)) { return; } }",
            "fn branch(c: bool, x: u8) -> bool { (if c { f } else { g })(x) }",
            "fn arm(m: u8, x: u8) -> bool { (match m { _ => f })(x) }",
            "fn closure(x: u8) -> u8 { (|v| v)(x) }",
            "fn method(s: &str) { ({ s }).len(); }",
            "fn stmt(x: u8) { (unsafe { f })(x); (loop { break f })(x); }",
            "fn nested(s: &str) { ({ s }.len()); (m! { f })(1); }",
            "fn field(t: (u8,)) -> u8 { ({ t }).0 }",
            "fn index(v: [u8; 1]) -> u8 { ({ v })[0] }",
            "fn binary(a: u8) -> u8 { ({ a }) - 1 }",
            "fn cast(a: u8) -> u32 { ({ a }) as u32 }",
            "fn in_arm(m: u8, x: u8) -> bool { match m { _ => ({ f })(x) } }",
            "fn callees(a: u8, b: u8) { (a + b)(1); (a..b)(1); (a = b)(1); }",
            "fn cast_callee(x: u8) -> bool { (f as fn(u8) -> bool)(x) }",
            "fn sum(a: u8, b: u8) -> u8 { (a + b).f() }",
        ];
        for source in cases {
            assert_fix_preserves_syntax(source);
        }
    }

    #[test]
    fn removes_redundant_parentheses_away_from_statement_start() {
        let output = assert_fix_preserves_syntax(
            "fn plain(b: u8) { let a = (b); let c = ({ b }).f(); }",
        );
        assert!(output.contains("let a = b;"), "{output}");
        assert!(output.contains("let c = { b }.f();"), "{output}");
    }

    fn simplified_paths(fixture: &str) -> SourceFile {
        let (mut db, files) = RootDatabase::with_many_files(fixture);
        let file_id = files[0].file_id(&db);
        let source = db.file_text(file_id).text(&db).to_string();
        let output = shorten_paths(&mut db, file_id, source);
        let parsed = SourceFile::parse(&output, Edition::CURRENT);
        assert!(parsed.errors().is_empty(), "{output}");
        return parsed.tree();
    }

    fn return_path(
        file: &SourceFile,
        name: &str,
    ) -> ast::Path {
        let function = file
            .syntax()
            .descendants()
            .filter_map(ast::Fn::cast)
            .find(|function| {
                function.name().is_some_and(|it| it.text() == name)
            })
            .unwrap();
        return function
            .ret_type()
            .unwrap()
            .syntax()
            .descendants()
            .find_map(ast::Path::cast)
            .unwrap();
    }

    #[test]
    fn shortens_resolved_paths_without_rewriting_imports_into_self_imports() {
        let file = simplified_paths(
            r#"
//- /main.rs crate:main deps:helper
use ::helper::types::Item;
fn item() -> ::helper::types::Item { return::helper::types::Item; }
//- /helper.rs crate:helper
pub mod types { pub struct Item; }
"#,
        );
        assert!(return_path(&file, "item").as_single_name_ref().is_some());
        let import = file
            .syntax()
            .descendants()
            .find_map(ast::Use::cast)
            .unwrap();
        let path = import
            .syntax()
            .descendants()
            .find_map(ast::Path::cast)
            .unwrap();
        assert_eq!(path.segments().count(), 3);
        assert!(path.first_segment().unwrap().coloncolon_token().is_none());
    }

    #[test]
    fn retains_absolute_paths_when_a_local_module_shadows_the_dependency() {
        let file = simplified_paths(
            r#"
//- /main.rs crate:main deps:helper
mod helper { pub mod types { pub struct Item; } }
fn item() -> ::helper::types::Item { ::helper::types::Item }
//- /helper.rs crate:helper
pub mod types { pub struct Item; }
"#,
        );
        let path = return_path(&file, "item");
        assert!(path.first_segment().unwrap().coloncolon_token().is_some());
        assert_eq!(path.segments().count(), 3);
    }

    #[test]
    fn does_not_shorten_paths_to_shadowing_type_parameters() {
        let file = simplified_paths(
            r#"
//- /main.rs crate:main deps:helper
use helper::types::Item;
fn item<Item>() -> ::helper::types::Item { ::helper::types::Item }
//- /helper.rs crate:helper
pub mod types { pub struct Item; }
"#,
        );
        let path = return_path(&file, "item");
        assert_eq!(path.segments().count(), 3);
        assert!(path.first_segment().unwrap().coloncolon_token().is_none());
    }

    #[test]
    fn retains_generic_arguments_in_qualified_associated_paths() {
        let file = simplified_paths(
            r#"
//- /main.rs crate:main deps:helper
use helper::Container;
fn value() -> u8 { ::helper::Container::<u8>::ID }
//- /helper.rs crate:helper
pub struct Container<T>(T);
impl<T> Container<T> { pub const ID: u8 = 1; }
"#,
        );
        let function =
            file.syntax().descendants().find_map(ast::Fn::cast).unwrap();
        let expression = function.body().unwrap().tail_expr().unwrap();
        let ast::Expr::PathExpr(expression) = expression
        else {
            panic!("expected associated path");
        };
        let path = expression.path().unwrap();
        assert_eq!(path.segments().count(), 2);
        assert!(path.first_segment().unwrap().generic_arg_list().is_some());
    }

    #[test]
    fn keeps_unresolved_path_prefixes() {
        let file = simplified_paths("fn item() -> ::missing::Item { loop {} }");
        let path = return_path(&file, "item");
        assert!(path.first_segment().unwrap().coloncolon_token().is_some());
        assert_eq!(path.segments().count(), 2);
    }

    #[test]
    fn expands_selected_entries_of_a_derive_list() {
        let (db, files) = RootDatabase::with_many_files(
            r#"
//- proc_macros: derive_identity
//- minicore: derive, clone, copy
//- /main.rs crate:main
#[derive(Clone, proc_macros::DeriveIdentity, Copy)]
struct Unit;
"#,
        );
        let options = parse(&["main.rs"]).unwrap();
        let output = expand_file(&db, files[0].file_id(&db), &options)
            .unwrap()
            .output;

        assert!(
            output.starts_with("#[derive(Clone, Copy)]\nstruct Unit;\n"),
            "{output}"
        );
        assert!(!output.contains("DeriveIdentity"), "{output}");
        assert_eq!(output.matches("struct Unit").count(), 2, "{output}");
    }

    fn expanded(
        fixture: &str,
        macros: &[&str],
    ) -> String {
        let (mut db, files) = RootDatabase::with_many_files(fixture);
        db.enable_proc_attr_macros();
        let options = parse(&[&["main.rs"], macros].concat()).unwrap();
        return expand_file(&db, files[0].file_id(&db), &options)
            .unwrap()
            .output;
    }

    #[test]
    fn selects_imported_macros_by_dependency_path() {
        let fixture = r#"
//- /main.rs crate:main deps:facade,other
use facade::{nested::deep, reexported, top as renamed};
use other::unrelated;
renamed!();
reexported!();
deep!();
unrelated!();
//- /facade.rs crate:facade deps:helper
pub use helper::reexported;
#[macro_export]
macro_rules! top { () => { struct Top; } }
pub mod nested {
    pub use crate::hidden_deep as deep;
    pub use super::nested as cycle;
}
#[macro_export]
macro_rules! hidden_deep { () => { struct Deep; } }
//- /helper.rs crate:helper
#[macro_export]
macro_rules! reexported { () => { struct Reexported; } }
//- /other.rs crate:other
#[macro_export]
macro_rules! unrelated { () => { struct Unrelated; } }
"#;
        let selects = |selectors: &[&str]| {
            let output = expanded(fixture, selectors);
            return ["Top", "Reexported", "Deep", "Unrelated"]
                .into_iter()
                .filter(|it| output.contains(&format!("struct {it};")))
                .collect::<Vec<_>>();
        };

        assert_eq!(selects(&["facade::**"]), ["Top", "Reexported", "Deep"]);
        assert_eq!(selects(&["::facade::top"]), ["Top"]);
        assert_eq!(selects(&["facade::reexported"]), ["Reexported"]);
        assert_eq!(selects(&["facade::nested::*"]), ["Deep"]);
        assert_eq!(selects(&["facade::nested::deep"]), ["Deep"]);
        assert_eq!(selects(&["renamed"]), ["Top"]);
        assert_eq!(selects(&["-n", "facade::**"]), ["Unrelated"]);
        assert!(selects(&["facade::missing", "missing::**"]).is_empty());
    }

    #[test]
    fn private_imports_of_a_dependency_are_not_on_its_path() {
        let output = expanded(
            r#"
//- /main.rs crate:main deps:facade,helper
use helper::imported;
imported!();
//- /facade.rs crate:facade deps:helper
use helper::imported;
//- /helper.rs crate:helper
#[macro_export]
macro_rules! imported { () => { struct Imported; } }
"#,
            &["facade::**", "facade::imported"],
        );
        assert!(output.contains("imported!();"), "{output}");
    }

    #[test]
    fn local_wildcard_selects_local_macros_only() {
        let output = expanded(
            r#"
//- /main.rs crate:main deps:helper
use helper::imported;
mod inner {
    macro_rules! local { () => { struct Local; } }
    pub(crate) use local;
}
use inner::local;
local!();
imported!();
//- /helper.rs crate:helper
#[macro_export]
macro_rules! imported { () => { struct Imported; } }
"#,
            &["crate::**"],
        );
        assert!(output.contains("\nstruct Local;"), "{output}");
        assert!(output.contains("imported!();"), "{output}");
    }

    #[test]
    fn selects_imported_procedural_macros_by_dependency_path() {
        let output = expanded(
            r#"
//- proc_macros: identity, derive_identity
//- minicore: derive
//- /main.rs crate:main
use proc_macros::{DeriveIdentity, identity};
#[identity]
struct Attribute;
#[derive(DeriveIdentity)]
struct Derive;
"#,
            &["proc_macros::**"],
        );
        assert!(!output.contains("#["), "{output}");
        assert_eq!(output.matches("struct Derive").count(), 2, "{output}");
    }

    #[test]
    fn drops_attributes_removed_by_an_attribute_macro() {
        // `input_replace` replaces the item with its argument.
        let output = expanded(
            r#"
//- proc_macros: identity, input_replace
//- minicore: derive, clone
//- /main.rs crate:main
#[proc_macros::input_replace(struct Unit;)]
#[proc_macros::identity]
#[derive(Clone)]
#[cfg_attr(all(), derive(Clone))]
struct Unit;
"#,
            &["proc_macros::input_replace"],
        );
        assert_eq!(output.trim(), "struct Unit;");
    }

    #[test]
    fn keeps_attributes_an_attribute_macro_does_not_see() {
        let fixture = r#"
//- proc_macros: input_replace
//- minicore: derive, clone, copy
//- /main.rs crate:main
#[derive(Clone)]
#[cfg_attr(all(), derive(Copy))]
#[proc_macros::input_replace(struct Unit;)]
#[cfg(not(absent))]
#[cfg_attr(absent, derive(Clone))]
struct Unit;
"#;
        let kept = "#[derive(Clone)]\n#[derive(Copy)]\n#[cfg(not(absent))]\n\
                    #[cfg_attr(absent, derive(Clone))]\nstruct Unit;";
        let selector = "proc_macros::input_replace";
        assert_eq!(expanded(fixture, &[selector]).trim(), kept);
        assert_eq!(expanded(fixture, &[selector, "--with-core"]).trim(), kept,);
    }

    #[test]
    fn keeps_attributes_passed_on_by_an_attribute_macro_once() {
        let output = expanded(
            r#"
//- proc_macros: identity, input_replace
//- minicore: derive, clone
//- /main.rs crate:main
#[proc_macros::identity]
#[proc_macros::input_replace()]
#[cfg_attr(all(), derive(Clone))]
struct Unit;
"#,
            &["proc_macros::identity"],
        );
        assert_eq!(output.matches("input_replace").count(), 1, "{output}");
        assert_eq!(output.matches("derive(Clone)").count(), 1, "{output}");
    }

    #[test]
    fn expands_attribute_macros_that_a_condition_adds() {
        let fixture = r#"
//- proc_macros: identity, input_replace, derive_identity
//- minicore: derive, clone, copy
//- /main.rs crate:main cfg:test
#[cfg_attr(test, proc_macros::input_replace(struct Replaced;))]
struct Simple;
#[cfg_attr(not(test), proc_macros::input_replace(struct Wrong;))]
struct Inactive;
#[cfg_attr(test, allow(before), derive(Clone), proc_macros::identity, allow(after))]
#[cfg_attr(all(), cfg_attr(test, proc_macros::identity), cfg_attr(absent, allow(absent)))]
struct Mixed;
#[cfg_attr(test, allow(kept))]
struct NoMacro;
macro_rules! generate { () => {
    #[cfg_attr(test, proc_macros::input_replace(struct Generated;))]
    struct Original;
} }
generate!();
#[cfg_attr(test, allow(kept), derive(Clone, proc_macros::DeriveIdentity, Copy))]
struct Derive;
#[cfg_attr(not(test), derive(proc_macros::DeriveIdentity))]
struct InactiveDerive;
"#;
        let output = expanded(fixture, &["proc_macros::**", "generate"]);
        let lines = output.lines().map(str::trim).collect::<Vec<_>>();
        assert_eq!(
            lines,
            [
                "struct Replaced;",
                "#[cfg_attr(not(test), proc_macros::input_replace(struct Wrong;))]",
                "struct Inactive;",
                "#[derive(Clone)]",
                "#[cfg_attr(absent, allow(absent))]",
                "#[allow(before)]",
                "#[allow(after)]",
                "struct Mixed;",
                "#[cfg_attr(test, allow(kept))]",
                "struct NoMacro;",
                "macro_rules! generate { () => {",
                "#[cfg_attr(test, proc_macros::input_replace(struct Generated;))]",
                "struct Original;",
                "} }",
                "struct Generated;",
                "#[allow(kept)]",
                "#[derive(Clone, Copy)]",
                "struct Derive;",
                "#[allow(kept)]",
                "struct Derive;",
                "#[cfg_attr(not(test), derive(proc_macros::DeriveIdentity))]",
                "struct InactiveDerive;",
            ],
            "{output}",
        );

        // The macro decides, not `cfg_attr`, which is one of `core`.
        let output = expanded(fixture, &["generate"]);
        assert!(output.contains("struct Simple;"), "{output}");
        assert_eq!(output.matches("struct Derive;").count(), 1, "{output}");
    }

    #[test]
    fn expands_macros_of_alloc_only_on_request() {
        let fixture = r#"
//- /main.rs crate:main deps:std
std::vector!();
mine!();
macro_rules! mine { () => { struct Mine; } }
//- /std.rs crate:std deps:alloc
pub use alloc::vector;
//- /alloc.rs crate:alloc
#[macro_export]
macro_rules! vector { () => { struct Vector; } }
"#;
        for (args, vector, mine) in [
            ([].as_slice(), false, true),
            (&["--with-std", "--with-core"], false, true),
            (&["std::vector"], false, false),
            (&["--with-alloc"], true, true),
            (&["--with-alloc", "-n", "mine"], true, false),
        ] {
            let output = expanded(fixture, args);
            assert_eq!(output.contains("struct Vector;"), vector, "{args:?}");
            assert_eq!(!output.contains("mine!();"), mine, "{args:?}");
        }
    }
}

#[cfg(test)]
mod expansion_errors {
    use crate::internal::expand_file;
    use ra_ap_ide::RootDatabase;
    use ra_ap_test_fixture::WithFixture;

    fn output(fixture: &str) -> Result<String, String> {
        let (db, files) = RootDatabase::with_many_files(fixture);
        let crate::Action::Expand(options) =
            crate::parse_options(["expandem", "main.rs"]).unwrap()
        else {
            panic!("expected options");
        };
        return expand_file(&db, files[0].file_id(&db), &options)
            .map(|it| it.output)
            .map_err(|it| it.to_string());
    }

    fn error(fixture: &str) -> String {
        return output(fixture).unwrap_err();
    }

    #[test]
    fn names_missing_macros() {
        assert_eq!(
            error(
                "//- /main.rs crate:main\nfn main() {\n    a::absent!();\n}\n"
            ),
            "could not expand `a::absent!` on line 2: no such macro in scope",
        );
        // A module of the same name is not a macro.
        assert_eq!(
            error("//- /main.rs crate:main\nmod absent {}\n\nabsent!();\n"),
            "could not expand `absent!` on line 3: no such macro in scope",
        );
    }

    #[test]
    fn locates_macros_in_expansions_in_the_source() {
        // Written by the macro: the line of the outer call.
        assert_eq!(
            error(
                "//- /main.rs crate:main
macro_rules! outer { () => { absent!(); } }

fn main() {
    outer!();
}
"
            ),
            "could not expand `absent!` on line 4: no such macro in scope",
        );
        // Passed to the macro: its own line.
        assert_eq!(
            error(
                "//- /main.rs crate:main
macro_rules! outer { ($($it:tt)*) => { $($it)* } }
fn main() {
    outer! {
        absent!();
    }
}
"
            ),
            "could not expand `absent!` on line 4: no such macro in scope",
        );
    }

    #[test]
    fn leaves_macros_in_disabled_code_as_written() {
        let fixture = "//- proc_macros: derive_identity
//- minicore: derive
//- /main.rs crate:main
macro_rules! present { () => { struct Present; } }
macro_rules! outer { () => {
    fn generated() {
        #[cfg(absent)]
        { ::core::debug_assert!(true); }
    }
} }
outer!();
#[cfg(not(absent))]
mod enabled {
    #[cfg(absent)]
    fn disabled() { present!(); }
    present!();
}
#[cfg_attr(all(), cfg(absent))]
present!();
#[cfg(absent)]
#[derive(proc_macros::DeriveIdentity)]
struct Disabled;
";
        let output = output(fixture).unwrap();
        assert_eq!(output.matches("debug_assert!").count(), 2, "{output}");
        assert!(output.contains("fn disabled() { present!(); }"), "{output}");
        assert!(output.contains("cfg(absent))]\npresent!();"), "{output}");
        assert!(output.contains("DeriveIdentity)]\nstruct"), "{output}");
        // Only the one in enabled code is expanded.
        assert_eq!(output.matches("present!();").count(), 2, "{output}");
    }

    #[test]
    fn tells_unanalyzed_macros_from_missing_ones() {
        assert_eq!(
            error(
                "//- proc_macros: derive_identity
//- minicore: derive
//- /main.rs crate:main
#[derive(proc_macros::DeriveIdentity)]
fn function() {}
"
            ),
            "could not expand `derive(proc_macros::DeriveIdentity)` on line 1: \
             rust-analyzer did not analyze this use of it",
        );
    }
}
