use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
use syn::visit::{self, Visit};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const FILE: &str = "xtask/access-layer.json";

const STATEFUL_PRIMITIVES: &[&str] = &[
    "Mutex",
    "RwLock",
    "Semaphore",
    "TaskTracker",
    "Notify",
    "CancellationToken",
    "JoinHandle",
    "JoinSet",
    "Sender",
    "Receiver",
    "UnboundedSender",
    "UnboundedReceiver",
    "AtomicBool",
    "AtomicUsize",
    "AtomicU64",
    "AtomicU32",
    "AtomicI64",
    "AtomicI32",
    "AtomicU8",
    "AtomicPtr",
    "OnceLock",
    "OnceCell",
    "LazyLock",
    "DashMap",
    "DashSet",
    "Cell",
    "RefCell",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    ServiceSkip,
    RustOnlyMethod,
    RustOnlyField,
    HostDispatch,
    SessionForwarding,
    BranchType,
    WideErrorCode,
    PluginCapturedService,
    CrossScopePluginState,
    LossyServicePath,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub kind: Kind,
    pub file: String,
    pub item: String,
}

impl std::fmt::Display for Rule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: {} is {}",
            self.file,
            self.item,
            kind_name(self.kind)
        )
    }
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::ServiceSkip => "skipped with #[service(skip)]",
        Kind::RustOnlyMethod => "a Rust-only method",
        Kind::RustOnlyField => "a Rust-only field",
        Kind::HostDispatch => "a hand-written HostDispatch",
        Kind::SessionForwarding => "a Session method taking a line name",
        Kind::BranchType => "the outward Branch type",
        Kind::WideErrorCode => "a data-face error whose code is wide `string`",
        Kind::PluginCapturedService => {
            "a plugin field capturing a service directly instead of Key<T>"
        }
        Kind::CrossScopePluginState => {
            "a Session/branch plugin field holding mutable or async state across scopes"
        }
        Kind::LossyServicePath => "a #[rutis::service] method calling .to_string_lossy()",
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccessLayer {
    #[serde(default)]
    pub allow: Vec<Rule>,
    #[serde(default)]
    pub removed: Vec<String>,
}

pub fn load(root: &Path) -> Result<AccessLayer> {
    let path = root.join(FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            Ok(serde_json::from_str(&text)
                .map_err(|error| format!("{}: {error}", path.display()))?)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(AccessLayer::default()),
        Err(error) => Err(format!("{}: {error}", path.display()).into()),
    }
}

pub fn check(root: &Path) -> Result<()> {
    let mut found: BTreeMap<Rule, usize> = BTreeMap::new();
    for rule in violations(root)? {
        *found.entry(rule).or_default() += 1;
    }
    let allow = load(root)?.allow;
    if !allow.is_empty() {
        let entries = allow
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        return Err(format!("{FILE} must keep an empty allow list:\n{entries}").into());
    }
    let mut allowed: BTreeMap<Rule, usize> = BTreeMap::new();
    for rule in allow {
        *allowed.entry(rule).or_default() += 1;
    }
    let mut problems = String::new();
    for (rule, count) in &found {
        let listed = allowed.get(rule).copied().unwrap_or(0);
        if listed < *count {
            problems += &format!(
                "{} ({count} found, {listed} listed)\n",
                serde_json::to_string(rule).expect("a rule is JSON")
            );
        }
    }
    if !problems.is_empty() {
        return Err(format!(
            "access-layer violations are not in {FILE}; the list may only shrink:\n{problems}"
        )
        .into());
    }
    let mut stale = String::new();
    for (rule, listed) in &allowed {
        let count = found.get(rule).copied().unwrap_or(0);
        if count < *listed {
            stale += &format!("{rule} (listed {listed}, {count} found)\n");
        }
    }
    if !stale.is_empty() {
        return Err(format!(
            "entries of {FILE} match fewer occurrences and must be deleted:\n{stale}"
        )
        .into());
    }
    println!(
        "access layer passed ({} allowed)",
        allowed.values().sum::<usize>()
    );
    Ok(())
}

#[derive(Default)]
struct Metadata {
    services: BTreeSet<(String, String)>,
    unique_service_names: BTreeSet<String>,
    service_name_to_type: BTreeMap<String, String>,
    plugins: BTreeSet<(String, String)>,
    plugin_counts_by_crate: BTreeMap<(String, String), usize>,
    provided_services: BTreeMap<(String, String), BTreeSet<String>>,
    scoped_mounts: BTreeSet<(String, String, Option<String>, String)>,
    struct_refs: BTreeMap<(String, String), BTreeSet<String>>,
    scoped_service_names: BTreeSet<String>,
    scoped_service_types: BTreeSet<String>,
    stateful_types: BTreeSet<(String, String)>,
    unique_stateful_names: BTreeSet<String>,
}

#[derive(Default)]
struct KeyAliases {
    generic: BTreeSet<String>,
    concrete: BTreeMap<String, String>,
}

impl KeyAliases {
    fn for_items(items: &[syn::Item]) -> Self {
        let mut aliases = Self {
            generic: BTreeSet::from(["Key".to_owned()]),
            concrete: BTreeMap::new(),
        };
        collect_key_aliases(items, &mut aliases);
        aliases
    }
}

