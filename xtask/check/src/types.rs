use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const CONDITIONAL_PROCESS_SERVICES: &[&str] =
    &["collaborationMember", "dimAccount", "envManifest"];

fn file(root: &Path) -> PathBuf {
    root.join("npm/branch-services.d.ts")
}

fn existing_scope_map(text: &str) -> BTreeMap<String, &'static str> {
    let mut map = BTreeMap::new();
    for (section, group) in [
        ("export type ProcessServices = {", "process"),
        ("export type SessionServices = {", "session"),
        ("export type BranchServices = {", "branch"),
    ] {
        let Some(start) = text.find(section) else {
            continue;
        };
        for line in text[start + section.len()..].lines() {
            let line = line.trim();
            if line == "}" {
                break;
            }
            if let Some(name) = line.split(':').next().map(str::trim)
                && !name.is_empty()
            {
                map.insert(name.to_owned(), group);
            }
        }
    }
    map
}

#[derive(Debug)]
struct ScopedPartitions {
    process: Vec<(String, String)>,
    session: Vec<(String, String)>,
    branch: Vec<(String, String)>,
}

fn partition_exported_services(
    exported: &BTreeMap<&str, &str>,
    scopes: &BTreeMap<String, &'static str>,
) -> Result<ScopedPartitions> {
    let mut process_services = Vec::new();
    let mut session_services = Vec::new();
    let mut branch_services = Vec::new();
    let mut unknown = Vec::new();
    for (name, ty) in exported {
        let group = scopes.get(*name).copied().or_else(|| {
            CONDITIONAL_PROCESS_SERVICES
                .contains(name)
                .then_some("process")
        });
        let entry = ((*name).to_owned(), (*ty).to_owned());
        match group {
            Some("process") => process_services.push(entry),
            Some("session") => session_services.push(entry),
            Some("branch") => branch_services.push(entry),
            Some(other) => unknown.push(format!("{name} (unknown scope {other})")),
            None => unknown.push(format!("{name} (missing from live assembly)")),
        }
    }
    if !unknown.is_empty() {
        return Err(format!(
            "exported Services missing scope metadata: {}",
            unknown.join(", ")
        )
        .into());
    }
    Ok(ScopedPartitions {
        process: process_services,
        session: session_services,
        branch: branch_services,
    })
}

fn calls(
    root: &Path,
    services: &str,
    live_scopes: Option<&BTreeMap<String, &'static str>>,
) -> Result<String> {
    let unroutable = unroutable(root)?;
    let exported = exported_services(services);
    let declared: Vec<&str> = services
        .lines()
        .filter_map(|line| {
            line.strip_prefix("export interface ")
                .or_else(|| line.strip_prefix("export type "))
                .and_then(|rest| rest.split([' ', '<', '{', '=']).next())
        })
        .collect();
    let mut session = Vec::new();
    let mut line = Vec::new();
    let fallback_scopes;
    let scope_source = match live_scopes {
        Some(scopes) => scopes,
        None => {
            let written = std::fs::read_to_string(file(root)).unwrap_or_default();
            fallback_scopes = existing_scope_map(&written);
            &fallback_scopes
        }
    };
    let ScopedPartitions {
        process: process_services,
        session: session_services,
        branch: branch_services,
    } = partition_exported_services(&exported, scope_source)?;
    let groups = registered(root)?;
    for (name, group) in &groups {
        if unroutable.contains(name) || name == "sessionScope" {
            continue;
        }
        let Some(ty) = exported.get(name.as_str()).copied().or_else(|| {
            declared
                .iter()
                .find(|ty| catalog_name(ty) == *name)
                .copied()
        }) else {
            continue;
        };
        match group.as_str() {
            "session" => session.push((name.clone(), ty.to_owned())),
            "branch" => line.push((name.clone(), ty.to_owned())),
            _ => {}
        }
    }
    session.sort();
    session.dedup();
    line.sort();
    line.dedup();
    let refused = lifecycle(root)?;
    let derived: Vec<(String, String)> = derived_lifecycle(root)?
        .into_iter()
        .filter(|(service, method)| {
            let in_scope = groups
                .iter()
                .any(|(name, group)| name == service && (group == "session" || group == "branch"));
            in_scope
                && !unroutable.contains(service)
                && service != "sessionScope"
                && declares_method(services, service, method)
        })
        .collect();
    let missing: Vec<String> = derived
        .iter()
        .filter(|pair| !refused.contains(pair))
        .map(|(service, method)| format!("{service}.{method}"))
        .collect();
    let extra: Vec<String> = refused
        .iter()
        .filter(|pair| !derived.contains(pair))
        .map(|(service, method)| format!("{service}.{method}"))
        .collect();
    if !missing.is_empty() || !extra.is_empty() {
        return Err(format!(
            "crates/dim-agent-runtime/src/route.rs: LIFECYCLE_METHODS does not match the service signatures; not listed: [{}], listed but routable: [{}]",
            missing.join(", "),
            extra.join(", ")
        )
        .into());
    }
    let faces = |items: &[(String, String)], name: &str| {
        let mut text = format!("export type {name} = {{\n");
        for (member, ty) in items {
            let omitted: Vec<String> = refused
                .iter()
                .filter(|(service, _)| service == member)
                .map(|(_, method)| format!("'{method}'"))
                .collect();
            if omitted.is_empty() {
                text += &format!("  {member}: {ty}\n");
            } else {
                text += &format!("  {member}: Omit<{ty}, {}>\n", omitted.join(" | "));
            }
        }
        text + "}\n"
    };
    let scope_map = |items: &[(String, String)], name: &str| {
        let mut text = format!("export type {name} = {{\n");
        for (member, ty) in items {
            text += &format!("  {member}: {ty}\n");
        }
        text + "}\n"
    };
    let mut text = String::from("/** Services available in process scope. */\n");
    text += &scope_map(&process_services, "ProcessServices");
    text += "\n/** Services available in Session scope. */\n";
    text += &scope_map(&session_services, "SessionServices");
    text += "\n/** Services available in branch scope. */\n";
    text += &scope_map(&branch_services, "BranchServices");
    text += "\n/** The data faces a line reaches. */\n";
    text += &faces(&line, "LineFaces");
    text += "\n/** The data faces a Session reaches. */\n";
    text += &faces(&session, "SessionFaces");
    text += "\n/** One call a route resolves: `service` and `method` name a data face and one of its methods, and `args` are that method's parameters. */\ntype Call<Faces, Address> = {\n  [S in keyof Faces]: {\n    [M in keyof Faces[S]]: Address & {\n      service: S\n      method: M\n      args: Faces[S][M] extends (...args: infer A) => unknown ? A : never\n    }\n  }[keyof Faces[S]]\n}[keyof Faces]\n";
    text += "\n/** A call to one of the caller's own Session's lines. */\nexport type LineCall = Call<LineFaces, { lineId: string; sessionId?: never }>\n";
    text += "\n/** A call to one of the caller's own Session's data faces. */\nexport type SessionCall = Call<SessionFaces, { lineId?: never; sessionId?: never }>\n";
    text += "\n/** A call through Agents: a Session's face, or one of its lines' faces. A Session\n * face takes no `lineId`. */\nexport type SessionsCall =\n  | Call<LineFaces, { sessionId: string; lineId: string }>\n  | Call<SessionFaces, { sessionId: string; lineId?: never }>\n";
    text += "\n/** The reply of one call: the target method's own return type. */\nexport type ReplyOf<C> = C extends { service: infer S; method: infer M }\n  ? S extends keyof (LineFaces & SessionFaces)\n    ? M extends keyof (LineFaces & SessionFaces)[S]\n      ? Awaited<\n          (LineFaces & SessionFaces)[S][M] extends (...args: never[]) => infer R ? R : never\n        >\n      : never\n    : never\n  : never\n";
    text += "\n/** What a routed call answers: a method that replies nothing reaches the caller as `null`, while a direct call to it returns `undefined`. */\nexport type RoutedReply<C> = ReplyOf<C> extends void ? null : ReplyOf<C>\n";
    text += "\n/** A Session's own faces, typed per operation: `service` and `method` choose the reply. */\nexport interface SessionScope {\n  call<C extends SessionCall>(call: C): Promise<RoutedReply<C>>\n  lineCall<C extends LineCall>(call: C): Promise<RoutedReply<C>>\n  keep<T extends import('./plugin.js').BridgeJsonValue>(work: () => T | Promise<T>): Promise<T>\n  keep(work: () => void | Promise<void>): Promise<null>\n}\n";
    text += "\nexport interface ProcessActivity {\n  keep<T extends import('./plugin.js').BridgeJsonValue>(work: () => T | Promise<T>): Promise<T>\n  keep(work: () => void | Promise<void>): Promise<null>\n}\n";
    text += "\nexport interface CodeModeSlots {\n  run<T extends import('./plugin.js').BridgeJsonValue>(work: () => T | Promise<T>, cancelled: () => Promise<void>): Promise<T>\n  run(work: () => void | Promise<void>, cancelled: () => Promise<void>): Promise<null>\n}\n";
    text += "\nexport interface ManagementMethods {\n  register<T extends import('./plugin.js').MethodReply<unknown>>(namespace: string, declarations: MethodDecl[], call: (call: ForeignMethodCall) => Promise<T & import('./plugin.js').CheckedData<T>> | (T & import('./plugin.js').CheckedData<T>)): Promise<void>\n  progress<T>(callId: string, data: T & import('./plugin.js').CheckedData<T>): Promise<void>\n}\n";
    text += "\nexport interface SessionMethods {\n  register<T extends import('./plugin.js').SessionMethodReply<unknown>>(namespace: string, declarations: MethodDecl[], call: (call: import('./plugin.js').SessionMethodCall) => Promise<T & import('./plugin.js').CheckedData<T>> | (T & import('./plugin.js').CheckedData<T>)): Promise<void>\n  progress<T>(callId: string, data: T & import('./plugin.js').CheckedData<T>): Promise<void>\n}\n";
    text += "\nexport interface Sessions {\n  call<C extends SessionsCall>(request: C): Promise<RoutedReply<C>>\n}\n";
    Ok(text)
}

