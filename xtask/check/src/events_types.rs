use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const RESERVED_DOMAINS_CONST: &str = "RESERVED_DOMAINS";

pub(crate) fn generate(root: &Path, existing_declarations: &str) -> Result<String> {
    let already_declared = collect_declared_names(existing_declarations);
    let types_dir = root.join("crates/dim-agent-types/src");
    let events_path = types_dir.join("events.rs");
    let events_ast = syn::parse_file(&std::fs::read_to_string(&events_path)?)?;

    let reserved_domains = parse_reserved_domains(&events_ast, &events_path)?;
    let core_variants = parse_event_kind_variants(&events_ast, &events_path)?;
    let key_map = parse_event_kind_keys(&events_ast, &events_path)?;

    let mut core_entries = Vec::with_capacity(core_variants.len());
    let mut seen_domains = BTreeSet::new();
    for (variant, payload) in &core_variants {
        let Some((domain, name)) = key_map.get(variant) else {
            return Err(format!(
                "{}: EventKind::{variant} has no matching arm in EventKind::key",
                events_path.display()
            )
            .into());
        };
        seen_domains.insert(domain.clone());
        core_entries.push((domain.clone(), name.clone(), payload.clone()));
    }

    let reserved_set: BTreeSet<String> = reserved_domains.iter().cloned().collect();
    if seen_domains != reserved_set {
        let missing_from_reserved: Vec<&str> = seen_domains
            .difference(&reserved_set)
            .map(String::as_str)
            .collect();
        let unused_reserved: Vec<&str> = reserved_set
            .difference(&seen_domains)
            .map(String::as_str)
            .collect();
        return Err(format!(
            "{}: RESERVED_DOMAINS disagrees with EventKind domains (unlisted: [{}], unused: [{}])",
            events_path.display(),
            missing_from_reserved.join(", "),
            unused_reserved.join(", ")
        )
        .into());
    }

    let mut items = BTreeMap::new();
    collect_directory_items(&types_dir, &mut items)?;
    collect_named_items(
        &root.join("crates/dim-app-server/src/permissions/auto_review.rs"),
        &[
            ("ReviewOutcome", "ReviewOutcome"),
            ("ReviewRisk", "ReviewRisk"),
            ("AutoReviewDecisionRecord", "AutoReviewDecisionRecord"),
        ],
        &mut items,
    )?;
    collect_named_items(
        &root.join("crates/dim-goal/src/branch/recovery.rs"),
        &[("BusinessState", "GoalStateData")],
        &mut items,
    )?;
    collect_named_items(
        &root.join("crates/dim-goal/src/text.rs"),
        &[("State", "GoalEventState"), ("Judge", "GoalEventJudge")],
        &mut items,
    )?;
    collect_named_items(
        &root.join("crates/dim-app-server/src/agents/external_agents/runner.rs"),
        &[("BranchExternalCursor", "BranchExternalCursor")],
        &mut items,
    )?;
    collect_named_items(
        &root.join("crates/dim-agent-capabilities/src/tool_registry/host_config.rs"),
        &[
            ("Creation", "HostConfigCreatedData"),
            ("Origin", "HostConfigOrigin"),
            ("Settings", "HostConfigSettings"),
            ("Snapshot", "HostConfigUpdatedData"),
            ("Mount", "HostConfigAdoptedData"),
        ],
        &mut items,
    )?;
    collect_named_items(
        &root.join("crates/dim-agent-runtime/src/config.rs"),
        &[("InstructionMode", "InstructionMode")],
        &mut items,
    )?;
    collect_named_items(
        &root.join("crates/dim-agent-capabilities/src/prompt/recovery.rs"),
        &[
            ("EntryReference", "PromptEntryReference"),
            ("RecoveryState", "PromptRecoveryState"),
            ("Recovered", "PromptStateRecoveredData"),
        ],
        &mut items,
    )?;
    collect_named_items(
        &root.join("crates/dim-agent-capabilities/src/context/usage/mod.rs"),
        &[("Covered", "ContextUsageCoveredData")],
        &mut items,
    )?;

    let mut emitter = Emitter::new(already_declared, items);

    let mut core_union = Vec::with_capacity(core_entries.len());
    for (domain, name, payload) in &core_entries {
        let data_ty = emitter.emit_named(payload)?;
        core_union.push((domain.as_str(), name.as_str(), data_ty));
    }

    let mut extension_union = Vec::new();
    for (domain, name, payload) in [
        ("attachments", "referenced", "ReferencedAttachments"),
        (
            "attachments",
            "steer-candidate",
            "SteerCandidateAttachments",
        ),
        ("auto-review", "decision", "AutoReviewDecisionRecord"),
        ("goal", "state", "GoalStateData"),
        ("external_agent", "cursor", "BranchExternalCursor"),
        ("host-config", "created", "HostConfigCreatedData"),
        ("host-config", "updated", "HostConfigUpdatedData"),
        ("host-config", "adopted", "HostConfigAdoptedData"),
        ("prompt-state", "recovered", "PromptStateRecoveredData"),
        ("context-usage", "covered", "ContextUsageCoveredData"),
    ] {
        let data_ty = emitter.emit_named(payload)?;
        extension_union.push((domain, name, data_ty));
    }
    if !emitter
        .already_declared
        .contains("ContextUsageRecoveredData")
    {
        emitter.emitted.push(
            "export type ContextUsageRecoveredData = import('./plugin.js').BridgeJsonObject & {\n  schema: string\n  source_through: number | bigint\n}\n"
                .to_owned(),
        );
    }
    extension_union.push((
        "context-usage",
        "recovered",
        "ContextUsageRecoveredData".to_owned(),
    ));
    if !emitter
        .already_declared
        .contains("PortableImportProvenanceData")
    {
        emitter.emitted.push(
            "export type PortableImportProvenanceData = {\n  formatVersion: number | bigint\n  source: string\n  importedEventCount: number | bigint\n  meaning: string\n  sourceSessionId?: string\n  sourceBranchId?: string\n  cutSeq?: number | bigint\n  exportedAtMs?: number | bigint\n}\n"
                .to_owned(),
        );
    }
    if !emitter
        .already_declared
        .contains("MigrationImportProvenanceData")
    {
        emitter.emitted.push(
            "export type MigrationImportProvenanceData = {\n  version: number | bigint\n  source: string\n  sourceId: string\n  meaning: string\n}\n"
                .to_owned(),
        );
    }
    if !emitter.already_declared.contains("ImportProvenanceData") {
        emitter.emitted.push(
            "export type ImportProvenanceData = PortableImportProvenanceData | MigrationImportProvenanceData\n"
                .to_owned(),
        );
    }
    extension_union.push(("import", "imported", "ImportProvenanceData".to_owned()));
    if !emitter
        .already_declared
        .contains("LegacyMigrationProvenanceData")
    {
        emitter.emitted.push(
            "export type LegacyMigrationProvenanceData = {\n  version: number | bigint\n  source: string\n  sourceSessionId: string\n  meaning: string\n}\n"
                .to_owned(),
        );
    }
    extension_union.push((
        "migration",
        "imported",
        "LegacyMigrationProvenanceData".to_owned(),
    ));

    let mut out = String::new();
    for decl in &emitter.emitted {
        out.push_str(decl);
        out.push('\n');
    }

    out.push_str(
        "export type BranchEventEnvelope = {\n  id: string\n  sequence: number | bigint\n  create_at: number | bigint\n  tags?: string[]\n  parent_call_id?: string\n}\n\n",
    );

    out.push_str("export type CoreBranchEvent =\n");
    for (domain, name, data_ty) in &core_union {
        out.push_str(&format!(
            "  | (BranchEventEnvelope & {{ type: \"{domain}\"; name: \"{name}\"; data: {data_ty} }})\n"
        ));
    }
    out.push('\n');

    out.push_str("export type BuiltinExtensionBranchEvent =\n");
    for (domain, name, data_ty) in &extension_union {
        out.push_str(&format!(
            "  | (BranchEventEnvelope & {{ type: \"{domain}\"; name: \"{name}\"; data: {data_ty}; context_render?: boolean; context_state?: boolean }})\n"
        ));
    }
    out.push('\n');

    out.push_str(
        "export type KnownBranchEvent = CoreBranchEvent | BuiltinExtensionBranchEvent\n\n",
    );
    out.push_str("export type ReservedEventDomain = CoreBranchEvent['type']\n\n");
    out.push_str(
        "type InvalidEventSegment = '' | `${string}/${string}` | `${string}*${string}`\n\n",
    );
    out.push_str(
        "export type CustomBranchEvent<\n  Domain extends string,\n  Name extends string,\n  Data = import('./plugin.js').BridgeJsonObject,\n> = Domain extends ReservedEventDomain | InvalidEventSegment\n  ? never\n  : Name extends InvalidEventSegment\n    ? never\n    : BranchEventEnvelope & {\n        type: Domain\n        name: Name\n        data: Data\n        context_render?: boolean\n        context_state?: boolean\n      }\n",
    );

    Ok(out)
}