pub fn violations(root: &Path) -> Result<Vec<Rule>> {
    let mut parsed = Vec::new();
    for file in sources(root)? {
        let text = std::fs::read_to_string(&file)?;
        let ast = syn::parse_file(&text).map_err(|error| format!("{}: {error}", file.display()))?;
        let relative = file
            .strip_prefix(root)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        parsed.push((relative, ast));
    }
    let mut meta = Metadata {
        scoped_service_types: BTreeSet::from([
            "SessionLifecycle".to_owned(),
            "BranchLifecycle".to_owned(),
        ]),
        ..Metadata::default()
    };
    let mut non_test_services = BTreeSet::new();
    for (file, ast) in &parsed {
        let krate = crate_name(file);
        service_types(krate, &ast.items, &mut meta.services);
        if is_test_file(file) {
            continue;
        }
        let runtime_infra = is_runtime_assembly_file(file);
        let key_aliases = KeyAliases::for_items(&ast.items);
        collect_metadata(
            &ast.items,
            file,
            krate,
            runtime_infra,
            &key_aliases,
            &mut non_test_services,
            &mut meta,
        );
    }
    for name in &meta.scoped_service_names {
        if let Some(ty) = meta.service_name_to_type.get(name) {
            meta.scoped_service_types.insert(ty.clone());
        }
    }
    meta.unique_service_names = compute_unique_services(&non_test_services, &meta.struct_refs);
    let (stateful_types, unique_stateful_names) = compute_stateful(&meta.struct_refs);
    meta.stateful_types = stateful_types;
    meta.unique_stateful_names = unique_stateful_names;
    let mut found = Vec::new();
    for (file, ast) in &parsed {
        let krate = crate_name(file);
        let in_test = is_test_file(file);
        let key_aliases = KeyAliases::for_items(&ast.items);
        scan(
            &ast.items,
            file,
            krate,
            in_test,
            &key_aliases,
            &meta,
            &mut found,
        );
    }
    wide_error_codes(root, &mut found)?;
    found.sort();
    Ok(found)
}

fn compute_unique_services(
    services: &BTreeSet<(String, String)>,
    struct_refs: &BTreeMap<(String, String), BTreeSet<String>>,
) -> BTreeSet<String> {
    let non_service_names: BTreeSet<&str> = struct_refs
        .keys()
        .filter(|key| !services.contains(*key))
        .map(|(_, name)| name.as_str())
        .collect();
    services
        .iter()
        .map(|(_, name)| name)
        .filter(|name| !non_service_names.contains(name.as_str()))
        .cloned()
        .collect()
}

fn wide_error_codes(root: &Path, found: &mut Vec<Rule>) -> Result<()> {
    let path = root.join("npm/branch-services.d.ts");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("{}: {error}", path.display()).into()),
    };
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("export type ") else {
            continue;
        };
        let Some((name, after)) = rest.split_once(" = RustError<") else {
            continue;
        };
        let name = name.trim();
        if name == "ErrorThrown" {
            continue;
        }
        let mut args = after.trim().trim_end_matches('>').split(',');
        let _error_name = args.next();
        if args.next().is_some_and(|code| code.trim() == "string") {
            found.push(Rule {
                kind: Kind::WideErrorCode,
                file: "npm/branch-services.d.ts".into(),
                item: name.to_owned(),
            });
        }
    }
    Ok(())
}

pub(crate) fn is_test_file(file: &str) -> bool {
    file.ends_with("/tests.rs")
        || file.ends_with("/testing.rs")
        || file.contains("/tests/")
        || file.contains("/tests_")
}

fn is_runtime_assembly_file(file: &str) -> bool {
    matches!(
        file,
        "crates/dim-agent-runtime/src/assembly.rs" | "crates/dim-agent-runtime/src/parts.rs"
    )
}

pub(crate) fn is_cfg_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("cfg") {
            return false;
        }
        let mut test_only = false;
        let parsed = attr.parse_nested_meta(|meta| {
            test_only = cfg_meta_is_test_only(&meta)?;
            Ok(())
        });
        parsed.is_ok() && test_only
    })
}

fn cfg_meta_is_test_only(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<bool> {
    if meta.path.is_ident("test") {
        return Ok(true);
    }
    if meta.path.is_ident("feature") {
        let value: syn::LitStr = meta.value()?.parse()?;
        return Ok(value.value() == "testing");
    }
    if meta.path.is_ident("all") {
        let mut any_test = false;
        meta.parse_nested_meta(|inner| {
            if cfg_meta_is_test_only(&inner)? {
                any_test = true;
            }
            Ok(())
        })?;
        return Ok(any_test);
    }
    if meta.path.is_ident("any") {
        let mut count = 0usize;
        let mut all_test = true;
        meta.parse_nested_meta(|inner| {
            count += 1;
            if !cfg_meta_is_test_only(&inner)? {
                all_test = false;
            }
            Ok(())
        })?;
        return Ok(count > 0 && all_test);
    }
    if meta.path.is_ident("not") {
        meta.parse_nested_meta(|inner| {
            let _ = cfg_meta_is_test_only(&inner)?;
            Ok(())
        })?;
        return Ok(false);
    }
    if meta.input.peek(syn::Token![=]) {
        let _: syn::Expr = meta.value()?.parse()?;
    } else if meta.input.peek(syn::token::Paren) {
        meta.parse_nested_meta(|inner| {
            let _ = cfg_meta_is_test_only(&inner)?;
            Ok(())
        })?;
    }
    Ok(false)
}

fn collect_key_aliases(items: &[syn::Item], aliases: &mut KeyAliases) {
    fn walk_tree(tree: &syn::UseTree, generic: &mut BTreeSet<String>) {
        match tree {
            syn::UseTree::Rename(rename) if rename.ident == "Key" => {
                generic.insert(rename.rename.to_string());
            }
            syn::UseTree::Path(path) => walk_tree(&path.tree, generic),
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    walk_tree(item, generic);
                }
            }
            _ => {}
        }
    }
    for item in items {
        match item {
            syn::Item::Use(item_use) => walk_tree(&item_use.tree, &mut aliases.generic),
            syn::Item::Mod(module) if !is_cfg_test(&module.attrs) => {
                if let Some((_, items)) = &module.content {
                    collect_key_aliases(items, aliases);
                }
            }
            _ => {}
        }
    }
    for item in items {
        if let syn::Item::Type(alias) = item
            && !is_cfg_test(&alias.attrs)
            && let syn::Type::Path(path) = &*alias.ty
            && let Some(last) = path.path.segments.last()
            && matches!(last.arguments, syn::PathArguments::AngleBracketed(_))
            && aliases.generic.contains(&last.ident.to_string())
        {
            if alias.generics.params.is_empty() {
                if let Some(target) = first_type_arg(&last.arguments) {
                    aliases.concrete.insert(alias.ident.to_string(), target);
                }
            } else {
                aliases.generic.insert(alias.ident.to_string());
            }
        }
    }
}