fn exported_services(services: &str) -> std::collections::BTreeMap<&str, &str> {
    let mut map = std::collections::BTreeMap::new();
    let Some(start) = services.find("export interface Services {") else {
        return map;
    };
    for line in services[start..].lines().skip(1) {
        let line = line.trim();
        if line == "}" {
            break;
        }
        if let Some((name, ty)) = line.split_once(':') {
            let name = name.trim();
            let ty = ty.trim();
            if !name.is_empty() && !ty.is_empty() {
                map.insert(name, ty);
            }
        }
    }
    map
}

fn registered(root: &Path) -> Result<Vec<(String, String)>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(root.join("crates"))? {
        let directory = entry?.path().join("src");
        if !directory.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        sources(&mut files, &directory)?;
        for file in files {
            let text = std::fs::read_to_string(&file)?;
            let ast = syn::parse_file(&text)?;
            registrations(&ast.items, &mut found);
        }
    }
    Ok(found)
}

fn sources(files: &mut Vec<PathBuf>, directory: &Path) -> Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            sources(files, &path)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
    Ok(())
}

fn registrations(items: &[syn::Item], found: &mut Vec<(String, String)>) {
    for item in items {
        match item {
            syn::Item::Mod(module) => {
                if let Some((_, items)) = &module.content {
                    registrations(items, found);
                }
            }
            syn::Item::Impl(block) => {
                for item in &block.items {
                    if let syn::ImplItem::Fn(function) = item {
                        expressions(&function.block, found);
                    }
                }
            }
            syn::Item::Fn(function) => expressions(&function.block, found),
            _ => {}
        }
    }
}

fn expressions(block: &syn::Block, found: &mut Vec<(String, String)>) {
    for statement in &block.stmts {
        match statement {
            syn::Stmt::Expr(expression, _) => call(expression, found),
            syn::Stmt::Local(local) => {
                if let Some(init) = &local.init {
                    call(&init.expr, found);
                }
            }
            _ => {}
        }
    }
}

fn call(expression: &syn::Expr, found: &mut Vec<(String, String)>) {
    if let syn::Expr::MethodCall(method) = expression {
        if method.method == "register_shared_instance" {
            let mut args = method.args.iter();
            let Some(name) = args.next().and_then(name_of) else {
                return;
            };
            let Some(group) = args.next().and_then(group_of) else {
                return;
            };
            found.push((name, group.to_owned()));
        }
        return;
    }
    let syn::Expr::Call(call) = expression else {
        return;
    };
    let syn::Expr::Path(path) = &*call.func else {
        return;
    };
    let Some(last) = path.path.segments.last() else {
        return;
    };
    match last.ident.to_string().as_str() {
        "register" | "register_instance" | "register_keyed" => {
            let Some(group) = call.args.iter().find_map(group_of) else {
                return;
            };
            if let Some(ty) = type_argument(&last.arguments) {
                found.push((catalog_name(&ty), group.to_owned()));
            }
        }
        "register_shared_instance" => {
            let mut args = call.args.iter();
            let Some(name) = args.next().and_then(name_of) else {
                return;
            };
            let Some(group) = args.next().and_then(group_of) else {
                return;
            };
            found.push((name, group.to_owned()));
        }
        _ => {}
    }
}

fn group_of(expression: &syn::Expr) -> Option<&'static str> {
    match expression {
        syn::Expr::Path(path) => {
            let ident = path.path.segments.last()?.ident.to_string();
            match ident.as_str() {
                "session" => Some("session"),
                "branch" => Some("branch"),
                "SESSION_GROUP" => Some("session"),
                "BRANCH_GROUP" => Some("branch"),
                _ => None,
            }
        }
        syn::Expr::Call(call) => call.args.iter().find_map(group_of),
        syn::Expr::Reference(reference) => group_of(&reference.expr),
        _ => None,
    }
}

fn type_argument(arguments: &syn::PathArguments) -> Option<String> {
    Some(catalog_name(&rust_type_argument(arguments)?))
}

fn rust_type_argument(arguments: &syn::PathArguments) -> Option<String> {
    let syn::PathArguments::AngleBracketed(arguments) = arguments else {
        return None;
    };
    arguments.args.iter().find_map(|argument| {
        let syn::GenericArgument::Type(ty) = argument else {
            return None;
        };
        Some(match ty {
            syn::Type::Path(path) => path.path.segments.last()?.ident.to_string(),
            syn::Type::TraitObject(object) => object.bounds.iter().find_map(|bound| {
                let syn::TypeParamBound::Trait(bound) = bound else {
                    return None;
                };
                Some(bound.path.segments.last()?.ident.to_string())
            })?,
            _ => return None,
        })
    })
}

fn name_of(expression: &syn::Expr) -> Option<String> {
    match expression {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(name),
            ..
        }) => Some(name.value()),
        syn::Expr::Call(call) => {
            let syn::Expr::Path(path) = &*call.func else {
                return None;
            };
            let last = path.path.segments.last()?;
            if last.ident != "name_of" {
                return None;
            }
            type_argument(&last.arguments)
        }
        syn::Expr::Path(_) => None,
        syn::Expr::Reference(reference) => name_of(&reference.expr),
        syn::Expr::Macro(mac) => {
            let tokens = mac.mac.tokens.to_string();
            tokens.split('<').nth(1).map(|rest| {
                catalog_name(
                    rest.trim_end_matches('>')
                        .trim()
                        .rsplit("::")
                        .next()
                        .unwrap_or(""),
                )
            })
        }
        _ => None,
    }
}

fn lifecycle(root: &Path) -> Result<Vec<(String, String)>> {
    let path = root.join("crates/dim-agent-runtime/src/route.rs");
    let ast = syn::parse_file(&std::fs::read_to_string(&path)?)?;
    let mut found = Vec::new();
    let mut seen = false;
    for item in &ast.items {
        let syn::Item::Const(declaration) = item else {
            continue;
        };
        if declaration.ident != "LIFECYCLE_METHODS" {
            continue;
        }
        let syn::Expr::Array(array) = &*declaration.expr else {
            return Err(format!("{}: LIFECYCLE_METHODS is not an array", path.display()).into());
        };
        for element in &array.elems {
            let syn::Expr::Tuple(tuple) = element else {
                return Err(format!(
                    "{}: a LIFECYCLE_METHODS entry is not a pair",
                    path.display()
                )
                .into());
            };
            let mut parts = tuple.elems.iter().filter_map(|part| match part {
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(text),
                    ..
                }) => Some(text.value()),
                _ => None,
            });
            match (parts.next(), parts.next()) {
                (Some(service), Some(method)) => found.push((service, method)),
                _ => {
                    return Err(format!(
                        "{}: a LIFECYCLE_METHODS entry is not a pair of names",
                        path.display()
                    )
                    .into());
                }
            }
        }
        seen = true;
    }
    if !seen {
        return Err(format!("{}: LIFECYCLE_METHODS is missing", path.display()).into());
    }
    Ok(found)
}

