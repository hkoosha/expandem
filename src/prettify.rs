//! Formats macro expansions in linear time.
//!
//! The rules are those of rust-analyzer's `prettify_macro_expansion`, and so is
//! the resulting tree. That function applies each inserted space as an edit of
//! the whole tree, which takes quadratic time.

use ra_ap_hir_expand::MacroCallId;
use ra_ap_hir_expand::span_map::ExpansionSpanMap;
use ra_ap_ide_db::FxHashMap;
use ra_ap_ide_db::base_db::{
    Crate,
    SourceDatabase,
};
use ra_ap_ide_db::span::SyntaxContext;
use ra_ap_syntax::SyntaxKind::{
    self,
    *,
};
use ra_ap_syntax::{
    NodeOrToken,
    SyntaxElement,
    SyntaxNode,
    SyntaxToken,
    SyntaxTreeBuilder,
    T,
    WalkEvent,
    ast,
};

#[derive(Clone, Copy)]
enum Space {
    Blank,
    Indent(usize),
    Newline,
}

/// The gap between two children of a node.
#[derive(PartialEq, Eq, Hash)]
enum Position {
    FirstChild(SyntaxNode),
    After(SyntaxElement),
}

/// Whitespace to insert. Of two at the same position, the later goes first.
#[derive(Default)]
struct Insertions(FxHashMap<Position, Vec<Space>>);

impl Insertions {
    fn after(
        &mut self,
        element: impl Into<SyntaxElement>,
        space: Space,
    ) {
        self.0
            .entry(Position::After(element.into()))
            .or_default()
            .push(space);
    }

    fn before(
        &mut self,
        token: &SyntaxToken,
        space: Space,
    ) {
        let position = match token.prev_sibling_or_token() {
            Some(it) => Position::After(it),
            None => match token.parent() {
                Some(it) => Position::FirstChild(it),
                None => return,
            },
        };
        self.0.entry(position).or_default().push(space);
    }

    fn write(
        &self,
        position: &Position,
        builder: &mut SyntaxTreeBuilder,
    ) {
        for space in self.0.get(position).into_iter().flatten().rev() {
            match space {
                Space::Blank => builder.token(WHITESPACE, " "),
                Space::Indent(0) => {}
                Space::Indent(it) => {
                    builder.token(WHITESPACE, &" ".repeat(4 * it));
                }
                Space::Newline => builder.token(WHITESPACE, "\n"),
            }
        }
    }
}

/// Inserts whitespace and replaces `$crate` by a path valid in `target`.
pub(crate) fn prettify_macro_expansion(
    db: &dyn SourceDatabase,
    expansion: &SyntaxNode,
    span_map: &ExpansionSpanMap,
    target: Crate,
) -> SyntaxNode {
    let span_offset = expansion.text_range().start();
    // Neighbours of the expansion must not affect it.
    let root = expansion.clone_subtree();
    let insertions = insertions(&root);
    let trailing = root.last_token().filter(|it| it.kind() == WHITESPACE);

    let mut dollar_crates = FxHashMap::default();
    let mut builder = SyntaxTreeBuilder::default();
    for event in root.preorder_with_tokens() {
        match event {
            WalkEvent::Enter(NodeOrToken::Node(node)) => {
                builder.start_node(node.kind());
                insertions.write(&Position::FirstChild(node), &mut builder);
            }
            WalkEvent::Enter(NodeOrToken::Token(token)) => {
                if token.kind() == IDENT && token.text() == "$crate" {
                    let start = token.text_range().start() + span_offset;
                    let context = span_map.span_at(start).ctx;
                    let (kind, text) =
                        dollar_crates.entry(context).or_insert_with(|| {
                            dollar_crate_replacement(db, context, target)
                        });
                    builder.token(*kind, text);
                }
                else if trailing.as_ref() != Some(&token) {
                    builder.token(token.kind(), token.text());
                }
            }
            WalkEvent::Leave(element) => {
                if matches!(element, NodeOrToken::Node(_)) {
                    builder.finish_node();
                }
                if element.parent().is_some() {
                    insertions.write(&Position::After(element), &mut builder);
                }
            }
        }
    }
    return builder.finish().syntax_node();
}

fn dollar_crate_replacement(
    db: &dyn SourceDatabase,
    context: SyntaxContext,
    target: Crate,
) -> (SyntaxKind, String) {
    let ident = |name: &str| {
        let token = ast::make::tokens::ident(name);
        (token.kind(), token.text().to_owned())
    };
    let call = context
        .outer_expn(db)
        .expect("`$crate` cannot come from the root context");
    let krate = MacroCallId::from(call).loc(db).def.krate;
    if krate == target {
        return (CRATE_KW, "crate".to_owned());
    }
    let mut dependencies = target.data(db).dependencies.iter();
    if let Some(it) = dependencies.find(|it| it.crate_id == krate) {
        return ident(it.name.as_str());
    }
    return match &krate.extra_data(db).display_name {
        Some(it) => ident(it.crate_name().as_str()),
        None => (IDENT, "$crate".to_owned()),
    };
}