fn collect_metadata(
    items: &[syn::Item],
    file: &str,
    crate_name: &str,
    runtime_infra: bool,
    key_aliases: &KeyAliases,
    non_test_services: &mut BTreeSet<(String, String)>,
    meta: &mut Metadata,
) {
    for item in items {
        match item {
            syn::Item::Mod(module) if !is_cfg_test(&module.attrs) => {
                if let Some((_, items)) = &module.content {
                    collect_metadata(
                        items,
                        file,
                        crate_name,
                        runtime_infra,
                        key_aliases,
                        non_test_services,
                        meta,
                    );
                }
            }
            syn::Item::Struct(structure) if !is_cfg_test(&structure.attrs) => {
                let entry = meta
                    .struct_refs
                    .entry((crate_name.to_owned(), structure.ident.to_string()))
                    .or_default();
                for field in &structure.fields {
                    collect_type_idents(&field.ty, key_aliases, entry);
                }
            }
            syn::Item::Enum(enumeration) if !is_cfg_test(&enumeration.attrs) => {
                let entry = meta
                    .struct_refs
                    .entry((crate_name.to_owned(), enumeration.ident.to_string()))
                    .or_default();
                for variant in &enumeration.variants {
                    for field in &variant.fields {
                        collect_type_idents(&field.ty, key_aliases, entry);
                    }
                }
            }
            syn::Item::Type(alias) if !is_cfg_test(&alias.attrs) => {
                let entry = meta
                    .struct_refs
                    .entry((crate_name.to_owned(), alias.ident.to_string()))
                    .or_default();
                collect_type_idents(&alias.ty, key_aliases, entry);
            }
            syn::Item::Impl(block) if !is_cfg_test(&block.attrs) => {
                let ty = crate::types::type_name(&block.self_ty);
                if block.attrs.iter().any(crate::types::is_service) && !ty.is_empty() {
                    non_test_services.insert((crate_name.to_owned(), ty.clone()));
                    meta.service_name_to_type
                        .insert(crate::types::service_name(block), ty.clone());
                }
                let is_plugin_impl = !runtime_infra
                    && block
                        .trait_
                        .as_ref()
                        .and_then(|(_, path, _)| path.segments.last())
                        .is_some_and(|segment| {
                            matches!(segment.ident.to_string().as_str(), "DynPlugin" | "Plugin")
                        })
                    && !ty.is_empty();
                if is_plugin_impl && meta.plugins.insert((file.to_owned(), ty.clone())) {
                    *meta
                        .plugin_counts_by_crate
                        .entry((crate_name.to_owned(), ty.clone()))
                        .or_default() += 1;
                }
                let mut visitor = RegistrationVisitor {
                    file,
                    crate_name,
                    self_ty: if ty.is_empty() { None } else { Some(&ty) },
                    scoped_mounts: &mut meta.scoped_mounts,
                    scoped_service_names: &mut meta.scoped_service_names,
                    scoped_service_types: &mut meta.scoped_service_types,
                };
                let mut provider = ProvidedServiceVisitor {
                    types: BTreeSet::new(),
                };
                for item in &block.items {
                    if let syn::ImplItem::Fn(function) = item
                        && !is_cfg_test(&function.attrs)
                    {
                        visitor.visit_block(&function.block);
                        if is_plugin_impl {
                            provider.visit_block(&function.block);
                        }
                    }
                }
                if is_plugin_impl && !provider.types.is_empty() {
                    meta.provided_services
                        .entry((file.to_owned(), ty))
                        .or_default()
                        .extend(provider.types);
                }
            }
            syn::Item::Fn(function) if !is_cfg_test(&function.attrs) => {
                let mut visitor = RegistrationVisitor {
                    file,
                    crate_name,
                    self_ty: None,
                    scoped_mounts: &mut meta.scoped_mounts,
                    scoped_service_names: &mut meta.scoped_service_names,
                    scoped_service_types: &mut meta.scoped_service_types,
                };
                visitor.visit_block(&function.block);
            }
            _ => {}
        }
    }
}

struct ProvidedServiceVisitor {
    types: BTreeSet<String>,
}

impl<'ast> Visit<'ast> for ProvidedServiceVisitor {
    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        if matches!(
            node.method.to_string().as_str(),
            "provide" | "provide_as" | "provide_at"
        ) && let Some(turbofish) = &node.turbofish
        {
            for arg in &turbofish.args {
                if let syn::GenericArgument::Type(ty) = arg {
                    let name = crate::types::type_name(ty);
                    if !name.is_empty() {
                        self.types.insert(name);
                    }
                }
            }
        }
        visit::visit_expr_method_call(self, node);
    }
}

struct RegistrationVisitor<'a> {
    file: &'a str,
    crate_name: &'a str,
    self_ty: Option<&'a str>,
    scoped_mounts: &'a mut BTreeSet<(String, String, Option<String>, String)>,
    scoped_service_names: &'a mut BTreeSet<String>,
    scoped_service_types: &'a mut BTreeSet<String>,
}