fn collect_declared_names(source: &str) -> BTreeSet<String> {
    source
        .lines()
        .filter_map(|line| {
            line.strip_prefix("export type ")
                .or_else(|| line.strip_prefix("export interface "))
                .and_then(|rest| rest.split([' ', '<', '{', '=']).next())
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
        })
        .collect()
}

fn parse_reserved_domains(ast: &syn::File, path: &Path) -> Result<Vec<String>> {
    for item in &ast.items {
        let syn::Item::Const(declaration) = item else {
            continue;
        };
        if declaration.ident != RESERVED_DOMAINS_CONST {
            continue;
        }
        let syn::Expr::Array(array) = &*declaration.expr else {
            return Err(format!(
                "{}: {RESERVED_DOMAINS_CONST} is not an array",
                path.display()
            )
            .into());
        };
        let mut domains = Vec::with_capacity(array.elems.len());
        for element in &array.elems {
            let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(text),
                ..
            }) = element
            else {
                return Err(format!(
                    "{}: {RESERVED_DOMAINS_CONST} holds a non-string entry",
                    path.display()
                )
                .into());
            };
            domains.push(text.value());
        }
        if domains.is_empty() {
            return Err(format!("{}: {RESERVED_DOMAINS_CONST} is empty", path.display()).into());
        }
        return Ok(domains);
    }
    Err(format!("{}: {RESERVED_DOMAINS_CONST} is missing", path.display()).into())
}

