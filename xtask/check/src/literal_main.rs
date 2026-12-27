use proc_macro2::{TokenStream, TokenTree};
use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
};
use syn::visit::Visit;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const IDS: [&str; 2] = ["ROOT_BRANCH_ID", "DEFAULT_BRANCH_ID"];

const HOME: &str = "crates/dim-agent-types/src/events.rs";

const UNRELATED: [(&str, &str, &str); 4] = [
    (
        "crates/dim-app-server/src/storage/sqlite/mod.rs",
        "is_readonly(\"main\")",
        "SQLite's main schema",
    ),
    (
        "crates/dim-app-server/src/provider/persistence.rs",
        "blob_open(\"main\"",
        "SQLite's main schema",
    ),
    (
        "crates/dim-app-server/src/web/content.rs",
        "extract_tag_inner(&cleaned, \"main\")",
        "an HTML tag",
    ),
    (
        "crates/dim-app-server/src/web/content.rs",
        "| \"main\" | \"blockquote\",",
        "an HTML tag",
    ),
];

pub fn check(root: &Path) -> Result<()> {
    let mut errors = Vec::new();
    let mut allowed = 0;
    for path in sources(root) {
        let text = fs::read_to_string(&path)?;
        let file = relative(root, &path);
        allowed += findings(&file, &text, &mut errors)?;
    }
    if errors.is_empty() {
        println!("literal main passed ({allowed} unrelated uses)");
        Ok(())
    } else {
        Err(errors.join("\n").into())
    }
}

fn findings(file: &str, text: &str, errors: &mut Vec<String>) -> Result<usize> {
    let mut allowed = 0;
    let offsets = match rust_uses(file, text) {
        Ok(offsets) => offsets,
        Err(error) => {
            errors.push(error);
            return Ok(0);
        }
    };
    for offset in offsets {
        let line = line_at(text, offset);
        let source = text.lines().nth(line.saturating_sub(1)).unwrap_or_default();
        if names_the_id(file, source) {
            continue;
        }
        if defines_an_id(source) {
            errors.push(format!(
                "{file}:{line}: a branch id is defined once, in {HOME}; \
                 use the existing constant instead of copying it"
            ));
            continue;
        }
        if unrelated(file, text, offset) {
            allowed += 1;
            continue;
        }
        errors.push(format!(
            "{file}:{line}: `\"main\"` names neither the root nor the default branch; \
             write `ROOT_BRANCH_ID` or `DEFAULT_BRANCH_ID`, or name the use in `UNRELATED`"
        ));
    }
    Ok(allowed)
}

fn line_at(text: &str, offset: usize) -> usize {
    debug_assert!(text.is_char_boundary(offset));
    text[..offset].matches('\n').count() + 1
}

fn relative(root: &Path, path: &Path) -> String {
    normalize(&path.strip_prefix(root).unwrap_or(path).to_string_lossy())
}

fn normalize(path: &str) -> String {
    path.replace('\\', "/")
}

fn names_the_id(file: &str, line: &str) -> bool {
    file == HOME && declares(line, "pub const ")
}

fn defines_an_id(line: &str) -> bool {
    ["pub const ", "const "]
        .iter()
        .any(|spelling| declares(line, spelling))
}

fn declares(line: &str, spelling: &str) -> bool {
    let Some(declared) = line.trim_start().strip_prefix(spelling) else {
        return false;
    };
    IDS.iter().any(|name| {
        declared.starts_with(name)
            && !declared[name.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
    })
}

fn unrelated(file: &str, text: &str, offset: usize) -> bool {
    debug_assert!(text.is_char_boundary(offset));
    let start = text[..offset].rfind('\n').map_or(0, |newline| newline + 1);
    let line = text[start..].split('\n').next().unwrap_or_default();
    let column = offset - start;
    UNRELATED.iter().any(|(path, entry, _)| {
        file.starts_with(path)
            && line
                .match_indices(entry)
                .any(|(at, found)| at <= column && column < at + found.len())
    })
}

pub(crate) fn sources(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Ok(entries) = fs::read_dir(root.join("crates")) {
        for entry in entries.flatten() {
            let directory = entry.path().join("src");
            if directory.is_dir() {
                collect(&directory, &mut files);
            }
        }
    }
    files.sort();
    files
}

fn collect(directory: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        if path.is_dir() {
            if name != "tests" {
                collect(&path, files);
            }
        } else if is_production(&name) {
            files.push(path);
        }
    }
}

fn is_production(name: &str) -> bool {
    name.ends_with(".rs") && !name.contains(".test.") && name != "tests.rs"
}