impl<'ast> Visit<'ast> for RegistrationVisitor<'_> {
    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        let method = node.method.to_string();
        if method == "register_shared_instance" {
            let mut args = node.args.iter();
            if let (Some(name_arg), Some(group_arg)) = (args.next(), args.next())
                && is_scoped_group(group_arg)
            {
                record_registered_service(
                    name_arg,
                    self.scoped_service_names,
                    self.scoped_service_types,
                );
            }
        }
        let mounts_scoped = matches!(
            method.as_str(),
            "session_extension_part" | "branch_extension_part"
        ) || (matches!(method.as_str(), "session" | "branch")
            && node.args.len() >= 2)
            || node.args.iter().any(is_scoped_part_scope);
        if mounts_scoped {
            let mut collector = ConstructedTypeCollector {
                self_ty: self.self_ty,
                types: BTreeSet::new(),
            };
            for arg in &node.args {
                collector.visit_expr(arg);
            }
            for (module_hint, ty) in collector.types {
                self.scoped_mounts.insert((
                    self.crate_name.to_owned(),
                    self.file.to_owned(),
                    module_hint,
                    ty,
                ));
            }
        }
        visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        let mut mounts_scoped = node.args.iter().any(is_scoped_part_scope);
        if let syn::Expr::Path(path) = &*node.func
            && let Some(last) = path.path.segments.last()
        {
            match last.ident.to_string().as_str() {
                "register" | "register_instance" | "register_keyed" => {
                    if node.args.iter().any(is_scoped_group)
                        && let Some(ty) = first_type_arg(&last.arguments)
                    {
                        self.scoped_service_types.insert(ty);
                    }
                }
                "register_shared_instance" => {
                    let mut args = node.args.iter();
                    if let (Some(name_arg), Some(group_arg)) = (args.next(), args.next())
                        && is_scoped_group(group_arg)
                    {
                        record_registered_service(
                            name_arg,
                            self.scoped_service_names,
                            self.scoped_service_types,
                        );
                    }
                }
                "session_extension_part" | "branch_extension_part" => {
                    mounts_scoped = true;
                }
                _ => {}
            }
        }
        if mounts_scoped {
            let mut collector = ConstructedTypeCollector {
                self_ty: self.self_ty,
                types: BTreeSet::new(),
            };
            for arg in &node.args {
                collector.visit_expr(arg);
            }
            for (module_hint, ty) in collector.types {
                self.scoped_mounts.insert((
                    self.crate_name.to_owned(),
                    self.file.to_owned(),
                    module_hint,
                    ty,
                ));
            }
        }
        visit::visit_expr_call(self, node);
    }
}

struct ConstructedTypeCollector<'a> {
    self_ty: Option<&'a str>,
    types: BTreeSet<(Option<String>, String)>,
}

fn module_hint(segments: &[String], ty_index: usize) -> Option<String> {
    if ty_index == 0 {
        return None;
    }
    let prev = &segments[ty_index - 1];
    if matches!(prev.as_str(), "crate" | "super" | "self")
        || prev.chars().next().is_none_or(char::is_uppercase)
    {
        return None;
    }
    Some(prev.clone())
}

impl<'ast> Visit<'ast> for ConstructedTypeCollector<'_> {
    fn visit_expr_struct(&mut self, node: &'ast syn::ExprStruct) {
        let segments: Vec<String> = node
            .path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect();
        if let Some(last) = segments.last() {
            if last == "Self" {
                if let Some(self_ty) = self.self_ty {
                    self.types.insert((None, self_ty.to_owned()));
                }
            } else {
                let hint = module_hint(&segments, segments.len() - 1);
                self.types.insert((hint, last.clone()));
            }
        }
        visit::visit_expr_struct(self, node);
    }

    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = &*node.func {
            let segments: Vec<String> = path
                .path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect();
            if let Some(last) = segments.last() {
                if last.chars().next().is_some_and(char::is_uppercase) {
                    if last == "Self" {
                        if let Some(self_ty) = self.self_ty {
                            self.types.insert((None, self_ty.to_owned()));
                        }
                    } else {
                        let hint = module_hint(&segments, segments.len() - 1);
                        self.types.insert((hint, last.clone()));
                    }
                } else if segments.len() >= 2 {
                    let owner_index = segments.len() - 2;
                    let owner = &segments[owner_index];
                    if owner == "Self" {
                        if last == "new"
                            && let Some(self_ty) = self.self_ty
                        {
                            self.types.insert((None, self_ty.to_owned()));
                        }
                    } else if owner.chars().next().is_some_and(char::is_uppercase) {
                        let hint = module_hint(&segments, owner_index);
                        self.types.insert((hint, owner.clone()));
                    }
                }
            }
        }
        visit::visit_expr_call(self, node);
    }

    fn visit_expr_path(&mut self, node: &'ast syn::ExprPath) {
        let segments: Vec<String> = node
            .path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect();
        if let Some(last) = segments.last()
            && last != "Self"
            && last.chars().next().is_some_and(char::is_uppercase)
        {
            let hint = module_hint(&segments, segments.len() - 1);
            self.types.insert((hint, last.clone()));
        }
        visit::visit_expr_path(self, node);
    }
}

fn file_matches_module(file: &str, module: &str) -> bool {
    let path = Path::new(file);
    let stem = path.file_stem().and_then(|s| s.to_str());
    if stem == Some(module) {
        return true;
    }
    stem == Some("mod")
        && path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            == Some(module)
}

fn is_mounted_scoped(meta: &Metadata, crate_name: &str, file: &str, struct_name: &str) -> bool {
    let unique_in_crate = meta
        .plugin_counts_by_crate
        .get(&(crate_name.to_owned(), struct_name.to_owned()))
        .copied()
        .unwrap_or(0)
        <= 1;
    meta.scoped_mounts
        .iter()
        .any(|(krate, mount_file, hint, ty)| {
            if krate != crate_name || ty != struct_name {
                return false;
            }
            match hint {
                Some(module) => file_matches_module(file, module),
                None => mount_file == file || unique_in_crate,
            }
        })
}