fn derived_lifecycle(root: &Path) -> Result<Vec<(String, String)>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(root.join("crates"))? {
        let directory = entry?.path().join("src");
        if !directory.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        sources(&mut files, &directory)?;
        for file in files {
            let ast = syn::parse_file(&std::fs::read_to_string(&file)?)?;
            service_blocks(&ast.items, &mut found);
        }
    }
    found.sort();
    found.dedup();
    Ok(found)
}

fn service_blocks(items: &[syn::Item], found: &mut Vec<(String, String)>) {
    for item in items {
        match item {
            syn::Item::Mod(module) => {
                if let Some((_, items)) = &module.content {
                    service_blocks(items, found);
                }
            }
            syn::Item::Impl(block) if block.attrs.iter().any(is_service) => {
                let service = service_name(block);
                for item in &block.items {
                    let syn::ImplItem::Fn(function) = item else {
                        continue;
                    };
                    if function
                        .attrs
                        .iter()
                        .any(|attr| is_service(attr) && skip_argument(attr))
                    {
                        continue;
                    }
                    let carried = function.sig.inputs.iter().any(|input| {
                        let syn::FnArg::Typed(typed) = input else {
                            return false;
                        };
                        carries_lifecycle(&typed.ty)
                    });
                    if carried {
                        found.push((service.clone(), camel(&function.sig.ident.to_string())));
                    }
                }
            }
            _ => {}
        }
    }
}

fn carries_lifecycle(ty: &syn::Type) -> bool {
    match ty {
        syn::Type::Reference(reference) => carries_lifecycle(&reference.elem),
        syn::Type::Path(path) => {
            let Some(last) = path.path.segments.last() else {
                return false;
            };
            matches!(
                last.ident.to_string().as_str(),
                "Ctx" | "CancelledFn" | "CancellationToken"
            ) || match &last.arguments {
                syn::PathArguments::AngleBracketed(arguments) => {
                    arguments.args.iter().any(|argument| match argument {
                        syn::GenericArgument::Type(ty) => carries_lifecycle(ty),
                        _ => false,
                    })
                }
                _ => false,
            }
        }
        syn::Type::ImplTrait(implemented) => implemented.bounds.iter().any(|bound| {
            matches!(bound, syn::TypeParamBound::Trait(bound)
                if bound.path.segments.last().is_some_and(|segment| segment.ident == "Fn"))
        }),
        syn::Type::BareFn(_) => true,
        syn::Type::TraitObject(object) => object.bounds.iter().any(|bound| {
            matches!(bound, syn::TypeParamBound::Trait(bound)
                if bound.path.segments.last().is_some_and(|segment| segment.ident == "Fn"))
        }),
        _ => false,
    }
}

fn declares_method(services: &str, service: &str, method: &str) -> bool {
    let exported = exported_services(services);
    let typed = exported.get(service).copied().or_else(|| {
        services
            .lines()
            .filter_map(|line| {
                line.strip_prefix("export interface ")
                    .or_else(|| line.strip_prefix("export type "))
                    .and_then(|rest| rest.split([' ', '<', '{', '=']).next())
            })
            .find(|ty| catalog_name(ty) == service)
    });
    let Some(typed) = typed else {
        return false;
    };
    let start = match services.find(&format!("export interface {typed} {{")) {
        Some(start) => start,
        None => return false,
    };
    services[start..]
        .lines()
        .take_while(|line| *line != "}")
        .any(|line| line.trim_start().starts_with(&format!("{method}(")))
}

pub(crate) fn service_name(block: &syn::ItemImpl) -> String {
    for attr in &block.attrs {
        if !is_service(attr) {
            continue;
        }
        let mut explicit = None;
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("name") {
                let value: syn::LitStr = meta.value()?.parse()?;
                explicit = Some(value.value());
            }
            Ok(())
        });
        if let Some(name) = explicit {
            return name;
        }
    }
    catalog_name(&type_name(&block.self_ty))
}

pub(crate) fn is_service(attr: &syn::Attribute) -> bool {
    let path = attr.path();
    let segments: Vec<String> = path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect();
    matches!(segments.as_slice(), [service] if service == "service")
        || matches!(segments.as_slice(), [root, service] if root == "rutis" && service == "service")
}

fn skip_argument(attr: &syn::Attribute) -> bool {
    attr.parse_args::<syn::Ident>()
        .is_ok_and(|argument| argument == "skip")
}

pub(crate) fn type_name(ty: &syn::Type) -> String {
    match ty {
        syn::Type::Path(path) => path
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn camel(ident: &str) -> String {
    let mut camel = String::new();
    for (index, part) in ident.split('_').enumerate() {
        if index == 0 {
            camel += part;
            continue;
        }
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            camel += &first.to_uppercase().collect::<String>();
            camel += chars.as_str();
        }
    }
    camel
}

fn unroutable(root: &Path) -> Result<Vec<String>> {
    let path = root.join("crates/dim-agent-runtime/src/route.rs");
    let source = std::fs::read_to_string(&path)?;
    let ast = syn::parse_file(&source).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut names = vec!["sessionLifecycle".to_owned(), "branchLifecycle".to_owned()];
    let mut found = false;
    for item in &ast.items {
        let syn::Item::Const(declaration) = item else {
            continue;
        };
        if declaration.ident != "REGISTRATION_POINTS" {
            continue;
        }
        let syn::Expr::Array(array) = &*declaration.expr else {
            return Err(format!("{}: REGISTRATION_POINTS is not an array", path.display()).into());
        };
        for element in &array.elems {
            let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(name),
                ..
            }) = element
            else {
                return Err(format!(
                    "{}: REGISTRATION_POINTS holds an entry that is not a string",
                    path.display()
                )
                .into());
            };
            names.push(name.value());
        }
        found = true;
    }
    if !found {
        return Err(format!("{}: REGISTRATION_POINTS is missing", path.display()).into());
    }
    names.extend(internal(root)?);
    Ok(names)
}

fn internal(root: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(root.join("crates"))? {
        let directory = entry?.path().join("src");
        if !directory.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        sources(&mut files, &directory)?;
        for file in files {
            let ast = syn::parse_file(&std::fs::read_to_string(&file)?)?;
            marks(&ast.items, &mut names);
            internal_table(&ast.items, &mut names);
        }
    }
    Ok(names)
}

fn marks(items: &[syn::Item], names: &mut Vec<String>) {
    for item in items {
        match item {
            syn::Item::Mod(module) => {
                if let Some((_, items)) = &module.content {
                    marks(items, names);
                }
            }
            syn::Item::Fn(function) => marks_in(&function.block, names),
            syn::Item::Impl(block) => {
                for item in &block.items {
                    if let syn::ImplItem::Fn(function) = item {
                        marks_in(&function.block, names);
                    }
                }
            }
            _ => {}
        }
    }
}

fn internal_table(items: &[syn::Item], names: &mut Vec<String>) {
    for item in items {
        match item {
            syn::Item::Mod(module) => {
                if let Some((_, items)) = &module.content {
                    internal_table(items, names);
                }
            }
            syn::Item::Fn(function) => tables_in(&function.block, names),
            _ => {}
        }
    }
}

fn tables_in(block: &syn::Block, names: &mut Vec<String>) {
    for statement in &block.stmts {
        let syn::Stmt::Expr(expression, _) = statement else {
            continue;
        };
        let syn::Expr::ForLoop(loop_) = expression else {
            continue;
        };
        let syn::Expr::Array(array) = &*loop_.expr else {
            continue;
        };
        if !feeds_internal_name(&loop_.body) {
            continue;
        }
        for element in &array.elems {
            let syn::Expr::Tuple(tuple) = element else {
                continue;
            };
            if let Some(name) = tuple.elems.first().and_then(name_of) {
                names.push(name);
            }
        }
    }
}

fn feeds_internal_name(block: &syn::Block) -> bool {
    fn mentions(expression: &syn::Expr) -> bool {
        match expression {
            syn::Expr::Call(call) => {
                let named = match &*call.func {
                    syn::Expr::Path(path) => path
                        .path
                        .segments
                        .last()
                        .is_some_and(|segment| segment.ident == "internal_name"),
                    _ => false,
                };
                named || call.args.iter().any(mentions)
            }
            syn::Expr::MethodCall(call) => {
                call.method == "internal_name" || call.args.iter().any(mentions)
            }
            _ => false,
        }
    }
    block.stmts.iter().any(|statement| match statement {
        syn::Stmt::Expr(expression, _) => mentions(expression),
        syn::Stmt::Local(local) => local.init.as_ref().is_some_and(|init| mentions(&init.expr)),
        _ => false,
    })
}