fn rust_uses(file: &str, text: &str) -> std::result::Result<Vec<usize>, String> {
    let parsed = syn::parse_file(text).map_err(|error| {
        format!("{file}: the literal-main rule cannot parse this source: {error}")
    })?;
    let mut visitor = RustLiterals {
        offsets: Vec::new(),
        gated: false,
    };
    visitor.visit_file(&parsed);
    Ok(visitor.offsets)
}

struct RustLiterals {
    offsets: Vec<usize>,
    gated: bool,
}

fn gated(
    this: &mut RustLiterals,
    attributes: &[syn::Attribute],
    inner: impl FnOnce(&mut RustLiterals, bool),
) {
    let outer = this.gated;
    this.gated = outer || test_only(attributes);
    inner(this, this.gated);
    this.gated = outer;
}

impl<'ast> Visit<'ast> for RustLiterals {
    fn visit_file(&mut self, node: &'ast syn::File) {
        gated(self, &node.attrs, |this, gated| {
            if !gated {
                syn::visit::visit_file(this, node);
            }
        });
    }

    fn visit_item(&mut self, node: &'ast syn::Item) {
        gated(self, item_attributes(node), |this, gated| {
            if !gated {
                syn::visit::visit_item(this, node);
            }
        });
    }

    fn visit_impl_item(&mut self, node: &'ast syn::ImplItem) {
        gated(self, impl_item_attributes(node), |this, gated| {
            if !gated {
                syn::visit::visit_impl_item(this, node);
            }
        });
    }

    fn visit_trait_item(&mut self, node: &'ast syn::TraitItem) {
        gated(self, trait_item_attributes(node), |this, gated| {
            if !gated {
                syn::visit::visit_trait_item(this, node);
            }
        });
    }

    fn visit_stmt(&mut self, node: &'ast syn::Stmt) {
        gated(self, stmt_attributes(node), |this, gated| {
            if !gated {
                syn::visit::visit_stmt(this, node);
            }
        });
    }

    fn visit_expr(&mut self, node: &'ast syn::Expr) {
        gated(self, expr_attributes(node), |this, gated| {
            if !gated {
                syn::visit::visit_expr(this, node);
            }
        });
    }

    fn visit_pat(&mut self, node: &'ast syn::Pat) {
        gated(self, pat_attributes(node), |this, gated| {
            if !gated {
                syn::visit::visit_pat(this, node);
            }
        });
    }

    fn visit_fn_arg(&mut self, node: &'ast syn::FnArg) {
        gated(self, fn_arg_attributes(node), |this, gated| {
            if !gated {
                syn::visit::visit_fn_arg(this, node);
            }
        });
    }

    fn visit_bare_fn_arg(&mut self, node: &'ast syn::BareFnArg) {
        gated(self, &node.attrs, |this, gated| {
            if !gated {
                syn::visit::visit_bare_fn_arg(this, node);
            }
        });
    }

    fn visit_generic_param(&mut self, node: &'ast syn::GenericParam) {
        gated(self, generic_param_attributes(node), |this, gated| {
            if !gated {
                syn::visit::visit_generic_param(this, node);
            }
        });
    }

    fn visit_variadic(&mut self, node: &'ast syn::Variadic) {
        gated(self, &node.attrs, |this, gated| {
            if !gated {
                syn::visit::visit_variadic(this, node);
            }
        });
    }

    fn visit_arm(&mut self, node: &'ast syn::Arm) {
        gated(self, &node.attrs, |this, gated| {
            if !gated {
                syn::visit::visit_arm(this, node);
            }
        });
    }

    fn visit_field_value(&mut self, node: &'ast syn::FieldValue) {
        gated(self, &node.attrs, |this, gated| {
            if !gated {
                syn::visit::visit_field_value(this, node);
            }
        });
    }

    fn visit_field(&mut self, node: &'ast syn::Field) {
        gated(self, &node.attrs, |this, gated| {
            if !gated {
                syn::visit::visit_field(this, node);
            }
        });
    }

    fn visit_field_pat(&mut self, node: &'ast syn::FieldPat) {
        gated(self, &node.attrs, |this, gated| {
            if !gated {
                syn::visit::visit_field_pat(this, node);
            }
        });
    }

    fn visit_variant(&mut self, node: &'ast syn::Variant) {
        gated(self, &node.attrs, |this, gated| {
            if !gated {
                syn::visit::visit_variant(this, node);
            }
        });
    }

    fn visit_foreign_item(&mut self, node: &'ast syn::ForeignItem) {
        gated(self, foreign_item_attributes(node), |this, gated| {
            if !gated {
                syn::visit::visit_foreign_item(this, node);
            }
        });
    }