fn is_scoped_part_scope(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Path(path) => {
            let segments: Vec<String> = path
                .path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect();
            matches!(
                segments.as_slice(),
                [.., scope, variant]
                    if scope == "PartScope" && matches!(variant.as_str(), "Session" | "Branch")
            )
        }
        syn::Expr::Reference(reference) => is_scoped_part_scope(&reference.expr),
        _ => false,
    }
}

fn is_scoped_group(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Path(path) => path.path.segments.last().is_some_and(|segment| {
            matches!(
                segment.ident.to_string().as_str(),
                "session" | "branch" | "SESSION_GROUP" | "BRANCH_GROUP"
            )
        }),
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(text),
            ..
        }) => matches!(text.value().as_str(), "session" | "branch"),
        syn::Expr::Call(call) => call.args.iter().any(is_scoped_group),
        syn::Expr::Reference(reference) => is_scoped_group(&reference.expr),
        _ => false,
    }
}

fn record_registered_service(
    expr: &syn::Expr,
    names: &mut BTreeSet<String>,
    types: &mut BTreeSet<String>,
) {
    match expr {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(name),
            ..
        }) => {
            names.insert(name.value());
        }
        syn::Expr::Call(call) => {
            if let syn::Expr::Path(path) = &*call.func
                && let Some(last) = path.path.segments.last()
                && last.ident == "name_of"
                && let Some(ty) = first_type_arg(&last.arguments)
            {
                types.insert(ty);
            }
        }
        syn::Expr::Reference(reference) => record_registered_service(&reference.expr, names, types),
        _ => {}
    }
}

fn first_type_arg(arguments: &syn::PathArguments) -> Option<String> {
    let syn::PathArguments::AngleBracketed(arguments) = arguments else {
        return None;
    };
    arguments.args.iter().find_map(|argument| {
        let syn::GenericArgument::Type(ty) = argument else {
            return None;
        };
        let name = crate::types::type_name(ty);
        if name.is_empty() { None } else { Some(name) }
    })
}

fn is_generic_key_segment(segment: &syn::PathSegment, key_aliases: &KeyAliases) -> bool {
    matches!(segment.arguments, syn::PathArguments::AngleBracketed(_))
        && key_aliases.generic.contains(&segment.ident.to_string())
}

fn collect_type_idents(ty: &syn::Type, key_aliases: &KeyAliases, out: &mut BTreeSet<String>) {
    match ty {
        syn::Type::Path(path) => {
            let Some(last) = path.path.segments.last() else {
                return;
            };
            let ident = last.ident.to_string();
            if ident == "PhantomData"
                || is_generic_key_segment(last, key_aliases)
                || key_aliases.concrete.contains_key(&ident)
            {
                return;
            }
            out.insert(ident);
            if let syn::PathArguments::AngleBracketed(args) = &last.arguments {
                for arg in &args.args {
                    if let syn::GenericArgument::Type(inner) = arg {
                        collect_type_idents(inner, key_aliases, out);
                    }
                }
            }
        }
        syn::Type::Reference(reference) => collect_type_idents(&reference.elem, key_aliases, out),
        syn::Type::Tuple(tuple) => {
            for elem in &tuple.elems {
                collect_type_idents(elem, key_aliases, out);
            }
        }
        syn::Type::Array(array) => collect_type_idents(&array.elem, key_aliases, out),
        syn::Type::Slice(slice) => collect_type_idents(&slice.elem, key_aliases, out),
        syn::Type::Paren(paren) => collect_type_idents(&paren.elem, key_aliases, out),
        syn::Type::Group(group) => collect_type_idents(&group.elem, key_aliases, out),
        syn::Type::Ptr(ptr) => collect_type_idents(&ptr.elem, key_aliases, out),
        _ => {}
    }
}

fn collect_key_targets(ty: &syn::Type, key_aliases: &KeyAliases, out: &mut BTreeSet<String>) {
    match ty {
        syn::Type::Path(path) => {
            let Some(last) = path.path.segments.last() else {
                return;
            };
            if is_generic_key_segment(last, key_aliases) {
                if let Some(target) = first_type_arg(&last.arguments) {
                    out.insert(target);
                }
                return;
            }
            if let Some(target) = key_aliases.concrete.get(&last.ident.to_string()) {
                out.insert(target.clone());
                return;
            }
            if let syn::PathArguments::AngleBracketed(args) = &last.arguments {
                for arg in &args.args {
                    if let syn::GenericArgument::Type(inner) = arg {
                        collect_key_targets(inner, key_aliases, out);
                    }
                }
            }
        }
        syn::Type::Reference(reference) => collect_key_targets(&reference.elem, key_aliases, out),
        syn::Type::Tuple(tuple) => {
            for elem in &tuple.elems {
                collect_key_targets(elem, key_aliases, out);
            }
        }
        syn::Type::Array(array) => collect_key_targets(&array.elem, key_aliases, out),
        syn::Type::Slice(slice) => collect_key_targets(&slice.elem, key_aliases, out),
        syn::Type::Paren(paren) => collect_key_targets(&paren.elem, key_aliases, out),
        syn::Type::Group(group) => collect_key_targets(&group.elem, key_aliases, out),
        _ => {}
    }
}