fn parse_event_kind_variants(ast: &syn::File, path: &Path) -> Result<Vec<(String, String)>> {
    for item in &ast.items {
        let syn::Item::Enum(declaration) = item else {
            continue;
        };
        if declaration.ident != "EventKind" {
            continue;
        }
        let mut variants = Vec::new();
        for variant in &declaration.variants {
            let name = variant.ident.to_string();
            if name == "Extension" {
                continue;
            }
            let syn::Fields::Unnamed(fields) = &variant.fields else {
                return Err(format!(
                    "{}: EventKind::{name} is not a tuple variant",
                    path.display()
                )
                .into());
            };
            let Some(field) = fields.unnamed.first() else {
                return Err(
                    format!("{}: EventKind::{name} has no payload field", path.display()).into(),
                );
            };
            let payload = last_type_ident(&field.ty).ok_or_else(|| {
                format!(
                    "{}: EventKind::{name} payload is not a path type",
                    path.display()
                )
            })?;
            variants.push((name, payload));
        }
        return Ok(variants);
    }
    Err(format!("{}: EventKind enum is missing", path.display()).into())
}

fn parse_event_kind_keys(
    ast: &syn::File,
    path: &Path,
) -> Result<BTreeMap<String, (String, String)>> {
    for item in &ast.items {
        let syn::Item::Impl(block) = item else {
            continue;
        };
        if block.trait_.is_some() || last_type_ident(&block.self_ty).as_deref() != Some("EventKind")
        {
            continue;
        }
        for impl_item in &block.items {
            let syn::ImplItem::Fn(function) = impl_item else {
                continue;
            };
            if function.sig.ident != "key" {
                continue;
            }
            let Some(syn::Stmt::Expr(syn::Expr::Match(expr_match), _)) =
                function.block.stmts.first()
            else {
                return Err(format!(
                    "{}: EventKind::key body is not a match expression",
                    path.display()
                )
                .into());
            };
            let mut map = BTreeMap::new();
            for arm in &expr_match.arms {
                let syn::Pat::TupleStruct(pat) = &arm.pat else {
                    continue;
                };
                let Some(variant) = pat.path.segments.last().map(|seg| seg.ident.to_string())
                else {
                    continue;
                };
                if variant == "Extension" {
                    continue;
                }
                let syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(key_lit),
                    ..
                }) = &*arm.body
                else {
                    return Err(format!(
                        "{}: EventKind::key arm for {variant} does not return a string literal",
                        path.display()
                    )
                    .into());
                };
                let value = key_lit.value();
                let Some((domain, name)) = value.split_once('/') else {
                    return Err(format!(
                        "{}: EventKind::key arm for {variant} ({value:?}) is missing '/'",
                        path.display()
                    )
                    .into());
                };
                map.insert(variant, (domain.to_owned(), name.to_owned()));
            }
            return Ok(map);
        }
    }
    Err(format!("{}: impl EventKind::key is missing", path.display()).into())
}