    fn visit_attribute(&mut self, _: &'ast syn::Attribute) {}

    fn visit_lit_str(&mut self, node: &'ast syn::LitStr) {
        if !self.gated && node.value() == "main" {
            self.offsets.push(node.span().byte_range().start);
        }
    }

    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        if !self.gated {
            self.offsets.extend(macro_offsets(&node.tokens));
        }
        syn::visit::visit_macro(self, node);
    }
}

pub(crate) fn item_attributes(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Const(item) => &item.attrs,
        syn::Item::Enum(item) => &item.attrs,
        syn::Item::ExternCrate(item) => &item.attrs,
        syn::Item::Fn(item) => &item.attrs,
        syn::Item::ForeignMod(item) => &item.attrs,
        syn::Item::Impl(item) => &item.attrs,
        syn::Item::Macro(item) => &item.attrs,
        syn::Item::Mod(item) => &item.attrs,
        syn::Item::Static(item) => &item.attrs,
        syn::Item::Struct(item) => &item.attrs,
        syn::Item::Trait(item) => &item.attrs,
        syn::Item::TraitAlias(item) => &item.attrs,
        syn::Item::Type(item) => &item.attrs,
        syn::Item::Union(item) => &item.attrs,
        syn::Item::Use(item) => &item.attrs,
        _ => &[],
    }
}

pub(crate) fn impl_item_attributes(item: &syn::ImplItem) -> &[syn::Attribute] {
    match item {
        syn::ImplItem::Const(item) => &item.attrs,
        syn::ImplItem::Fn(item) => &item.attrs,
        syn::ImplItem::Macro(item) => &item.attrs,
        syn::ImplItem::Type(item) => &item.attrs,
        _ => &[],
    }
}

pub(crate) fn trait_item_attributes(item: &syn::TraitItem) -> &[syn::Attribute] {
    match item {
        syn::TraitItem::Const(item) => &item.attrs,
        syn::TraitItem::Fn(item) => &item.attrs,
        syn::TraitItem::Macro(item) => &item.attrs,
        syn::TraitItem::Type(item) => &item.attrs,
        _ => &[],
    }
}

fn foreign_item_attributes(item: &syn::ForeignItem) -> &[syn::Attribute] {
    match item {
        syn::ForeignItem::Fn(item) => &item.attrs,
        syn::ForeignItem::Static(item) => &item.attrs,
        syn::ForeignItem::Type(item) => &item.attrs,
        syn::ForeignItem::Macro(item) => &item.attrs,
        _ => &[],
    }
}

pub(crate) fn stmt_attributes(statement: &syn::Stmt) -> &[syn::Attribute] {
    match statement {
        syn::Stmt::Item(item) => item_attributes(item),
        syn::Stmt::Local(item) => &item.attrs,
        syn::Stmt::Macro(item) => &item.attrs,
        syn::Stmt::Expr(_, _) => &[],
    }
}

fn pat_attributes(pattern: &syn::Pat) -> &[syn::Attribute] {
    match pattern {
        syn::Pat::Const(item) => &item.attrs,
        syn::Pat::Ident(item) => &item.attrs,
        syn::Pat::Lit(item) => &item.attrs,
        syn::Pat::Macro(item) => &item.attrs,
        syn::Pat::Or(item) => &item.attrs,
        syn::Pat::Paren(item) => &item.attrs,
        syn::Pat::Path(item) => &item.attrs,
        syn::Pat::Range(item) => &item.attrs,
        syn::Pat::Reference(item) => &item.attrs,
        syn::Pat::Rest(item) => &item.attrs,
        syn::Pat::Slice(item) => &item.attrs,
        syn::Pat::Struct(item) => &item.attrs,
        syn::Pat::Tuple(item) => &item.attrs,
        syn::Pat::TupleStruct(item) => &item.attrs,
        syn::Pat::Type(item) => &item.attrs,
        syn::Pat::Wild(item) => &item.attrs,
        _ => &[],
    }
}

fn fn_arg_attributes(argument: &syn::FnArg) -> &[syn::Attribute] {
    match argument {
        syn::FnArg::Receiver(item) => &item.attrs,
        syn::FnArg::Typed(item) => &item.attrs,
    }
}

fn generic_param_attributes(parameter: &syn::GenericParam) -> &[syn::Attribute] {
    match parameter {
        syn::GenericParam::Lifetime(item) => &item.attrs,
        syn::GenericParam::Type(item) => &item.attrs,
        syn::GenericParam::Const(item) => &item.attrs,
    }
}