fn compute_stateful(
    struct_refs: &BTreeMap<(String, String), BTreeSet<String>>,
) -> (BTreeSet<(String, String)>, BTreeSet<String>) {
    let primitives: BTreeSet<&str> = STATEFUL_PRIMITIVES.iter().copied().collect();
    let mut stateful: BTreeSet<(String, String)> = BTreeSet::new();
    let mut all_names: BTreeMap<String, usize> = BTreeMap::new();
    for (_, name) in struct_refs.keys() {
        *all_names.entry(name.clone()).or_default() += 1;
    }
    loop {
        let mut stateful_counts: BTreeMap<String, usize> = BTreeMap::new();
        for (_, name) in &stateful {
            *stateful_counts.entry(name.clone()).or_default() += 1;
        }
        let unique: BTreeSet<String> = stateful_counts
            .into_iter()
            .filter(|(name, count)| all_names.get(name).copied().unwrap_or(0) == *count)
            .map(|(name, _)| name)
            .collect();
        let mut changed = false;
        for (key @ (krate, _), refs) in struct_refs {
            if stateful.contains(key) {
                continue;
            }
            let hits = refs.iter().any(|ident| {
                primitives.contains(ident.as_str())
                    || stateful.contains(&(krate.clone(), ident.clone()))
                    || unique.contains(ident)
            });
            if hits {
                stateful.insert(key.clone());
                changed = true;
            }
        }
        if !changed {
            return (stateful, unique);
        }
    }
}

struct LossyPathFinder {
    found: bool,
}

impl<'ast> Visit<'ast> for LossyPathFinder {
    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        if node.method == "to_string_lossy" {
            self.found = true;
            return;
        }
        visit::visit_expr_method_call(self, node);
    }

    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if !is_cfg_test(&node.attrs) {
            visit::visit_item_mod(self, node);
        }
    }
}

fn service_types(crate_name: &str, items: &[syn::Item], services: &mut BTreeSet<(String, String)>) {
    for item in items {
        match item {
            syn::Item::Impl(block) if block.attrs.iter().any(crate::types::is_service) => {
                services.insert((
                    crate_name.to_owned(),
                    crate::types::type_name(&block.self_ty),
                ));
            }
            syn::Item::Mod(module) => {
                if let Some((_, items)) = &module.content {
                    service_types(crate_name, items, services);
                }
            }
            _ => {}
        }
    }
}

fn sources(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let crates = root.join("crates");
    if !crates.is_dir() {
        return Ok(files);
    }
    for entry in std::fs::read_dir(&crates)? {
        let directory = entry?.path().join("src");
        if directory.is_dir() {
            collect(&directory, &mut files)?;
        }
    }
    files.sort();
    Ok(files)
}

fn collect(directory: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            collect(&path, files)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
    Ok(())
}

fn scan(
    items: &[syn::Item],
    file: &str,
    crate_name: &str,
    in_test: bool,
    key_aliases: &KeyAliases,
    meta: &Metadata,
    found: &mut Vec<Rule>,
) {
    let declared = |ty: &str| {
        meta.services
            .contains(&(crate_name.to_owned(), ty.to_owned()))
    };
    let rule = |kind, item: String| Rule {
        kind,
        file: file.to_owned(),
        item,
    };
    for item in items {
        match item {
            syn::Item::Mod(module) => {
                if let Some((_, items)) = &module.content {
                    scan(
                        items,
                        file,
                        crate_name,
                        in_test || is_cfg_test(&module.attrs),
                        key_aliases,
                        meta,
                        found,
                    );
                }
            }
            syn::Item::Struct(structure) => {
                let struct_name = structure.ident.to_string();
                if declared(&struct_name) && !serializes(&structure.attrs) {
                    for (index, field) in structure.fields.iter().enumerate() {
                        if !outward(&field.vis) {
                            continue;
                        }
                        let name = match &field.ident {
                            Some(ident) => ident.to_string(),
                            None => index.to_string(),
                        };
                        found.push(rule(Kind::RustOnlyField, format!("{struct_name}::{name}")));
                    }
                }
                if !in_test
                    && !is_cfg_test(&structure.attrs)
                    && meta
                        .plugins
                        .contains(&(file.to_owned(), struct_name.clone()))
                {
                    let mut key_targets = BTreeSet::new();
                    for field in &structure.fields {
                        collect_key_targets(&field.ty, key_aliases, &mut key_targets);
                    }
                    let is_scoped_plugin = is_mounted_scoped(meta, crate_name, file, &struct_name)
                        || key_targets
                            .iter()
                            .any(|target| meta.scoped_service_types.contains(target));
                    let provided = meta
                        .provided_services
                        .get(&(file.to_owned(), struct_name.clone()));
                    for (index, field) in structure.fields.iter().enumerate() {
                        let name = match &field.ident {
                            Some(ident) => ident.to_string(),
                            None => index.to_string(),
                        };
                        let mut idents = BTreeSet::new();
                        collect_type_idents(&field.ty, key_aliases, &mut idents);
                        let captured_service = idents.iter().any(|ident| {
                            ident != &struct_name
                                && !provided.is_some_and(|set| set.contains(ident))
                                && (meta
                                    .services
                                    .contains(&(crate_name.to_owned(), ident.clone()))
                                    || meta.unique_service_names.contains(ident))
                        });
                        if captured_service {
                            found.push(rule(
                                Kind::PluginCapturedService,
                                format!("{struct_name}::{name}"),
                            ));
                        } else if is_scoped_plugin {
                            let carries_state = idents.iter().any(|ident| {
                                STATEFUL_PRIMITIVES.contains(&ident.as_str())
                                    || meta
                                        .stateful_types
                                        .contains(&(crate_name.to_owned(), ident.clone()))
                                    || meta.unique_stateful_names.contains(ident)
                            });
                            if carries_state {
                                found.push(rule(
                                    Kind::CrossScopePluginState,
                                    format!("{struct_name}::{name}"),
                                ));
                            }
                        }
                    }
                }
                if matches!(structure.vis, syn::Visibility::Public(_))
                    && structure.ident == "Branch"
                {
                    found.push(rule(Kind::BranchType, "Branch".into()));
                }
            }
            syn::Item::Impl(block) => {
                let ty = crate::types::type_name(&block.self_ty);
                let service = block.attrs.iter().any(crate::types::is_service);
                for method in &block.items {
                    let syn::ImplItem::Fn(method) = method else {
                        continue;
                    };
                    if service {
                        let skipped = method
                            .attrs
                            .iter()
                            .any(|attr| crate::types::is_service(attr) && skips(attr));
                        if skipped {
                            found.push(rule(
                                Kind::ServiceSkip,
                                format!("{ty}::{}", method.sig.ident),
                            ));
                        } else if !in_test
                            && !is_cfg_test(&block.attrs)
                            && !is_cfg_test(&method.attrs)
                        {
                            let mut finder = LossyPathFinder { found: false };
                            finder.visit_block(&method.block);
                            if finder.found {
                                found.push(rule(
                                    Kind::LossyServicePath,
                                    format!("{ty}::{}", method.sig.ident),
                                ));
                            }
                        }
                    } else if declared(&ty)
                        && outward(&method.vis)
                        && method.sig.receiver().is_some()
                        && !installs_part_generator(file, &ty, &method.sig)
                    {
                        found.push(rule(
                            Kind::RustOnlyMethod,
                            format!("{ty}::{}", method.sig.ident),
                        ));
                    }
                }
                if block
                    .trait_
                    .as_ref()
                    .and_then(|(_, path, _)| path.segments.last())
                    .is_some_and(|segment| segment.ident == "HostDispatch")
                {
                    found.push(rule(Kind::HostDispatch, ty.clone()));
                }
                if block.trait_.is_none() && ty == "Session" {
                    for method in &block.items {
                        let syn::ImplItem::Fn(method) = method else {
                            continue;
                        };
                        let named_line = method.sig.inputs.iter().any(|input| {
                            matches!(input, syn::FnArg::Typed(typed)
                                if matches!(&*typed.pat, syn::Pat::Ident(ident) if ident.ident == "branch"))
                        });
                        if named_line {
                            found.push(rule(
                                Kind::SessionForwarding,
                                format!("Session::{}", method.sig.ident),
                            ));
                        }
                    }
                }
            }
            syn::Item::Enum(item)
                if matches!(item.vis, syn::Visibility::Public(_)) && item.ident == "Branch" =>
            {
                found.push(rule(Kind::BranchType, "Branch".into()));
            }
            _ => {}
        }
    }
}