fn insertions(root: &SyntaxNode) -> Insertions {
    let mut result = Insertions::default();
    let mut indent = 0;
    let mut last = None;

    for event in root.preorder_with_tokens() {
        let token = match event {
            WalkEvent::Enter(NodeOrToken::Token(token)) => token,
            WalkEvent::Leave(NodeOrToken::Node(node)) => {
                if ends_line(&node) {
                    result.after(node.clone(), Space::Indent(indent));
                    result.after(node, Space::Newline);
                }
                continue;
            }
            _ => continue,
        };

        let kind = token.kind();
        let next_token = token.next_token();
        let next = next_token.as_ref().map(|it| it.kind());
        match kind {
            _ if is_text(kind)
                && next.is_some_and(|it| {
                    !it.is_punct() || matches!(it, T![_] | T![#] | L_CURLY)
                }) =>
            {
                result.after(token, Space::Blank);
            }
            L_CURLY if next != Some(R_CURLY) => {
                indent += 1;
                result.after(token.clone(), Space::Indent(indent));
                result.after(token, Space::Newline);
            }
            R_CURLY if last != Some(L_CURLY) => {
                indent = indent.saturating_sub(1);
                result.before(&token, Space::Indent(indent));
                result.before(&token, Space::Newline);
            }
            R_CURLY if next == Some(T![else]) => {
                result.before(&token, Space::Indent(indent));
                result.before(&token, Space::Newline);
            }
            LIFETIME_IDENT if next.is_none_or(is_text) => {
                result.after(token, Space::Blank);
            }
            AS_KW | DYN_KW | IMPL_KW | CONST_KW | MUT_KW | LET_KW
            | MATCH_KW => {
                result.after(token, Space::Blank);
            }
            T![;] if next != Some(R_CURLY) => {
                result.after(token.clone(), Space::Indent(indent));
                if token.text_range().end() != root.text_range().end() {
                    result.after(token, Space::Newline);
                }
            }
            T![=] if let (Some(last), Some(next)) = (last, next_token) => {
                match (last, next.kind()) {
                    (T![=], _) | (_, T![=]) => {}
                    // Compound operators such as `..=` and `+=`.
                    (
                        T![!]
                        | T![%]
                        | T![&]
                        | T![*]
                        | T![+]
                        | T![-]
                        | T![/]
                        | T![<]
                        | T![>]
                        | T![^]
                        | T![|]
                        | T![.],
                        _,
                    ) => {}
                    // `=>` in `macro_rules!` is two tokens.
                    (_, T![>]) => {
                        result.before(&token, Space::Blank);
                        result.after(next, Space::Blank);
                    }
                    _ => {
                        result.before(&token, Space::Blank);
                        result.after(token, Space::Blank);
                    }
                }
            }
            T![->] | T![=>] => {
                result.before(&token, Space::Blank);
                result.after(token, Space::Blank);
            }
            T![:]
                if last.is_some_and(|it| it != T![:])
                    && next
                        .is_some_and(|it| it != T![:] && it != WHITESPACE) =>
            {
                result.after(token, Space::Blank);
            }
            T![!]
                if last == Some(MACRO_RULES_KW)
                    && next.is_some_and(is_text) =>
            {
                result.after(token, Space::Blank);
            }
            T![,]
                if token.parent().is_some_and(|it| it.kind() != MATCH_ARM)
                    && next.is_some_and(|it| {
                        !matches!(
                            it,
                            R_BRACK | R_PAREN | R_CURLY | T![,] | WHITESPACE
                        )
                    }) =>
            {
                result.after(token, Space::Blank);
            }
            _ => {}
        }
        last = Some(kind);
    }
    return result;
}

/// Whether the parent of `node` continues on a new line after it.
fn ends_line(node: &SyntaxNode) -> bool {
    let Some(parent) = node.parent()
    else {
        return false;
    };
    return match node.kind() {
        ATTR => true,
        MATCH_ARM | STRUCT | ENUM | UNION | FN | IMPL | MACRO_RULES
        | EXTERN_BLOCK | EXTERN_CRATE | MODULE => {
            parent.last_child().as_ref() != Some(node)
        }
        EXPR_STMT => {
            node.last_token().is_some_and(|it| it.kind() == R_CURLY)
                && parent.last_child().as_ref() != Some(node)
        }
        _ => false,
    };
}

/// Identifiers, keywords of any edition, and literals.
fn is_text(kind: SyntaxKind) -> bool {
    return kind.is_any_identifier() || kind.is_literal() || kind == UNDERSCORE;
}