pub(crate) fn expr_attributes(expression: &syn::Expr) -> &[syn::Attribute] {
    match expression {
        syn::Expr::Array(item) => &item.attrs,
        syn::Expr::Assign(item) => &item.attrs,
        syn::Expr::Async(item) => &item.attrs,
        syn::Expr::Await(item) => &item.attrs,
        syn::Expr::Binary(item) => &item.attrs,
        syn::Expr::Block(item) => &item.attrs,
        syn::Expr::Break(item) => &item.attrs,
        syn::Expr::Call(item) => &item.attrs,
        syn::Expr::Cast(item) => &item.attrs,
        syn::Expr::Closure(item) => &item.attrs,
        syn::Expr::Const(item) => &item.attrs,
        syn::Expr::Continue(item) => &item.attrs,
        syn::Expr::Field(item) => &item.attrs,
        syn::Expr::ForLoop(item) => &item.attrs,
        syn::Expr::Group(item) => &item.attrs,
        syn::Expr::If(item) => &item.attrs,
        syn::Expr::Index(item) => &item.attrs,
        syn::Expr::Infer(item) => &item.attrs,
        syn::Expr::Let(item) => &item.attrs,
        syn::Expr::Lit(item) => &item.attrs,
        syn::Expr::Loop(item) => &item.attrs,
        syn::Expr::Macro(item) => &item.attrs,
        syn::Expr::Match(item) => &item.attrs,
        syn::Expr::MethodCall(item) => &item.attrs,
        syn::Expr::Paren(item) => &item.attrs,
        syn::Expr::Path(item) => &item.attrs,
        syn::Expr::Range(item) => &item.attrs,
        syn::Expr::RawAddr(item) => &item.attrs,
        syn::Expr::Reference(item) => &item.attrs,
        syn::Expr::Repeat(item) => &item.attrs,
        syn::Expr::Return(item) => &item.attrs,
        syn::Expr::Struct(item) => &item.attrs,
        syn::Expr::Try(item) => &item.attrs,
        syn::Expr::TryBlock(item) => &item.attrs,
        syn::Expr::Tuple(item) => &item.attrs,
        syn::Expr::Unary(item) => &item.attrs,
        syn::Expr::Unsafe(item) => &item.attrs,
        syn::Expr::While(item) => &item.attrs,
        syn::Expr::Yield(item) => &item.attrs,
        syn::Expr::Verbatim(_) => &[],
        _ => &[],
    }
}

pub(crate) fn test_only(attributes: &[syn::Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        attribute.path().is_ident("cfg")
            && match &attribute.meta {
                syn::Meta::List(list) => list
                    .parse_args_with(
                        syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                    )
                    .is_ok_and(|nested| match nested.len() {
                        1 => nested.first().is_some_and(test_only_meta),
                        _ => false,
                    }),
                _ => false,
            }
    })
}

fn test_only_meta(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::List(list) => {
            let Ok(nested) = list.parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            ) else {
                return false;
            };
            if list.path.is_ident("all") {
                nested.iter().any(test_only_meta)
            } else if list.path.is_ident("any") {
                !nested.is_empty() && nested.iter().all(test_only_meta)
            } else {
                false
            }
        }
        syn::Meta::NameValue(_) => false,
    }
}