fn marks_in(block: &syn::Block, names: &mut Vec<String>) {
    for statement in &block.stmts {
        let expression = match statement {
            syn::Stmt::Expr(expression, _) => expression,
            syn::Stmt::Local(local) => match &local.init {
                Some(init) => &init.expr,
                None => continue,
            },
            _ => continue,
        };
        let syn::Expr::Call(call) = expression else {
            continue;
        };
        let syn::Expr::Path(path) = &*call.func else {
            continue;
        };
        let Some(last) = path.path.segments.last() else {
            continue;
        };
        let mut args = call.args.iter();
        match last.ident.to_string().as_str() {
            "internal_name" => {
                if let Some(name) = args.find_map(name_of) {
                    names.push(name);
                }
            }
            "internal" => {
                if let Some(name) = type_argument(&last.arguments) {
                    names.push(catalog_name(&name));
                }
            }
            _ => {}
        }
    }
}

fn catalog_name(type_name: &str) -> String {
    let ident = type_name
        .trim_start_matches("dyn ")
        .split(['<', ' '])
        .next()
        .unwrap_or(type_name);
    let ident = ident.rsplit("::").next().unwrap_or(ident);
    let chars: Vec<char> = ident.chars().collect();
    let upper = chars.iter().take_while(|c| c.is_uppercase()).count();
    let lower = if upper > 1 && upper < chars.len() && chars[upper].is_lowercase() {
        upper - 1
    } else {
        upper.max(1).min(chars.len())
    };
    chars
        .iter()
        .enumerate()
        .flat_map(|(index, c)| {
            if index < lower {
                c.to_lowercase().collect::<Vec<_>>()
            } else {
                vec![*c]
            }
        })
        .collect()
}

fn declarations(
    root: &Path,
    live_scopes: Option<&BTreeMap<String, &'static str>>,
) -> Result<String> {
    let services = rutis_types::Exports::new()
        .declared(
            "dim_agent_capabilities::file_storage::Name",
            "import('./plugin.js').FsEntryName",
        )
        .declared(
            "dim_agent_capabilities::file_storage::plugin_records::Revision",
            "string",
        )
        .declared(
            "dim_agent_capabilities::file_storage::RootRef",
            "import('./plugin.js').RootRef",
        )
        .declared(
            "dim_agent_capabilities::workspace_tools::file_reads::TextEncoding",
            r#"{ kind: "utf8" } | { kind: "utf16Le" } | { kind: "utf16Be" } | { kind: "legacy"; name: string }"#,
        )
        .declared(
            "dim_agent_capabilities::skills::SkillIssue",
            "import('./plugin.js').SkillIssue",
        )
        .declared(
            "dim_agent_capabilities::hooks::HookSourceSnapshot",
            "import('./plugin.js').HookSourceSnapshot",
        )
        .declared("serde_json::Value", "import('./plugin.js').BridgeJsonValue")
        .declared("dim_app_server::protocol::SessionIds", "string[]")
        .declared("dim_app_server::protocol::Workspaces", "string | string[]")
        .declared(
            "dim_app_server::protocol::Catalog",
            "import('./plugin.js').StoreCatalogRequest",
        )
        .declared(
            "dim_app_server::protocol::SessionInfo",
            "import('./plugin.js').StoreSessionInfo",
        )
        .declared(
            "dim_app_server::protocol::SessionSummary",
            "import('./plugin.js').StoreSessionSummary",
        )
        .declared("serde_json::Map", "import('./plugin.js').BridgeJsonObject")
        .declared("dim_agent_types::NonNullBool", "boolean")
        .declared(
            "dim_agent_types::PermissionPolicy",
            "import('./plugin.js').PermissionPolicy",
        )
        .declared(
            "dim_agent_types::AgentEvent",
            "import('./plugin.js').BranchEvent",
        )
        .declared(
            "dim_agent_types::EventDraft",
            "{ type: string; name: string; data: unknown; tags?: string[]; context_render?: boolean; context_state?: boolean }",
        )
        .declared(
            "dim_agent_runtime::TimelineIdentity",
            "import('./plugin.js').SessionRef",
        )
        .declared(
            "dim_agent_runtime::SessionConfig",
            "import('./plugin.js').SessionConfig",
        )
        .declared(
            "dim_agent_types::ModelConfig",
            "import('./plugin.js').ModelConfig",
        )
        .declared("std::num::NonZeroU32", "number")
        .declared("std::num::NonZeroU64", "number | bigint")
        .declared(
            "dim_agent_types::ToolCall",
            "{ id: string; name: string; input: { [key: string]: unknown } }",
        )
        .declared(
            "dim_agent_types::ToolResult",
            "import('./plugin.js').ToolResult",
        )
        .declared(
            "dim_agent_types::TimelinePosition",
            "{ branch_id: string; sequence: number | bigint }",
        )
        .declared("dim_agent_types::Usage", "import('./plugin.js').ProviderUsage")
        .declared(
            "dim_agent_capabilities::model_provider::service::CompactPercent",
            "string",
        )
        .declared(
            "dim_agent_capabilities::agent_loop::input_queue::CheckCancelled",
            "() => Promise<void>",
        )
        .declared(
            "dim_agent_capabilities::tool_registry::ToolCancelled",
            "Promise<void>",
        )
        .declared(
            "dim_agent_types::RecoverySnapshot",
            "import('./plugin.js').TimelineRecoverySnapshot",
        )
        .declared(
            "dim_agent_scheduler::document::AtSchedule",
            "{ at: string }",
        )
        .declared(
            "dim_agent_scheduler::runs::SessionOrigin",
            "\"launch\" | \"reuse\"",
        )
        .declared(
            "dim_app_server::environment::worktrees::face::CancellableCreateWorktreeReply",
            "{ worktree: CreatedWorktreeReply; result: import('./plugin.js').BridgeJsonValue }",
        )
        .declared(
            "dim_agent_types::goal::GoalRead",
            "import('./plugin.js').GoalRead",
        )
        .declarations(root.join("xtask"))?;
    let services = present_or_absent(services)?;
    let services = partial_fields(services)?;
    let services = empty_object_types(services);
    let services = base64_types(services)?;
    let services = tighten_cancelled_callbacks(services);
    let calls = calls(root, &services, live_scopes)?;
    let mut text = replaced(services)?;
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push('\n');
    text.push_str(&calls);
    let events = crate::events_types::generate(root, &text)?;
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push('\n');
    text.push_str(&events);
    Ok(text)
}

const PRESENT_OR_ABSENT: &[(&str, &str)] = &[
    ("TimelineInfo", "title"),
    ("BranchOptions", "title"),
    ("LaunchRequest", "reasoningEffort"),
    ("LaunchModelRequest", "reasoningEffort"),
];

const PARTIAL_FIELDS: &[(&str, &str)] = &[("LaunchRequest", "policy")];

const GENERATED_HEADER: &str = "// Generated from the service declarations; do not edit.\n";
const BASE64_DECLARATION: &str = "/** Base64-encoded binary payload (standard RFC 4648 alphabet). */\nexport type Base64String = string;\n";
const BASE64_FIELDS: &[(&str, &str)] = &[
    ("PutSessionFile", "content"),
    ("ShellWrite", "data"),
    ("SpawnWithStdinRequest", "stdin"),
    ("ReadOutputReply", "data"),
];