fn collect_directory_items(dir: &Path, items: &mut BTreeMap<String, syn::Item>) -> Result<()> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "rs") {
            let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if file_name == "v1.rs" {
                continue;
            }
            paths.push(path);
        }
    }
    paths.sort();
    for path in paths {
        let ast = syn::parse_file(&std::fs::read_to_string(&path)?)?;
        for item in ast.items {
            match &item {
                syn::Item::Struct(s) if !crate::access::is_cfg_test(&s.attrs) => {
                    items.insert(s.ident.to_string(), item);
                }
                syn::Item::Enum(e) if !crate::access::is_cfg_test(&e.attrs) => {
                    items.insert(e.ident.to_string(), item);
                }
                syn::Item::Type(t) if !crate::access::is_cfg_test(&t.attrs) => {
                    items.insert(t.ident.to_string(), item);
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn collect_named_items(
    path: &Path,
    selected: &[(&str, &str)],
    items: &mut BTreeMap<String, syn::Item>,
) -> Result<()> {
    let ast = syn::parse_file(&std::fs::read_to_string(path)?)?;
    for &(source_name, export_name) in selected {
        let found = ast.items.iter().find(|item| match item {
            syn::Item::Struct(s) => s.ident == source_name,
            syn::Item::Enum(e) => e.ident == source_name,
            syn::Item::Type(t) => t.ident == source_name,
            _ => false,
        });
        let Some(item) = found else {
            return Err(format!("{}: expected item `{source_name}`", path.display()).into());
        };
        items.insert(export_name.to_owned(), item.clone());
    }
    Ok(())
}

struct Emitter {
    already_declared: BTreeSet<String>,
    items: BTreeMap<String, syn::Item>,
    visiting: BTreeSet<String>,
    done: BTreeSet<String>,
    emitted: Vec<String>,
}

impl Emitter {
    fn new(already_declared: BTreeSet<String>, items: BTreeMap<String, syn::Item>) -> Self {
        Self {
            already_declared,
            items,
            visiting: BTreeSet::new(),
            done: BTreeSet::new(),
            emitted: Vec::new(),
        }
    }

    fn external_ts(name: &str) -> Option<&'static str> {
        match name {
            "Usage" => Some("import('./plugin.js').ProviderUsage"),
            "PermissionPolicy" => Some("import('./plugin.js').PermissionPolicy"),
            "ModelConfig" => Some("import('./plugin.js').ModelConfig"),
            "ToolResult" => Some("import('./plugin.js').ToolResult"),
            "ToolCall" => Some("{ id: string; name: string; input: { [key: string]: unknown } }"),
            "ToolEffect" => Some("import('./plugin.js').ToolEffect"),
            "AgentProfile" => Some("import('./plugin.js').AgentProfile"),
            "JsonObject" => Some("import('./plugin.js').BridgeJsonObject"),
            "Value" => Some("import('./plugin.js').BridgeJsonValue"),
            "NonNullBool" => Some("boolean"),
            _ => None,
        }
    }

    fn emit_named(&mut self, name: &str) -> Result<String> {
        if let Some(mapped) = Self::external_ts(name) {
            return Ok(mapped.to_owned());
        }
        if self.already_declared.contains(name) || self.done.contains(name) {
            return Ok(name.to_owned());
        }
        if !self.visiting.insert(name.to_owned()) {
            return Ok(name.to_owned());
        }
        let item = self.items.get(name).cloned().ok_or_else(|| {
            format!("event payload type `{name}` was not found in parsed sources")
        })?;
        let decl = match item {
            syn::Item::Struct(item_struct) => self.emit_struct(name, &item_struct)?,
            syn::Item::Enum(item_enum) => self.emit_enum(name, &item_enum)?,
            syn::Item::Type(item_type) => {
                let target = self.ts_type(&item_type.ty, name)?;
                format!("export type {name} = {target}\n")
            }
            _ => return Err(format!("`{name}` is not a struct, enum, or type alias").into()),
        };
        self.visiting.remove(name);
        self.done.insert(name.to_owned());
        self.emitted.push(decl);
        Ok(name.to_owned())
    }

    fn emit_struct(&mut self, export_name: &str, item: &syn::ItemStruct) -> Result<String> {
        let container = parse_serde_attrs(&item.attrs)?;
        let syn::Fields::Named(named) = &item.fields else {
            return Err(format!("struct `{export_name}` must have named fields").into());
        };
        let mut fields = Vec::new();
        let mut flattened = Vec::new();
        for field in &named.named {
            let attrs = parse_serde_attrs(&field.attrs)?;
            if attrs.skip {
                continue;
            }
            if attrs.flatten {
                flattened.push(self.ts_type(&field.ty, export_name)?);
                continue;
            }
            let raw_name = field
                .ident
                .as_ref()
                .map(|ident| ident.to_string().trim_start_matches("r#").to_owned())
                .unwrap_or_default();
            let wire_name = attrs
                .rename
                .clone()
                .unwrap_or_else(|| apply_rename_all(&raw_name, container.rename_all.as_deref()));
            let (optional, ts_ty) = self.field_ts(&field.ty, &attrs, export_name)?;
            let key = ts_property_key(&wire_name);
            let opt = if optional { "?" } else { "" };
            fields.push(format!("  {key}{opt}: {ts_ty}"));
        }
        if fields.is_empty() && flattened.is_empty() {
            return Ok(format!(
                "export type {export_name} = Record<string, never>\n"
            ));
        }
        let mut decl = String::new();
        if fields.is_empty() {
            decl.push_str(&format!(
                "export type {export_name} = {}\n",
                flattened.join(" & ")
            ));
        } else {
            decl.push_str(&format!("export type {export_name} = {{\n"));
            for field in &fields {
                decl.push_str(field);
                decl.push('\n');
            }
            decl.push('}');
            for flat in &flattened {
                decl.push_str(" & ");
                decl.push_str(flat);
            }
            decl.push('\n');
        }
        Ok(decl)
    }

    fn emit_enum(&mut self, export_name: &str, item: &syn::ItemEnum) -> Result<String> {
        let container = parse_serde_attrs(&item.attrs)?;
        let all_unit = item
            .variants
            .iter()
            .all(|variant| matches!(variant.fields, syn::Fields::Unit));
        if all_unit && container.tag.is_none() && !container.untagged {
            let mut literals = Vec::with_capacity(item.variants.len());
            for variant in &item.variants {
                let attrs = parse_serde_attrs(&variant.attrs)?;
                let wire = attrs.rename.unwrap_or_else(|| {
                    apply_rename_all(&variant.ident.to_string(), container.rename_all.as_deref())
                });
                literals.push(format!("\"{wire}\""));
            }
            return Ok(format!(
                "export type {export_name} = {}\n",
                literals.join(" | ")
            ));
        }

        let mut branches = Vec::with_capacity(item.variants.len());
        for variant in &item.variants {
            let v_attrs = parse_serde_attrs(&variant.attrs)?;
            let wire = v_attrs.rename.unwrap_or_else(|| {
                apply_rename_all(&variant.ident.to_string(), container.rename_all.as_deref())
            });
            if container.untagged {
                match &variant.fields {
                    syn::Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
                        branches.push(self.ts_type(&unnamed.unnamed[0].ty, export_name)?);
                    }
                    syn::Fields::Named(named) => {
                        branches.push(self.inline_fields(
                            named,
                            v_attrs.rename_all.as_deref(),
                            export_name,
                        )?);
                    }
                    _ => {
                        return Err(format!(
                            "unsupported untagged variant `{export_name}::{}`",
                            variant.ident
                        )
                        .into());
                    }
                }
                continue;
            }
            if let Some(tag) = &container.tag {
                let tag_key = ts_property_key(tag);
                if let Some(content) = &container.content {
                    let content_key = ts_property_key(content);
                    match &variant.fields {
                        syn::Fields::Unit => {
                            branches.push(format!("{{ {tag_key}: \"{wire}\" }}"));
                        }
                        syn::Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
                            let inner = self.ts_type(&unnamed.unnamed[0].ty, export_name)?;
                            branches.push(format!(
                                "{{ {tag_key}: \"{wire}\"; {content_key}: {inner} }}"
                            ));
                        }
                        syn::Fields::Named(named) => {
                            let inner = self.inline_fields(
                                named,
                                v_attrs.rename_all.as_deref(),
                                export_name,
                            )?;
                            branches.push(format!(
                                "{{ {tag_key}: \"{wire}\"; {content_key}: {inner} }}"
                            ));
                        }
                        _ => {
                            return Err(format!(
                                "unsupported adjacently tagged variant `{export_name}::{}`",
                                variant.ident
                            )
                            .into());
                        }
                    }
                } else {
                    match &variant.fields {
                        syn::Fields::Unit => {
                            branches.push(format!("{{ {tag_key}: \"{wire}\" }}"));
                        }
                        syn::Fields::Named(named) => {
                            let mut parts = vec![format!("{tag_key}: \"{wire}\"")];
                            for field in &named.named {
                                let attrs = parse_serde_attrs(&field.attrs)?;
                                if attrs.skip {
                                    continue;
                                }
                                let raw_name = field
                                    .ident
                                    .as_ref()
                                    .map(|ident| {
                                        ident.to_string().trim_start_matches("r#").to_owned()
                                    })
                                    .unwrap_or_default();
                                let field_wire = attrs.rename.clone().unwrap_or_else(|| {
                                    apply_rename_all(&raw_name, v_attrs.rename_all.as_deref())
                                });
                                let (optional, ts_ty) =
                                    self.field_ts(&field.ty, &attrs, export_name)?;
                                let opt = if optional { "?" } else { "" };
                                parts.push(format!(
                                    "{}{opt}: {ts_ty}",
                                    ts_property_key(&field_wire)
                                ));
                            }
                            branches.push(format!("{{ {} }}", parts.join("; ")));
                        }
                        _ => {
                            return Err(format!(
                                "unsupported internally tagged variant `{export_name}::{}`",
                                variant.ident
                            )
                            .into());
                        }
                    }
                }
                continue;
            }
            return Err(format!("unsupported enum representation for `{export_name}`").into());
        }

        let mut decl = format!("export type {export_name} =\n");
        for branch in &branches {
            decl.push_str(&format!("  | {branch}\n"));
        }
        Ok(decl)
    }

    fn inline_fields(
        &mut self,
        named: &syn::FieldsNamed,
        rename_all: Option<&str>,
        owner: &str,
    ) -> Result<String> {
        let mut parts = Vec::new();
        for field in &named.named {
            let attrs = parse_serde_attrs(&field.attrs)?;
            if attrs.skip {
                continue;
            }
            let raw_name = field
                .ident
                .as_ref()
                .map(|ident| ident.to_string().trim_start_matches("r#").to_owned())
                .unwrap_or_default();
            let field_wire = attrs
                .rename
                .clone()
                .unwrap_or_else(|| apply_rename_all(&raw_name, rename_all));
            let (optional, ts_ty) = self.field_ts(&field.ty, &attrs, owner)?;
            let opt = if optional { "?" } else { "" };
            parts.push(format!("{}{opt}: {ts_ty}", ts_property_key(&field_wire)));
        }
        if parts.is_empty() {
            Ok("Record<string, never>".to_owned())
        } else {
            Ok(format!("{{ {} }}", parts.join("; ")))
        }
    }

    fn field_ts(
        &mut self,
        ty: &syn::Type,
        attrs: &SerdeAttrs,
        owner: &str,
    ) -> Result<(bool, String)> {
        if let Some(inner) = unwrap_option(ty) {
            let inner_ts = self.ts_type(inner, owner)?;
            if attrs.skip_if_none || attrs.optional_non_null {
                return Ok((true, inner_ts));
            }
            return Ok((attrs.default, format!("{inner_ts} | null")));
        }
        if last_type_ident(ty).as_deref() == Some("NonNullBool") {
            return Ok((attrs.default || attrs.skip_if_any, "boolean".to_owned()));
        }
        let ts = self.ts_type(ty, owner)?;
        Ok((attrs.default || attrs.skip_if_any, ts))
    }

    fn ts_type(&mut self, ty: &syn::Type, owner: &str) -> Result<String> {
        match ty {
            syn::Type::Reference(r) => self.ts_type(&r.elem, owner),
            syn::Type::Paren(p) => self.ts_type(&p.elem, owner),
            syn::Type::Group(g) => self.ts_type(&g.elem, owner),
            syn::Type::Path(path) => {
                let Some(last) = path.path.segments.last() else {
                    return Err("empty type path".into());
                };
                let ident = last.ident.to_string();
                let args = type_args(last);
                match ident.as_str() {
                    "String" | "str" | "PathBuf" | "Path" => Ok("string".to_owned()),
                    "bool" => Ok("boolean".to_owned()),
                    "f32" | "f64" | "u8" | "u16" | "u32" | "i8" | "i16" | "i32" | "NonZeroU32" => {
                        Ok("number".to_owned())
                    }
                    "u64" | "i64" | "u128" | "i128" | "usize" | "isize" | "NonZeroU64" => {
                        Ok("number | bigint".to_owned())
                    }
                    "Box" | "Arc" | "Rc" | "Cow" => {
                        let inner = args
                            .first()
                            .ok_or_else(|| format!("missing type argument on {ident}"))?;
                        self.ts_type(inner, owner)
                    }
                    "Vec" | "VecDeque" | "HashSet" | "BTreeSet" => {
                        let inner = args
                            .first()
                            .ok_or_else(|| format!("missing type argument on {ident}"))?;
                        let inner_ts = self.ts_type(inner, owner)?;
                        if inner_ts.contains(['|', '&', ' ']) {
                            Ok(format!("({inner_ts})[]"))
                        } else {
                            Ok(format!("{inner_ts}[]"))
                        }
                    }
                    "Option" => {
                        let inner = args
                            .first()
                            .ok_or_else(|| format!("missing type argument on {ident}"))?;
                        let inner_ts = self.ts_type(inner, owner)?;
                        Ok(format!("{inner_ts} | null"))
                    }
                    "HashMap" | "BTreeMap" => {
                        let value = args
                            .get(1)
                            .ok_or_else(|| format!("missing value type argument on {ident}"))?;
                        let value_ts = self.ts_type(value, owner)?;
                        Ok(format!("Record<string, {value_ts}>"))
                    }
                    "State" if owner == "GoalStateData" => self.emit_named("GoalEventState"),
                    "Judge" if owner == "GoalStateData" => self.emit_named("GoalEventJudge"),
                    "Origin" if owner == "HostConfigSettings" => {
                        self.emit_named("HostConfigOrigin")
                    }
                    "Settings" if owner == "HostConfigUpdatedData" => {
                        self.emit_named("HostConfigSettings")
                    }
                    "Creation" if owner == "HostConfigUpdatedData" => {
                        self.emit_named("HostConfigCreatedData")
                    }
                    "RecoveryState" if owner == "PromptStateRecoveredData" => {
                        self.emit_named("PromptRecoveryState")
                    }
                    "EntryReference" if owner == "PromptRecoveryState" => {
                        self.emit_named("PromptEntryReference")
                    }
                    other => self.emit_named(other),
                }
            }
            _ => Err(format!("unsupported type in `{owner}`").into()),
        }
    }
}

#[derive(Default)]
struct SerdeAttrs {
    rename: Option<String>,
    rename_all: Option<String>,
    tag: Option<String>,
    content: Option<String>,
    untagged: bool,
    flatten: bool,
    skip: bool,
    default: bool,
    skip_if_none: bool,
    skip_if_any: bool,
    optional_non_null: bool,
}

fn parse_serde_attrs(attrs: &[syn::Attribute]) -> Result<SerdeAttrs> {
    let mut found = SerdeAttrs::default();
    for attr in attrs {
        if !attr.path().is_ident("serde") {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            let key = meta
                .path
                .get_ident()
                .map(ToString::to_string)
                .unwrap_or_default();
            match key.as_str() {
                "rename" => {
                    if meta.input.peek(syn::Token![=]) {
                        let value: syn::LitStr = meta.value()?.parse()?;
                        found.rename = Some(value.value());
                    } else {
                        meta.parse_nested_meta(|inner| {
                            let value: syn::LitStr = inner.value()?.parse()?;
                            if inner.path.is_ident("serialize") {
                                found.rename = Some(value.value());
                            }
                            Ok(())
                        })?;
                    }
                }
                "rename_all" => {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    found.rename_all = Some(value.value());
                }
                "tag" => {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    found.tag = Some(value.value());
                }
                "content" => {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    found.content = Some(value.value());
                }
                "untagged" => found.untagged = true,
                "flatten" => found.flatten = true,
                "skip" | "skip_serializing" => {
                    found.skip = true;
                    skip_meta_value(&meta)?;
                }
                "default" => {
                    found.default = true;
                    skip_meta_value(&meta)?;
                }
                "skip_serializing_if" => {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    found.skip_if_any = true;
                    if value.value() == "Option::is_none" {
                        found.skip_if_none = true;
                    }
                }
                "deserialize_with" => {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    if value.value().ends_with("optional_non_null") {
                        found.optional_non_null = true;
                    }
                }
                _ => skip_meta_value(&meta)?,
            }
            Ok(())
        })?;
    }
    Ok(found)
}