fn macro_offsets(tokens: &TokenStream) -> Vec<usize> {
    tokens
        .clone()
        .into_iter()
        .flat_map(|tree| match tree {
            TokenTree::Literal(literal) => {
                let value = syn::parse_str::<syn::LitStr>(&literal.to_string());
                match value.is_ok_and(|literal| literal.value() == "main") {
                    true => vec![literal.span().byte_range().start],
                    false => Vec::new(),
                }
            }
            TokenTree::Group(group) => macro_offsets(&group.stream()),
            _ => Vec::new(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "dim-xtask-literal-main-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        for (path, text) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        root
    }

    fn refusal(root: &Path) -> String {
        let error = check(root).unwrap_err().to_string();
        std::fs::remove_dir_all(root).unwrap();
        error
    }

    fn rust_findings(text: &str) -> Vec<String> {
        bounded("crates/example/src/lib.rs", text)
    }

    fn bounded(file: &str, text: &str) -> Vec<String> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let (file, text) = (file.to_owned(), text.to_owned());
        let scan = std::thread::spawn(move || {
            let mut errors = Vec::new();
            let _ = findings(&file, &text, &mut errors);
            let _ = sender.send(errors);
        });
        let errors = receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap_or_else(|error| match error {
                std::sync::mpsc::RecvTimeoutError::Timeout => {
                    panic!("the scan never returned")
                }
                std::sync::mpsc::RecvTimeoutError::Disconnected => {
                    panic!("the scan panicked instead of answering")
                }
            });
        scan.join().unwrap();
        errors
    }

    #[test]
    fn a_bare_main_in_production_is_refused_with_its_line() {
        let root = tree(
            "bare",
            &[(
                "crates/example/src/lib.rs",
                "fn branch() -> &'static str {\n    \"main\"\n}\n",
            )],
        );
        let error = refusal(&root);
        assert!(
            error.contains("crates/example/src/lib.rs:2: `\"main\"` names neither"),
            "{error}"
        );
    }

    #[test]
    fn the_constants_and_an_allowlisted_use_pass() {
        let root = tree(
            "allowed",
            &[
                (
                    "crates/dim-agent-types/src/events.rs",
                    "pub const ROOT_BRANCH_ID: &str = \"main\";\npub const DEFAULT_BRANCH_ID: &str = ROOT_BRANCH_ID;\n",
                ),
                (
                    "crates/dim-app-server/src/storage/sqlite/mod.rs",
                    "fn check(connection: &Connection) {\n    let _ = connection.is_readonly(\"main\");\n}\n",
                ),
            ],
        );
        check(&root).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_definition_outside_its_home_is_refused_with_its_line() {
        let root = tree(
            "duplicate",
            &[(
                "crates/example/src/lib.rs",
                "fn root() -> &'static str { ROOT_BRANCH_ID }\nconst ROOT_BRANCH_ID: &str = \"main\";\n",
            )],
        );
        let error = refusal(&root);
        assert!(
            error.contains("crates/example/src/lib.rs:2: a branch id is defined once"),
            "{error}"
        );
    }

    #[test]
    fn a_test_module_and_a_test_file_are_skipped() {
        let root = tree(
            "test",
            &[
                (
                    "crates/example/src/lib.rs",
                    "fn root() -> &'static str { ROOT_BRANCH_ID }\n\
                     #[cfg(test)]\n\
                     mod tests {\n    const ID: &str = \"main\";\n}\n\
                     #[cfg(all(test, unix))]\n\
                     mod unix_tests {\n    const ID: &str = \"main\";\n}\n",
                ),
                (
                    "crates/example/src/agent/tests.rs",
                    "fn fixture() -> String { \"main\".into() }\n",
                ),
            ],
        );
        check(&root).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_allowlisted_use_of_another_kind_passes_and_a_new_one_fails() {
        let root = tree(
            "kinds",
            &[
                (
                    "crates/dim-app-server/src/web/content.rs",
                    "fn f(cleaned: &str) -> usize {\n    let _ = extract_tag_inner(&cleaned, \"main\");\n    match (false, tag) {\n        (false, \"p\"\n            | \"main\" | \"blockquote\",\n        ) => 1,\n        _ => 0,\n    }\n}\n",
                ),
                (
                    "crates/example/src/lib.rs",
                    "fn other() -> &'static str { \"main\" }\n",
                ),
            ],
        );
        let error = refusal(&root);
        assert!(error.contains("crates/example/src/lib.rs:1"), "{error}");
        assert!(!error.contains("web/content.rs"), "{error}");
    }

    #[test]
    fn a_windows_spelled_path_matches_the_home_and_the_allowlist() {
        let root = Path::new("/repo");
        let windows = |path: &str| root.join(path.replace('/', "\\"));
        assert_eq!(
            relative(root, &windows("crates/dim-agent-types/src/events.rs")),
            "crates/dim-agent-types/src/events.rs"
        );
        assert_eq!(
            findings(
                "crates/dim-agent-types/src/events.rs",
                "pub const ROOT_BRANCH_ID: &str = \"main\";\n",
                &mut Vec::new()
            )
            .unwrap(),
            0
        );
        assert_eq!(
            findings(
                "crates/dim-app-server/src/storage/sqlite/mod.rs",
                "fn check(connection: &Connection) {\n    let _ = connection.is_readonly(\"main\");\n}\n",
                &mut Vec::new()
            )
            .unwrap(),
            1
        );
        let errors = rust_findings("fn branch() -> &'static str {\n    \"main\"\n}\n");
        assert!(
            errors[0].contains("crates/example/src/lib.rs:2: `\"main\"` names neither"),
            "{errors:?}"
        );
    }

    #[test]
    fn a_gated_statement_macro_is_not_code_and_an_ungated_one_is() {
        let errors = rust_findings(
            "fn production() {\n    #[cfg(test)]\n    assert_eq!(id(), \"main\");\n}\n",
        );
        assert!(errors.is_empty(), "{errors:?}");
        let errors = rust_findings("fn production() {\n    assert_eq!(id(), \"main\");\n}\n");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains("crates/example/src/lib.rs:2: `\"main\"` names neither"),
            "{errors:?}"
        );
    }

    #[test]
    fn a_gated_expression_statement_is_not_code() {
        let errors =
            rust_findings("fn production() {\n    #[cfg(test)]\n    { let _ = \"main\"; }\n}\n");
        assert!(errors.is_empty(), "{errors:?}");
        let errors = rust_findings("fn production() {\n    { let _ = \"main\"; }\n}\n");
        assert_eq!(errors.len(), 1, "{errors:?}");
    }

    #[test]
    fn a_gated_match_arm_is_not_code_and_an_ungated_one_is() {
        let gated = "fn production(line: Option<u8>) -> &'static str {\n    match line {\n        #[cfg(test)]\n        Some(_) => \"main\",\n        None => \"other\",\n    }\n}\n";
        let errors = rust_findings(gated);
        assert!(errors.is_empty(), "{errors:?}");
        let ungated = "fn production(line: Option<u8>) -> &'static str {\n    match line {\n        Some(_) => \"main\",\n        None => \"other\",\n    }\n}\n";
        let errors = rust_findings(ungated);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains("crates/example/src/lib.rs:3: `\"main\"` names neither"),
            "{errors:?}"
        );
    }

    #[test]
    fn a_gated_struct_literal_field_is_not_code() {
        let errors = rust_findings(
            "struct S { name: &'static str }\n\nfn production() -> S {\n    S {\n        #[cfg(test)]\n        name: \"main\",\n    }\n}\n",
        );
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn a_gated_field_variant_and_foreign_item_are_not_code() {
        let gated = "struct S {\n    #[cfg(test)]\n    name: [u8; \"main\".len()],\n}\n\nenum E {\n    #[cfg(test)]\n    A([u8; \"main\".len()]),\n}\n\nextern \"C\" {\n    #[cfg(test)]\n    fn ext(name: [u8; \"main\".len()]);\n}\n";
        let errors = rust_findings(gated);
        assert!(errors.is_empty(), "{errors:?}");
        let ungated = "struct S {\n    name: [u8; \"main\".len()],\n}\n";
        let errors = rust_findings(ungated);
        assert_eq!(errors.len(), 1, "{errors:?}");
    }

    #[test]
    fn a_gated_expression_is_not_code_in_any_position() {
        for (gated, ungated) in [
            (
                "fn production(other: &'static str) {\n    let _ids = [#[cfg(test)] \"main\", other];\n}\n",
                "fn production(other: &'static str) {\n    let _ids = [\"main\", other];\n}\n",
            ),
            (
                "fn production() {\n    let _tuple = (#[cfg(test)] \"main\", 1);\n}\n",
                "fn production() {\n    let _tuple = (\"main\", 1);\n}\n",
            ),
            (
                "fn takes(_: &'static str) {}\nfn production() {\n    takes(#[cfg(test)] \"main\");\n}\n",
                "fn takes(_: &'static str) {}\nfn production() {\n    takes(\"main\");\n}\n",
            ),
            (
                "struct S;\nimpl S { fn takes(&self, _: &'static str) {} }\nfn production() {\n    S.takes(#[cfg(test)] \"main\");\n}\n",
                "struct S;\nimpl S { fn takes(&self, _: &'static str) {} }\nfn production() {\n    S.takes(\"main\");\n}\n",
            ),
            (
                "struct T(#[cfg(test)] &'static str, u8);\nfn production() {\n    let _ = T(#[cfg(test)] \"main\", 2);\n}\n",
                "struct T(&'static str, u8);\nfn production() {\n    let _ = T(\"main\", 2);\n}\n",
            ),
            (
                "fn production() {\n    let _tail = { #[cfg(test)] \"main\" };\n}\n",
                "fn production() {\n    let _tail = { \"main\" };\n}\n",
            ),
            (
                "struct S { name: &'static str }\nfn production(s: S) {\n    if let S { #[cfg(test)] name: \"main\", .. } = s {}\n}\n",
                "struct S { name: &'static str }\nfn production(s: S) {\n    if let S { name: \"main\", .. } = s {}\n}\n",
            ),
        ] {
            let errors = rust_findings(gated);
            assert!(errors.is_empty(), "{gated}: {errors:?}");
            let errors = rust_findings(ungated);
            assert_eq!(errors.len(), 1, "{ungated}: {errors:?}");
        }
        let errors = rust_findings(
            "fn production(other: &'static str) {\n    let _ids = [#[cfg(not(test))] \"main\", other];\n}\n",
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
    }

    #[test]
    fn every_node_the_table_gates_is_gated() {
        for (gated, ungated) in [
            (
                "#![cfg(test)]\nfn production() -> &'static str { \"main\" }\n",
                "#![allow(dead_code)]\nfn production() -> &'static str { \"main\" }\n",
            ),
            (
                "fn takes(#[cfg(test)] name: [u8; \"main\".len()]) { let _ = name; }\nfn production() { takes(); }\n",
                "fn takes(name: [u8; \"main\".len()]) { let _ = name; }\n",
            ),
            (
                "fn production() {\n    let f: fn(#[cfg(test)] [u8; \"main\".len()]) = |_: [u8; 3]| {};\n    let _ = f;\n}\n",
                "fn production() {\n    let f: fn([u8; \"main\".len()]) = |_: [u8; 3]| {};\n    let _ = f;\n}\n",
            ),
            (
                "struct S<#[cfg(test)] const N: usize = { \"main\".len() }>([u8; N]);\n",
                "struct S<const N: usize = { \"main\".len() }>([u8; N]);\n",
            ),
            (
                "fn production() {\n    let f = |#[cfg(test)] \"main\"| {};\n    f();\n}\n",
                "fn production() {\n    let f = |\"main\"| {};\n}\n",
            ),
        ] {
            let errors = rust_findings(gated);
            assert!(errors.is_empty(), "{gated}: {errors:?}");
            let errors = rust_findings(ungated);
            assert_eq!(errors.len(), 1, "{ungated}: {errors:?}");
        }
        let errors = rust_findings("unsafe extern \"C\" { fn f(#[cfg(test)] \"main\": ...); }\n");
        assert!(errors.is_empty(), "{errors:?}");
    }

    const FIXTURES: &[(&str, &str)] = &[
        (
            "crates/example/src/lib.rs",
            "fn branch() -> &'static str {\n    \"main\"\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "pub const ROOT_BRANCH_ID: &str = \"main\";\n",
        ),
        (
            "crates/example/src/lib.rs",
            "/// A `\"main\"` in a doc example.\nfn a() -> &'static str { \"main\" }\n",
        ),
        (
            "crates/example/src/lib.rs",
            "#[cfg(test)]\nmod tests {\n    const A: &str = \"}\";\n    const ID: &str = \"main\";\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "#[cfg(test)]\nmod tests {\n    #[test]\n    fn a() {\n        let s = b\"\\\"\";\n        let id = \"main\";\n    }\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "/// A gate is written `#[cfg(test)]` above a test module.\nfn production() -> &'static str { \"main\" }\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn one() { let _ = json!({\"branchId\": \"main\"}); }\n",
        ),
        (
            "crates/example/src/lib.rs",
            "#[cfg(test)]\nmod tests {\n    fn a() { let _ = json!({\"branchId\": \"main\"}); }\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn production() {\n    #[cfg(test)]\n    assert_eq!(id(), \"main\");\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn production() {\n    #[cfg(test)]\n    { let _ = \"main\"; }\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn production(line: Option<u8>) -> &'static str {\n    match line {\n        #[cfg(test)]\n        Some(_) => \"main\",\n        None => \"other\",\n    }\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "struct S { name: &'static str }\nfn production() -> S {\n    S {\n        #[cfg(test)]\n        name: \"main\",\n    }\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "struct S {\n    #[cfg(test)]\n    name: [u8; \"main\".len()],\n}\n\nenum E {\n    #[cfg(test)]\n    A([u8; \"main\".len()]),\n}\n\nextern \"C\" {\n    #[cfg(test)]\n    fn ext(name: [u8; \"main\".len()]);\n}\n",
        ),
        (
            "crates/dim-app-server/src/storage/sqlite/mod.rs",
            "fn check(connection: &Connection) {\n    if let Ok(false) = connection.is_readonly(\"main\") { let b = \"main\"; }\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn production(other: &'static str) {\n    let _ids = [#[cfg(test)] \"main\", other];\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn production(other: &'static str) {\n    let _ids = [\"main\", other];\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn production() {\n    let _tuple = (#[cfg(test)] \"main\", 1);\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn production() {\n    let _tuple = (\"main\", 1);\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn takes(_: &'static str) {}\nfn production() {\n    takes(#[cfg(test)] \"main\");\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn takes(_: &'static str) {}\nfn production() {\n    takes(\"main\");\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "struct S;\nimpl S { fn takes(&self, _: &'static str) {} }\nfn production() {\n    S.takes(#[cfg(test)] \"main\");\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "struct S;\nimpl S { fn takes(&self, _: &'static str) {} }\nfn production() {\n    S.takes(\"main\");\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "struct T(#[cfg(test)] &'static str, u8);\nfn production() {\n    let _ = T(#[cfg(test)] \"main\", 2);\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "struct T(&'static str, u8);\nfn production() {\n    let _ = T(\"main\", 2);\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn production() {\n    let _tail = { #[cfg(test)] \"main\" };\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn production() {\n    let _tail = { \"main\" };\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "struct S { name: &'static str }\nfn production(s: S) {\n    if let S { #[cfg(test)] name: \"main\", .. } = s {}\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "struct S { name: &'static str }\nfn production(s: S) {\n    if let S { name: \"main\", .. } = s {}\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn production(other: &'static str) {\n    let _ids = [#[cfg(not(test))] \"main\", other];\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "#![cfg(test)]\nfn production() -> &'static str { \"main\" }\n",
        ),
        (
            "crates/example/src/lib.rs",
            "#![allow(dead_code)]\nfn production() -> &'static str { \"main\" }\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn takes(#[cfg(test)] name: [u8; \"main\".len()]) { let _ = name; }\nfn production() { takes(); }\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn takes(name: [u8; \"main\".len()]) { let _ = name; }\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn production() {\n    let f: fn(#[cfg(test)] [u8; \"main\".len()]) = |_: [u8; 3]| {};\n    let _ = f;\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn production() {\n    let f: fn([u8; \"main\".len()]) = |_: [u8; 3]| {};\n    let _ = f;\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "struct S<#[cfg(test)] const N: usize = { \"main\".len() }>([u8; N]);\n",
        ),
        (
            "crates/example/src/lib.rs",
            "struct S<const N: usize = { \"main\".len() }>([u8; N]);\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn production() {\n    let f = |#[cfg(test)] \"main\"| {};\n    f();\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "fn production() {\n    let f = |\"main\"| {};\n}\n",
        ),
        (
            "crates/example/src/lib.rs",
            "unsafe extern \"C\" { fn f(#[cfg(test)] \"main\": ...); }\n",
        ),
    ];

    #[test]
    fn every_fixture_scans_without_panicking_or_hanging() {
        for (file, fixture) in FIXTURES {
            let _ = bounded(file, fixture);
        }
    }

    #[test]
    fn every_character_boundary_prefix_scans_without_panicking_or_hanging() {
        for (file, fixture) in FIXTURES {
            for end in (0..=fixture.len()).filter(|end| fixture.is_char_boundary(*end)) {
                let _ = bounded(file, &fixture[..end]);
            }
        }
    }

    #[test]
    fn zerob13s_byte_string_module_scans_and_a_later_production_use_is_refused() {
        let text = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn a() {\n        let s = b\"\\\"\";\n        let id = \"main\";\n    }\n}\nfn after() -> &'static str { \"main\" }\n";
        let errors = rust_findings(text);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains("crates/example/src/lib.rs:9: `\"main\"` names neither"),
            "{errors:?}"
        );
    }

    #[test]
    fn a_doc_line_that_mentions_a_gate_gates_nothing() {
        let text = "/// A gate is written `#[cfg(test)]` above a test module.\nfn production() -> &'static str { \"main\" }\n";
        let errors = rust_findings(text);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains("crates/example/src/lib.rs:2: `\"main\"` names neither"),
            "{errors:?}"
        );
    }

    #[test]
    fn a_macro_literal_is_a_use_and_a_gated_one_is_not() {
        let errors = rust_findings("fn one() { let _ = json!({\"branchId\": \"main\"}); }\n");
        assert_eq!(errors.len(), 1, "{errors:?}");
        let errors = rust_findings(
            "#[cfg(test)]\nmod tests {\n    fn a() { let _ = json!({\"branchId\": \"main\"}); }\n}\n",
        );
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn a_cfg_that_also_holds_without_test_is_production() {
        let root = tree(
            "cfg",
            &[(
                "crates/example/src/lib.rs",
                "#[cfg(any(test, unix))]\nfn a() -> &'static str { \"main\" }\n",
            )],
        );
        let error = refusal(&root);
        assert!(error.contains("crates/example/src/lib.rs:2"), "{error}");
        let root = tree(
            "cfg-not",
            &[(
                "crates/example/src/lib.rs",
                "#[cfg(not(test))]\nfn a() -> &'static str { \"main\" }\n",
            )],
        );
        let error = refusal(&root);
        assert!(error.contains("crates/example/src/lib.rs:2"), "{error}");
    }

    #[test]
    fn a_main_that_only_looks_like_one_is_not_a_literal() {
        let root = tree(
            "lexical",
            &[(
                "crates/example/src/lib.rs",
                "/// `session.line(\"main\")` is a doc example.\n\
                 // a comment: \"main\"\n\
                 fn sample() -> &'static str { r#\"<dim-branch-line parent=\"main\">\"# }\n",
            )],
        );
        check(&root).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_allowlist_entry_covers_only_the_literal_it_spans() {
        let both = "fn check(connection: &Connection) {\n    if let Ok(false) = connection.is_readonly(\"main\") { let b = \"main\"; }\n}\n";
        let errors = bounded("crates/dim-app-server/src/storage/sqlite/mod.rs", both);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains("storage/sqlite/mod.rs:2: `\"main\"` names neither"),
            "{errors:?}"
        );
    }
}