fn base64_types(services: String) -> Result<String> {
    let Some(rest) = services.strip_prefix(GENERATED_HEADER) else {
        return Err("the generated service declarations are missing the expected header".into());
    };
    let mut text = String::with_capacity(services.len() + BASE64_DECLARATION.len() + 64);
    text.push_str(GENERATED_HEADER);
    text.push('\n');
    text.push_str(BASE64_DECLARATION);
    if !rest.starts_with('\n') {
        text.push('\n');
    }
    let mut owner = String::new();
    let mut bytes_rewritten = false;
    let mut rewritten = vec![false; BASE64_FIELDS.len()];
    for line in rest.lines() {
        if line == "export type Bytes = string" {
            bytes_rewritten = true;
            text.push_str("export type Bytes = Base64String\n");
            continue;
        }
        if let Some(decl) = line.strip_prefix("export type ") {
            owner = decl
                .split([' ', '<', '{', '='])
                .next()
                .unwrap_or_default()
                .to_owned();
        } else if line == "}" {
            owner.clear();
        }
        let replacement =
            BASE64_FIELDS
                .iter()
                .enumerate()
                .find_map(|(index, (declaring, field))| {
                    if *declaring != owner {
                        return None;
                    }
                    if line == format!("  {field}: string") {
                        rewritten[index] = true;
                        Some(format!("  {field}: Base64String"))
                    } else if line == format!("  {field}?: string | null") {
                        rewritten[index] = true;
                        Some(format!("  {field}?: Base64String | null"))
                    } else {
                        None
                    }
                });
        text.push_str(replacement.as_deref().unwrap_or(line));
        text.push('\n');
    }
    let mut missing = Vec::new();
    if !bytes_rewritten {
        missing.push("Bytes".to_owned());
    }
    for ((declaring, field), done) in BASE64_FIELDS.iter().zip(&rewritten) {
        if !*done {
            missing.push(format!("{declaring}.{field}"));
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "the service declarations no longer carry [{}] as base64 string fields; update BASE64_FIELDS",
            missing.join(", ")
        )
        .into());
    }
    Ok(text)
}

fn tighten_cancelled_callbacks(services: String) -> String {
    services.replace(
        "cancelled: () => void | Promise<void>",
        "cancelled: () => Promise<void>",
    )
}

fn empty_object_types(services: String) -> String {
    let mut out = String::with_capacity(services.len());
    let mut lines = services.lines().peekable();
    while let Some(line) = lines.next() {
        if let Some(rest) = line.strip_prefix("export type ")
            && let Some(name) = rest.strip_suffix(" = {")
            && lines.peek().is_some_and(|next| next.trim() == "}")
        {
            lines.next();
            out.push_str("export type ");
            out.push_str(name);
            out.push_str(" = Record<string, never>\n");
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn partial_fields(services: String) -> Result<String> {
    let mut text = String::with_capacity(services.len());
    let mut owner = String::new();
    let mut widened = vec![false; PARTIAL_FIELDS.len()];
    for line in services.lines() {
        if let Some(rest) = line.strip_prefix("export type ") {
            owner = rest
                .split([' ', '<', '{', '='])
                .next()
                .unwrap_or_default()
                .to_owned();
        } else if line == "}" {
            owner.clear();
        }
        let member = PARTIAL_FIELDS
            .iter()
            .enumerate()
            .find_map(|(index, (declaring, field))| {
                let prefix = format!("  {field}?: ");
                let rest = line.strip_prefix(prefix.as_str())?;
                if *declaring != owner {
                    return None;
                }
                let ty = rest.strip_suffix(" | null")?;
                widened[index] = true;
                Some(format!("{prefix}Partial<{ty}> | null"))
            });
        text += member.as_deref().unwrap_or(line);
        text.push('\n');
    }
    let missing: Vec<String> = PARTIAL_FIELDS
        .iter()
        .zip(&widened)
        .filter(|(_, done)| !**done)
        .map(|((declaring, field), _)| format!("{declaring}.{field}"))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "the service declarations no longer carry [{}] as a nullable defaulted input; update PARTIAL_FIELDS",
            missing.join(", ")
        )
        .into());
    }
    Ok(text)
}

fn present_or_absent(services: String) -> Result<String> {
    let mut text = String::with_capacity(services.len());
    let mut owner = String::new();
    let mut narrowed = vec![false; PRESENT_OR_ABSENT.len()];
    for line in services.lines() {
        if let Some(rest) = line.strip_prefix("export type ") {
            owner = rest
                .split([' ', '<', '{', '='])
                .next()
                .unwrap_or_default()
                .to_owned();
        } else if line == "}" {
            owner.clear();
        }
        let member =
            PRESENT_OR_ABSENT
                .iter()
                .enumerate()
                .find_map(|(index, (declaring, field))| {
                    let prefix = format!("  {field}?: ");
                    let rest = line.strip_prefix(prefix.as_str())?;
                    if *declaring != owner {
                        return None;
                    }
                    let ty = rest.strip_suffix(" | null")?;
                    narrowed[index] = true;
                    Some(format!("{prefix}{ty}"))
                });
        text += member.as_deref().unwrap_or(line);
        text.push('\n');
    }
    let missing: Vec<String> = PRESENT_OR_ABSENT
        .iter()
        .zip(&narrowed)
        .filter(|(_, done)| !**done)
        .map(|((declaring, field), _)| format!("{declaring}.{field}"))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "the service declarations no longer carry [{}] as an optional member that omits a null; update PRESENT_OR_ABSENT",
            missing.join(", ")
        )
        .into());
    }
    Ok(text)
}

fn replaced(services: String) -> Result<String> {
    let mut text = String::new();
    let mut skipping = false;
    let mut interface = "";
    let mut dropped_sessions_call = false;
    let mut rewrote_tool_register = false;
    let mut rewrote_dispatcher_consume = false;
    let mut rewrote_dispatcher_listen = false;
    for line in services.lines() {
        if line.starts_with("export type LineCall = {")
            || line.starts_with("export type SessionCall = {")
        {
            skipping = true;
            continue;
        }
        if skipping {
            if line == "}" {
                skipping = false;
            }
            continue;
        }
        if let Some(name) = line
            .strip_prefix("export interface ")
            .and_then(|rest| rest.strip_suffix(" {"))
        {
            interface = name;
        } else if !interface.is_empty() && line == "}" {
            interface = "";
        } else if interface == "Sessions" && line.trim_start().starts_with("call(") {
            dropped_sessions_call = true;
            let start = text
                .trim_end_matches('\n')
                .rfind('\n')
                .map_or(0, |index| index + 1);
            if text[start..].trim() == "/** @throws {SessionsErrorThrown} */" {
                text.truncate(start);
            }
            continue;
        } else if interface == "ToolRegistry" && line.trim_start().starts_with("register(") {
            rewrote_tool_register = true;
            text += "  register(declaration: import('./plugin.js').ToolDefinition, execute: import('./plugin.js').ToolExecute, options?: ToolRegistrationOptions | null): Promise<void>\n";
            continue;
        } else if interface == "Dispatcher" && line.trim_start().starts_with("consume(") {
            rewrote_dispatcher_consume = true;
            text += "  consume<Extra = never>(name: string, keys: string[], rebuild: () => number | bigint | Promise<number | bigint>, handler: (event: import('./plugin.js').BranchEvent<Extra>) => void | Promise<void>): Promise<void>\n";
            continue;
        } else if interface == "Dispatcher" && line.trim_start().starts_with("listen(") {
            rewrote_dispatcher_listen = true;
            text += "  listen<Extra = never>(name: string, keys: string[], handler: (event: import('./plugin.js').BranchEvent<Extra>) => void | Promise<void>): Promise<void>\n";
            continue;
        }
        if line == "/** A call to one of the caller's own Session's lines. */"
            || line == "/** A call to one of the caller's own Session's data faces. */"
        {
            continue;
        }
        text += line;
        text.push('\n');
    }
    let mut missing = Vec::new();
    if !dropped_sessions_call {
        missing.push("Sessions.call");
    }
    if !rewrote_tool_register {
        missing.push("ToolRegistry.register");
    }
    if !rewrote_dispatcher_consume {
        missing.push("Dispatcher.consume");
    }
    if !rewrote_dispatcher_listen {
        missing.push("Dispatcher.listen");
    }
    if !missing.is_empty() {
        return Err(format!(
            "the service declarations no longer match expected rewrites [{}]; update replaced()",
            missing.join(", ")
        )
        .into());
    }
    Ok(text)
}

const NON_SDK_SERVICE_CRATES: &[&str] = &["dim-migration", "dim-terminal-transport"];

fn plugin_sdk_file(root: &Path) -> PathBuf {
    root.join("npm/plugin.d.ts")
}

fn exported_interface_names(source: &str) -> std::collections::BTreeSet<String> {
    source
        .lines()
        .filter_map(|line| {
            line.strip_prefix("export interface ")
                .and_then(|rest| rest.split([' ', '<', '{']).next())
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
        })
        .collect()
}