fn installs_part_generator(file: &str, ty: &str, method: &syn::Signature) -> bool {
    if file != "crates/dim-agent-runtime/src/parts.rs"
        || ty != "PartRegistry"
        || method.ident != "register"
    {
        return false;
    }
    let Some(syn::FnArg::Typed(generator)) = method.inputs.last() else {
        return false;
    };
    let syn::Type::ImplTrait(generator) = &*generator.ty else {
        return false;
    };
    let creates_part: syn::TypeParamBound =
        syn::parse_quote!(Fn(&Mount<'_>) -> Result<Option<Box<dyn DynPlugin>>, Error>);
    generator.bounds.iter().any(|bound| *bound == creates_part)
}

fn crate_name(file: &str) -> &str {
    file.strip_prefix("crates/")
        .and_then(|rest| rest.split_once('/'))
        .map(|(name, _)| name)
        .unwrap_or(file)
}

fn serializes(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("derive")
            && attr
                .parse_args_with(
                    syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
                )
                .is_ok_and(|derives| {
                    derives.iter().any(|derive| {
                        derive
                            .segments
                            .last()
                            .is_some_and(|segment| segment.ident == "Serialize")
                    })
                })
    })
}

fn outward(visibility: &syn::Visibility) -> bool {
    match visibility {
        syn::Visibility::Public(_) => true,
        syn::Visibility::Restricted(restricted) => restricted.path.is_ident("crate"),
        syn::Visibility::Inherited => false,
    }
}