fn skip_meta_value(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<()> {
    if meta.input.peek(syn::Token![=]) {
        meta.value()?.parse::<syn::Expr>()?;
    } else if meta.input.peek(syn::token::Paren) {
        meta.parse_nested_meta(|inner| skip_meta_value(&inner))?;
    }
    Ok(())
}

fn unwrap_option(ty: &syn::Type) -> Option<&syn::Type> {
    let syn::Type::Path(path) = ty else {
        return None;
    };
    let last = path.path.segments.last()?;
    if last.ident != "Option" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
        return None;
    };
    args.args.iter().find_map(|arg| match arg {
        syn::GenericArgument::Type(ty) => Some(ty),
        _ => None,
    })
}

fn type_args(segment: &syn::PathSegment) -> Vec<&syn::Type> {
    match &segment.arguments {
        syn::PathArguments::AngleBracketed(args) => args
            .args
            .iter()
            .filter_map(|arg| match arg {
                syn::GenericArgument::Type(ty) => Some(ty),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn last_type_ident(ty: &syn::Type) -> Option<String> {
    let syn::Type::Path(path) = ty else {
        return None;
    };
    path.path.segments.last().map(|seg| seg.ident.to_string())
}

fn ts_property_key(name: &str) -> String {
    let valid_ident = !name.is_empty()
        && name.chars().enumerate().all(|(i, c)| {
            c == '_'
                || c == '$'
                || (if i == 0 {
                    c.is_ascii_alphabetic()
                } else {
                    c.is_ascii_alphanumeric()
                })
        });
    if valid_ident {
        name.to_owned()
    } else {
        format!("\"{name}\"")
    }
}

fn apply_rename_all(name: &str, rule: Option<&str>) -> String {
    match rule {
        None => name.to_owned(),
        Some("lowercase") => name.to_ascii_lowercase(),
        Some("snake_case") => to_separated(name, '_'),
        Some("kebab-case") => to_separated(name, '-'),
        Some("camelCase") => to_camel_case(name),
        Some(_) => name.to_owned(),
    }
}

fn to_separated(name: &str, sep: char) -> String {
    if name.contains('_') {
        return name.replace('_', &sep.to_string()).to_ascii_lowercase();
    }
    let mut out = String::with_capacity(name.len() + 4);
    for (index, ch) in name.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if index > 0 {
                out.push(sep);
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn to_camel_case(name: &str) -> String {
    if name.contains('_') {
        let mut out = String::with_capacity(name.len());
        for (index, part) in name.split('_').enumerate() {
            if index == 0 {
                out.push_str(part);
            } else {
                let mut chars = part.chars();
                if let Some(first) = chars.next() {
                    out.push(first.to_ascii_uppercase());
                    out.push_str(chars.as_str());
                }
            }
        }
        return out;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(name.len());
    out.push(first.to_ascii_lowercase());
    out.push_str(chars.as_str());
    out
}