fn handwritten_shadowing_names(source: &str) -> std::collections::BTreeSet<String> {
    let mut names = exported_interface_names(source);
    for line in source.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("export type ") else {
            continue;
        };
        if rest.starts_with('{') {
            continue;
        }
        let Some((lhs, rhs)) = rest.split_once('=') else {
            continue;
        };
        let Some(name) = lhs.trim().split([' ', '<']).next() else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let target = rhs
            .trim()
            .strip_prefix("import('./branch-services.js').")
            .or_else(|| rhs.trim().strip_prefix("import(\"./branch-services.js\")."))
            .and_then(|after| after.trim_end_matches(';').split(['<', ' ']).next());
        if target != Some(name) {
            names.insert(name.to_owned());
        }
    }
    names
}

fn plugin_reexported_from_branch_services(source: &str) -> std::collections::BTreeSet<String> {
    let mut exported = std::collections::BTreeSet::new();
    let mut current: Option<Vec<String>> = None;
    for line in source.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("export type {") {
            let mut names = Vec::new();
            if let Some((body, after)) = rest.split_once('}') {
                collect_export_list(body, &mut names);
                if after.contains("'./branch-services.js'")
                    || after.contains("\"./branch-services.js\"")
                {
                    exported.extend(names);
                }
            } else {
                collect_export_list(rest, &mut names);
                current = Some(names);
            }
            continue;
        }
        if let Some(mut names) = current.take() {
            if let Some((body, after)) = trimmed.split_once('}') {
                collect_export_list(body, &mut names);
                if after.contains("'./branch-services.js'")
                    || after.contains("\"./branch-services.js\"")
                {
                    exported.extend(names);
                }
            } else {
                collect_export_list(trimmed, &mut names);
                current = Some(names);
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("export type ")
            && let Some((lhs, rhs)) = rest.split_once('=')
            && let Some(exported_name) = lhs.trim().split([' ', '<']).next()
            && let Some(target) = rhs
                .trim()
                .strip_prefix("import('./branch-services.js').")
                .or_else(|| rhs.trim().strip_prefix("import(\"./branch-services.js\")."))
            && let Some(name) = target
                .trim_end_matches(';')
                .split(['<', ' ', '&', '|'])
                .next()
            && !name.is_empty()
            && exported_name == name
        {
            exported.insert(name.to_owned());
        }
    }
    exported
}

fn collect_export_list(fragment: &str, out: &mut Vec<String>) {
    for part in fragment.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.split_once(" as ") {
            Some((lhs, rhs)) => {
                let lhs = lhs.trim();
                let rhs = rhs.trim();
                if !lhs.is_empty() && lhs == rhs {
                    out.push(lhs.to_owned());
                }
            }
            None => out.push(part.to_owned()),
        }
    }
}

fn check_plugin_sdk(branch_services: &str, plugin_sdk: &str) -> Result<()> {
    let generated_interfaces = exported_interface_names(branch_services);
    let handwritten = handwritten_shadowing_names(plugin_sdk);
    let duplicates: Vec<&str> = generated_interfaces
        .intersection(&handwritten)
        .map(String::as_str)
        .collect();
    if !duplicates.is_empty() {
        return Err(format!(
            "npm/plugin.d.ts duplicates generated service interfaces from npm/branch-services.d.ts; re-export them instead: [{}]",
            duplicates.join(", ")
        )
        .into());
    }
    let reexported = plugin_reexported_from_branch_services(plugin_sdk);
    let mut missing: Vec<&str> = exported_services(branch_services)
        .values()
        .copied()
        .filter(|ty| !reexported.contains(*ty))
        .collect();
    missing.sort_unstable();
    missing.dedup();
    for scope_type in ["ProcessServices", "SessionServices", "BranchServices"] {
        if branch_services.contains(&format!("export type {scope_type} = {{"))
            && !reexported.contains(scope_type)
        {
            missing.push(scope_type);
        }
    }
    for event_type in [
        "KnownBranchEvent",
        "ReservedEventDomain",
        "CustomBranchEvent",
    ] {
        let declared = branch_services.contains(&format!("export type {event_type} ="))
            || branch_services.contains(&format!("export type {event_type}<"));
        if declared && !reexported.contains(event_type) {
            missing.push(event_type);
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "npm/plugin.d.ts does not re-export generated Services interfaces from npm/branch-services.d.ts: [{}]",
            missing.join(", ")
        )
        .into());
    }
    Ok(())
}

fn check_service_crates(root: &Path, branch_services: &str) -> Result<()> {
    let generated = exported_interface_names(branch_services);
    let mut by_crate: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
        std::collections::BTreeMap::new();
    let crates_dir = root.join("crates");
    if !crates_dir.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(&crates_dir)? {
        let path = entry?.path();
        let Some(krate) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let src = path.join("src");
        if !src.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        sources(&mut files, &src)?;
        for file in files {
            let rel = file
                .strip_prefix(root)
                .unwrap_or(&file)
                .to_string_lossy()
                .replace('\\', "/");
            if crate::access::is_test_file(&rel) {
                continue;
            }
            let ast = syn::parse_file(&std::fs::read_to_string(&file)?)?;
            collect_crate_services(&ast.items, krate, &mut by_crate);
        }
    }
    let excluded: std::collections::BTreeSet<&str> =
        NON_SDK_SERVICE_CRATES.iter().copied().collect();
    let mut missing = Vec::new();
    let mut stale_excluded = Vec::new();
    for (krate, types) in &by_crate {
        if excluded.contains(krate.as_str()) {
            let leaked: Vec<&str> = types
                .iter()
                .filter(|ty| generated.contains(*ty))
                .map(String::as_str)
                .collect();
            if !leaked.is_empty() {
                stale_excluded.push(format!("{krate} ([{}])", leaked.join(", ")));
            }
            continue;
        }
        let absent: Vec<&str> = types
            .iter()
            .filter(|ty| !generated.contains(*ty))
            .map(String::as_str)
            .collect();
        if !absent.is_empty() {
            missing.push(format!("{krate}: [{}]", absent.join(", ")));
        }
    }
    for &krate in NON_SDK_SERVICE_CRATES {
        if !by_crate.contains_key(krate) {
            stale_excluded.push(format!("{krate} (no #[rutis::service] found)"));
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "crates with #[rutis::service] missing from npm/branch-services.d.ts (add to xtask/Cargo.toml or NON_SDK_SERVICE_CRATES): {}",
            missing.join("; ")
        )
        .into());
    }
    if !stale_excluded.is_empty() {
        return Err(format!(
            "NON_SDK_SERVICE_CRATES has stale entries: {}",
            stale_excluded.join("; ")
        )
        .into());
    }
    Ok(())
}

fn collect_crate_services(
    items: &[syn::Item],
    krate: &str,
    by_crate: &mut std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
) {
    for item in items {
        match item {
            syn::Item::Mod(module) if !crate::access::is_cfg_test(&module.attrs) => {
                if let Some((_, items)) = &module.content {
                    collect_crate_services(items, krate, by_crate);
                }
            }
            syn::Item::Impl(block)
                if !crate::access::is_cfg_test(&block.attrs)
                    && block.attrs.iter().any(is_service) =>
            {
                let ty = type_name(&block.self_ty);
                if !ty.is_empty() {
                    by_crate.entry(krate.to_owned()).or_default().insert(ty);
                }
            }
            _ => {}
        }
    }
}

pub fn write_with_scopes(root: &Path, live_scopes: &BTreeMap<String, &'static str>) -> Result<()> {
    std::fs::write(file(root), declarations(root, Some(live_scopes))?)?;
    Ok(())
}

pub fn check_with_scopes(root: &Path, live_scopes: &BTreeMap<String, &'static str>) -> Result<()> {
    let path = file(root);
    let written = std::fs::read_to_string(&path).unwrap_or_default();
    let expected = declarations(root, Some(live_scopes))?;
    check_declarations_match(&path, &written, &expected)?;
    check_service_crates(root, &written)?;
    let plugin_sdk = std::fs::read_to_string(plugin_sdk_file(root))?;
    check_plugin_sdk(&written, &plugin_sdk)?;
    Ok(())
}