fn skips(attr: &syn::Attribute) -> bool {
    attr.parse_args::<syn::Ident>()
        .is_ok_and(|argument| argument == "skip")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_runtime_part_generator_is_outside_the_data_face() {
        let root = std::env::temp_dir().join(format!("dim-access-parts-{}", std::process::id()));
        let source = r#"
            #[service] impl PartRegistry { pub fn register_definition(&self) {} }
            impl PartRegistry {
                pub fn register(
                    &self, generator: impl Fn(&Mount<'_>) -> Result<Option<Box<dyn DynPlugin>>, Error>
                ) {}
                pub fn lookup(&self) {}
            }
        "#;
        let file = "crates/dim-agent-runtime/src/parts.rs";
        let other = "crates/other/src/parts.rs";
        for path in [file, other] {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, source).unwrap();
        }
        let methods = |path: &str| {
            violations(&root)
                .unwrap()
                .into_iter()
                .filter(|rule| rule.file == path && rule.kind == Kind::RustOnlyMethod)
                .map(|rule| rule.item)
                .collect::<Vec<_>>()
        };
        assert_eq!(methods(file), ["PartRegistry::lookup"]);
        let business = ["PartRegistry::lookup", "PartRegistry::register"];
        assert_eq!(methods(other), business);
        std::fs::write(
            root.join(file),
            source.replace("Box<dyn DynPlugin>", "Order"),
        )
        .unwrap();
        assert_eq!(methods(file), business);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn temp_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("dim-access-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn wide_error_code_flags_string_and_allows_unions_and_rutis_error() {
        let root = temp_root("wide-error");
        let file = root.join("npm/branch-services.d.ts");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            r#"
export type ErrorThrown = RustError<"Error", string, Error>
export type ClosedErrorThrown = RustError<"ClosedError", "not_found" | "invalid", ClosedError>
export type WideErrorThrown = RustError<"WideError", string, WideError>
"#,
        )
        .unwrap();
        let found: Vec<String> = violations(&root)
            .unwrap()
            .into_iter()
            .filter(|rule| rule.kind == Kind::WideErrorCode)
            .map(|rule| rule.item)
            .collect();
        assert_eq!(found, ["WideErrorThrown"]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn plugin_captured_service_flags_direct_service_and_allows_keys_and_aliases() {
        let root = temp_root("captured-service");
        let path = root.join("crates/demo/src/lib.rs");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"
use rutis::host::Key as ServiceKey;

type ConcreteKey = Key<DemoService>;

pub struct DemoService;
#[rutis::service]
impl DemoService {
    pub fn ping(&self) -> bool { true }
}

struct GoodPlugin {
    a: Key<DemoService>,
    b: Option<ServiceKey<DemoService>>,
    c: ConcreteKey,
}
impl DynPlugin for GoodPlugin {}

struct OwnerPlugin(Arc<DemoService>);
impl Plugin for OwnerPlugin {
    async fn apply(&self, ctx: &Ctx, (): ()) -> rutis::Result {
        ctx.provide_as::<DemoService>(self.0.clone())?;
        Ok(())
    }
}

struct BadPlugin {
    direct: Arc<DemoService>,
    optional: Option<Arc<DemoService>>,
    key: Key<DemoService>,
}
impl DynPlugin for BadPlugin {}
"#,
        )
        .unwrap();
        let found: Vec<String> = violations(&root)
            .unwrap()
            .into_iter()
            .filter(|rule| rule.kind == Kind::PluginCapturedService)
            .map(|rule| rule.item)
            .collect();
        assert_eq!(found, ["BadPlugin::direct", "BadPlugin::optional"]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cross_scope_plugin_state_flags_scoped_state_and_allows_configs_and_process_plugins() {
        let root = temp_root("cross-scope-state");
        let path = root.join("crates/demo/src/lib.rs");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"
type SharedCounter = Arc<Mutex<u64>>;

struct ImmutableConfig {
    root: PathBuf,
    limit: usize,
}

struct ProgramSlots {
    permits: Semaphore,
}

struct ProcessPlugin {
    slots: Arc<ProgramSlots>,
    ready: Arc<AtomicBool>,
}
impl ProcessPlugin {
    fn make_session() -> Box<dyn DynPlugin> { todo!() }
}
impl DynPlugin for ProcessPlugin {
    fn apply(&self, ctx: &Ctx) {
        parts.register(ctx, PartScope::Session, "child", |_| Ok(Some(Self::make_session())));
    }
}

struct BranchPlugin {
    branch: Key<BranchLifecycle>,
    config: Arc<ImmutableConfig>,
    slots: Arc<ProgramSlots>,
    counter: SharedCounter,
}
impl DynPlugin for BranchPlugin {}

struct MountedSessionPlugin {
    lock: Arc<RwLock<String>>,
    config: ImmutableConfig,
}
impl DynPlugin for MountedSessionPlugin {}

struct ExtensionPart {
    state: Arc<Mutex<u64>>,
}
impl Plugin for ExtensionPart {}

#[cfg(any(test, unix))]
struct UnixBranchPlugin {
    branch: Key<BranchLifecycle>,
    lock: Arc<Mutex<u64>>,
}
#[cfg(any(test, unix))]
impl DynPlugin for UnixBranchPlugin {}

fn mount(parts: &PartRegistry, builder: &mut AgentBuilder, ctx: &Ctx) {
    parts.register(ctx, PartScope::Session, "demo", |_| {
        Ok(Some(Box::new(MountedSessionPlugin {
            lock: Arc::new(RwLock::new(String::new())),
            config: ImmutableConfig { root: PathBuf::new(), limit: 1 },
        })))
    });
    builder.session_extension_part("g", "ext", |_, _| {
        Ok(Box::new(ExtensionPart { state: Arc::new(Mutex::new(0)) }))
    });
}

#[cfg(any(test, feature = "testing"))]
struct TestingOnlyBranchPlugin {
    branch: Key<BranchLifecycle>,
    lock: Arc<Mutex<u64>>,
}
#[cfg(any(test, feature = "testing"))]
impl DynPlugin for TestingOnlyBranchPlugin {}

#[cfg(test)]
mod tests {
    struct TestBranchPlugin {
        branch: Key<BranchLifecycle>,
        lock: Arc<Mutex<u64>>,
    }
    impl DynPlugin for TestBranchPlugin {}
}
"#,
        )
        .unwrap();
        let found: Vec<String> = violations(&root)
            .unwrap()
            .into_iter()
            .filter(|rule| rule.kind == Kind::CrossScopePluginState)
            .map(|rule| rule.item)
            .collect();
        assert_eq!(
            found,
            [
                "BranchPlugin::counter",
                "BranchPlugin::slots",
                "ExtensionPart::state",
                "MountedSessionPlugin::lock",
                "UnixBranchPlugin::lock",
            ]
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lossy_service_path_flags_service_impl_and_allows_non_service_helpers() {
        let root = temp_root("lossy-path");
        let path = root.join("crates/demo/src/lib.rs");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"
pub struct DemoFace;
#[rutis::service]
impl DemoFace {
    pub fn bad(&self, path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }
    #[service(skip)]
    pub fn skipped(&self, path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }
    pub fn good(&self, path: &Path) -> Option<String> {
        path.to_str().map(str::to_owned)
    }
}

fn non_service_helper(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
"#,
        )
        .unwrap();
        let found: Vec<String> = violations(&root)
            .unwrap()
            .into_iter()
            .filter(|rule| rule.kind == Kind::LossyServicePath)
            .map(|rule| rule.item)
            .collect();
        assert_eq!(found, ["DemoFace::bad"]);
        std::fs::remove_dir_all(root).unwrap();
    }
}