fn normalize_crlf(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains("\r\n") {
        std::borrow::Cow::Owned(text.replace("\r\n", "\n"))
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

fn check_declarations_match(path: &Path, written: &str, expected: &str) -> Result<()> {
    if normalize_crlf(written) != normalize_crlf(expected) {
        return Err(format!(
            "{}: service declarations are stale; run `cargo run -p xtask -- types`",
            path.display()
        )
        .into());
    }
    Ok(())
}

pub fn check(root: &Path) -> Result<()> {
    let path = file(root);
    let written = std::fs::read_to_string(&path).unwrap_or_default();
    let expected = declarations(root, None)?;
    check_declarations_match(&path, &written, &expected)?;
    check_service_crates(root, &written)?;
    let plugin_sdk = std::fs::read_to_string(plugin_sdk_file(root))?;
    check_plugin_sdk(&written, &plugin_sdk)?;
    println!("service declarations passed");
    Ok(())
}

#[cfg(test)]
mod derivation_tests {
    use super::*;

    fn tree(source: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "dim-derived-{}-{}",
            std::process::id(),
            source.len()
        ));
        std::fs::create_dir_all(root.join("crates/example/src")).unwrap();
        std::fs::write(root.join("crates/example/src/lib.rs"), source).unwrap();
        root
    }

    #[test]
    fn a_callback_operation_is_derived_and_a_plain_one_is_not() {
        let root = tree(
            r#"
            pub struct Example;
            #[rutis::service]
            impl Example {
                /// A plain read.
                pub async fn get(&self) -> Result<u64, Error> { Ok(1) }
                /// Takes the calling row.
                pub async fn read(&self, caller: &Ctx, path: String) -> Result<u64, Error> { Ok(1) }
                /// Takes a cancellation.
                pub async fn wait(&self, cancelled: CancelledFn) -> Result<u64, Error> { Ok(1) }
            }
            "#,
        );
        let derived = derived_lifecycle(&root).expect("the derivation reads the tree");
        assert_eq!(
            derived,
            vec![
                ("example".to_owned(), "read".to_owned()),
                ("example".to_owned(), "wait".to_owned()),
            ],
            "{derived:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_comparison_names_the_operation_that_disagrees() {
        let derived = [
            ("example".to_owned(), "read".to_owned()),
            ("example".to_owned(), "wait".to_owned()),
        ];
        let listed = [("example".to_owned(), "read".to_owned())];
        let missing: Vec<String> = derived
            .iter()
            .filter(|pair| !listed.contains(pair))
            .map(|(service, method)| format!("{service}.{method}"))
            .collect();
        assert_eq!(missing, vec!["example.wait".to_owned()]);
        let listed = [
            ("example".to_owned(), "get".to_owned()),
            ("example".to_owned(), "read".to_owned()),
            ("example".to_owned(), "wait".to_owned()),
        ];
        let extra: Vec<String> = listed
            .iter()
            .filter(|pair| !derived.contains(pair))
            .map(|(service, method)| format!("{service}.{method}"))
            .collect();
        assert_eq!(extra, vec!["example.get".to_owned()]);
    }

    #[test]
    fn partition_exported_services_rejects_unknown_service_without_defaulting() {
        let exported = BTreeMap::from([
            ("settings", "Settings"),
            ("dimAccount", "DimAccount"),
            ("mysteryService", "MysteryService"),
        ]);
        let live = BTreeMap::from([("settings".to_owned(), "process")]);
        let error = partition_exported_services(&exported, &live)
            .unwrap_err()
            .to_string();
        assert!(error.contains("mysteryService"), "{error}");
        assert!(!error.contains("dimAccount"), "{error}");
    }

    #[test]
    fn empty_object_types_emit_record_string_never() {
        let input = "export type Empty = {\n}\n\nexport type EmptyRequest = {\n}\n\nexport type NonEmpty = {\n  id: string\n}\n";
        let output = empty_object_types(input.to_owned());
        assert!(
            output.contains("export type Empty = Record<string, never>\n"),
            "{output}"
        );
        assert!(
            output.contains("export type EmptyRequest = Record<string, never>\n"),
            "{output}"
        );
        assert!(
            output.contains("export type NonEmpty = {\n  id: string\n}\n"),
            "{output}"
        );
    }

    #[test]
    fn check_plugin_sdk_requires_scope_service_views() {
        let generated = r#"
export interface Foo {
  ping(): Promise<void>
}
export interface Services {
  foo: Foo
}
export type ProcessServices = {
  foo: Foo
}
export type SessionServices = {
}
export type BranchServices = {
}
"#;
        let missing = "export type { Foo } from './branch-services.js';\n";
        let error = check_plugin_sdk(generated, missing)
            .unwrap_err()
            .to_string();
        assert!(error.contains("ProcessServices"), "{error}");
        assert!(error.contains("SessionServices"), "{error}");
        assert!(error.contains("BranchServices"), "{error}");

        let ok = "export type { Foo, ProcessServices, SessionServices, BranchServices } from './branch-services.js';\n";
        assert!(check_plugin_sdk(generated, ok).is_ok());
    }

    #[test]
    fn check_plugin_sdk_rejects_duplicate_and_missing_service_interfaces() {
        let generated = r#"
export interface Foo {
  ping(): Promise<void>
}

export interface Bar {
  pong(): Promise<void>
}

export interface Services {
  foo: Foo
  bar: Bar
}
"#;
        let clean = "export type { Foo, Bar } from './branch-services.js';\n";
        assert!(check_plugin_sdk(generated, clean).is_ok());

        let direct_alias = "export type { Foo } from './branch-services.js';\nexport type Bar = import('./branch-services.js').Bar;\n";
        assert!(check_plugin_sdk(generated, direct_alias).is_ok());

        let renamed_alias = "export type { Foo } from './branch-services.js';\nexport type BarAlias = import('./branch-services.js').Bar;\n";
        let renamed_error = check_plugin_sdk(generated, renamed_alias)
            .unwrap_err()
            .to_string();
        assert!(renamed_error.contains("Bar"), "{renamed_error}");

        let renamed_export = "export type { Foo, Bar as BarAlias } from './branch-services.js';\n";
        let renamed_export_error = check_plugin_sdk(generated, renamed_export)
            .unwrap_err()
            .to_string();
        assert!(
            renamed_export_error.contains("Bar"),
            "{renamed_export_error}"
        );

        let duplicated_interface = "export interface Foo { ping(): Promise<void>; }\nexport type { Bar } from './branch-services.js';\n";
        let duplicate_error = check_plugin_sdk(generated, duplicated_interface)
            .unwrap_err()
            .to_string();
        assert!(duplicate_error.contains("Foo"), "{duplicate_error}");

        let duplicated_type = "export type Foo = { ping(): Promise<void> };\nexport type { Bar } from './branch-services.js';\n";
        let duplicate_type_error = check_plugin_sdk(generated, duplicated_type)
            .unwrap_err()
            .to_string();
        assert!(
            duplicate_type_error.contains("Foo"),
            "{duplicate_type_error}"
        );

        let missing = "export type { Foo } from './branch-services.js';\n";
        let missing_error = check_plugin_sdk(generated, missing)
            .unwrap_err()
            .to_string();
        assert!(missing_error.contains("Bar"), "{missing_error}");
    }

    #[test]
    fn partial_fields_and_replaced_preserve_typed_sessions_and_tool_registry() {
        let input = r#"
export type LaunchRequest = {
  policy?: import('./plugin.js').PermissionPolicy | null
}

export interface ToolRegistry {
  /** @throws {ToolErrorThrown} */
  register(declaration: ToolDefinition, execute: (arg0: ForeignToolCall, arg1: Promise<void>) => import('./plugin.js').ToolResult, options?: ToolRegistrationOptions | null): Promise<void>
  declarations(): Promise<Declarations>
}

export interface Dispatcher {
  /** @throws {AgentErrorThrown} */
  consume(name: string, keys: string[], rebuild: () => number | bigint | Promise<number | bigint>, handler: (arg0: import('./plugin.js').BranchEvent) => void | Promise<void>): Promise<void>
  /** @throws {AgentErrorThrown} */
  listen(name: string, keys: string[], handler: (arg0: import('./plugin.js').BranchEvent) => void | Promise<void>): Promise<void>
}

export interface Sessions {
  launch(request: LaunchRequest): Promise<LaunchReply>
  call(request: CallRequest): Promise<import('./plugin.js').BridgeJsonValue | null>
}
"#;
        let widened = partial_fields(input.to_owned()).unwrap();
        assert!(
            widened.contains("policy?: Partial<import('./plugin.js').PermissionPolicy> | null"),
            "{widened}"
        );
        let rewritten = replaced(widened).unwrap();
        assert!(
            rewritten.contains("launch(request: LaunchRequest): Promise<LaunchReply>"),
            "{rewritten}"
        );
        assert!(
            rewritten.contains(
                "register(declaration: import('./plugin.js').ToolDefinition, execute: import('./plugin.js').ToolExecute, options?: ToolRegistrationOptions | null): Promise<void>"
            ),
            "{rewritten}"
        );
        assert!(rewritten.contains("consume<Extra = never>("), "{rewritten}");
        assert!(rewritten.contains("listen<Extra = never>("), "{rewritten}");
        assert!(
            !rewritten.contains("call(request: CallRequest)"),
            "{rewritten}"
        );

        let missing = replaced("export interface Sessions {}\n".to_owned())
            .unwrap_err()
            .to_string();
        assert!(missing.contains("Sessions.call"), "{missing}");
        assert!(missing.contains("ToolRegistry.register"), "{missing}");
        assert!(missing.contains("Dispatcher.consume"), "{missing}");
        assert!(missing.contains("Dispatcher.listen"), "{missing}");
    }

    #[test]
    fn generated_event_union_covers_core_and_builtin_extension_events_and_sdk_check() {
        let root = crate::root();
        let existing = std::fs::read_to_string(file(&root)).unwrap_or_default();
        let prefix_end = existing
            .find("\nexport type BranchServices = {")
            .and_then(|start| existing[start..].find("\n}\n").map(|end| start + end + 3))
            .unwrap_or(existing.len());
        let generated = crate::events_types::generate(&root, &existing[..prefix_end]).unwrap();
        for required in [
            "export type CoreBranchEvent =",
            "export type BuiltinExtensionBranchEvent =",
            "export type KnownBranchEvent = CoreBranchEvent | BuiltinExtensionBranchEvent",
            "export type ReservedEventDomain = CoreBranchEvent['type']",
            "export type CustomBranchEvent<",
            "type: \"model\"; name: \"call\"; data: ModelCallData",
            "type: \"model\"; name: \"usage\"; data: ModelUsageData",
            "type: \"step\"; name: \"model-start\"; data: ModelStartData",
            "type: \"step\"; name: \"model-output-end\"; data: ModelOutputEndData",
            "type: \"step\"; name: \"tool-call\"; data: ToolCallData",
            "type: \"step\"; name: \"tool-result\"; data: ToolResultData",
            "type: \"turn\"; name: \"start\"; data: TurnStartData",
            "type: \"turn\"; name: \"end\"; data: TurnEndData",
            "type: \"branch\"; name: \"create\"; data: BranchCreateData",
            "type: \"attachments\"; name: \"referenced\"; data: ReferencedAttachments",
            "type: \"auto-review\"; name: \"decision\"; data: AutoReviewDecisionRecord",
            "type: \"goal\"; name: \"state\"; data: GoalStateData",
            "type: \"host-config\"; name: \"created\"; data: HostConfigCreatedData",
            "type: \"host-config\"; name: \"updated\"; data: HostConfigUpdatedData",
            "type: \"host-config\"; name: \"adopted\"; data: HostConfigAdoptedData",
            "type: \"import\"; name: \"imported\"; data: ImportProvenanceData",
            "type: \"migration\"; name: \"imported\"; data: LegacyMigrationProvenanceData",
            "type: \"prompt-state\"; name: \"recovered\"; data: PromptStateRecoveredData",
            "type: \"context-usage\"; name: \"recovered\"; data: ContextUsageRecoveredData",
            "type: \"context-usage\"; name: \"covered\"; data: ContextUsageCoveredData",
            "export type ImportProvenanceData = PortableImportProvenanceData | MigrationImportProvenanceData",
        ] {
            assert!(
                generated.contains(required),
                "missing `{required}` in generated event types"
            );
        }

        let synthetic_branch_services = format!(
            "export interface Foo {{\n  ping(): Promise<void>\n}}\nexport interface Services {{\n  foo: Foo\n}}\n{generated}"
        );
        let missing_events_sdk = "export type { Foo } from './branch-services.js';\n";
        let err = check_plugin_sdk(&synthetic_branch_services, missing_events_sdk)
            .unwrap_err()
            .to_string();
        assert!(err.contains("KnownBranchEvent"), "{err}");
        assert!(err.contains("ReservedEventDomain"), "{err}");
        assert!(err.contains("CustomBranchEvent"), "{err}");

        let ok_sdk = "export type { Foo, KnownBranchEvent, ReservedEventDomain, CustomBranchEvent } from './branch-services.js';\n";
        assert!(check_plugin_sdk(&synthetic_branch_services, ok_sdk).is_ok());
    }

    #[test]
    fn check_service_crates_flags_unlisted_service_crate() {
        let root = std::env::temp_dir().join(format!("dim-service-crates-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (krate, ty) in [
            ("dim-migration", "SessionImport"),
            ("dim-terminal-transport", "TerminalTransport"),
            ("new-face", "NewFace"),
        ] {
            let dir = root.join("crates").join(krate).join("src");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("lib.rs"),
                format!(
                    "pub struct {ty}; #[rutis::service] impl {ty} {{ pub fn ping(&self) {{}} }}"
                ),
            )
            .unwrap();
        }
        let err = check_service_crates(&root, "").unwrap_err().to_string();
        assert!(err.contains("new-face"), "{err}");
        assert!(err.contains("NewFace"), "{err}");
        assert!(
            check_service_crates(
                &root,
                "export interface NewFace {\n  ping(): Promise<void>\n}\n"
            )
            .is_ok()
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn declaration_comparison_accepts_crlf_without_hiding_trailing_newline_or_type_diffs() {
        let path = Path::new("npm/branch-services.d.ts");
        let lf = "export interface Demo {\n  ping(id: string): Promise<void>\n}\n\nexport interface Services {\n  demo: Demo\n}\n";
        let crlf = lf.replace('\n', "\r\n");

        assert!(check_declarations_match(path, lf, lf).is_ok());
        assert!(check_declarations_match(path, &crlf, lf).is_ok());

        let missing_trailing_newline = crlf.trim_end_matches("\r\n");
        let newline_err = check_declarations_match(path, missing_trailing_newline, lf)
            .unwrap_err()
            .to_string();
        assert!(
            newline_err.contains("service declarations are stale"),
            "{newline_err}"
        );

        let mutated_param = crlf.replace("id: string", "id: number");
        let mutated_err = check_declarations_match(path, &mutated_param, lf)
            .unwrap_err()
            .to_string();
        assert!(
            mutated_err.contains("service declarations are stale"),
            "{mutated_err}"
        );

        let crlf_sdk = "export type { Demo } from './branch-services.js';\r\n";
        assert!(check_plugin_sdk(&crlf, crlf_sdk).is_ok());
        let missing_sdk = "export type {} from './branch-services.js';\r\n";
        let sdk_err = check_plugin_sdk(&crlf, missing_sdk)
            .unwrap_err()
            .to_string();
        assert!(sdk_err.contains("Demo"), "{sdk_err}");
    }

    #[test]
    fn base64_types_and_tighten_cancelled_callbacks_update_generated_declarations() {
        let input = concat!(
            "// Generated from the service declarations; do not edit.\n",
            "\n",
            "export type Bytes = string\n",
            "export type PutSessionFile = {\n",
            "  sessionId: string\n",
            "  name: string\n",
            "  content: string\n",
            "}\n",
            "export type ShellWrite = {\n",
            "  taskId: string\n",
            "  data: string\n",
            "}\n",
            "export type SpawnWithStdinRequest = {\n",
            "  stdin?: string | null\n",
            "}\n",
            "export type ReadOutputReply = {\n",
            "  data: string\n",
            "  eof: boolean\n",
            "}\n",
            "export interface Demo {\n",
            "  wait(listener: () => void | Promise<void>, cancelled: () => void | Promise<void>, discard: () => void | Promise<void>): Promise<void>\n",
            "}\n",
        );
        let updated = tighten_cancelled_callbacks(base64_types(input.to_owned()).unwrap());
        assert!(
            updated.contains("export type Base64String = string;\n"),
            "{updated}"
        );
        assert!(
            updated.contains("export type Bytes = Base64String\n"),
            "{updated}"
        );
        assert!(updated.contains("  content: Base64String\n"), "{updated}");
        assert!(updated.contains("  data: Base64String\n"), "{updated}");
        assert!(
            updated.contains("  stdin?: Base64String | null\n"),
            "{updated}"
        );
        assert!(
            updated.contains(
                "listener: () => void | Promise<void>, cancelled: () => Promise<void>, discard: () => void | Promise<void>"
            ),
            "{updated}"
        );
        assert!(
            base64_types("// Generated from the service declarations; do not edit.\n".to_owned())
                .is_err()
        );
    }
}
