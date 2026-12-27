use crate::modules::{self, BridgeItem, CargoMetadata, SourceInventory};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    process::Command,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const FILE: &str = "xtask/module-boundaries.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Foundation,
    ClientOrIsolated,
    LeafPlugin,
    HostOrDelivery,
    LegacyFragmentOrSplit,
}

impl Role {
    fn strictness(self) -> u8 {
        match self {
            Self::LegacyFragmentOrSplit => 0,
            Self::HostOrDelivery => 1,
            Self::LeafPlugin => 2,
            Self::ClientOrIsolated => 3,
            Self::Foundation => 4,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PackageRoles {
    pub foundation: BTreeSet<String>,
    pub client_or_isolated: BTreeSet<String>,
    pub leaf_plugin: BTreeSet<String>,
    pub host_or_delivery: BTreeSet<String>,
    pub legacy_fragment_or_split: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModuleBoundaries {
    pub package_roles: PackageRoles,
    pub leaf_plugin_server_dependencies: BTreeSet<String>,
    pub root_module_caps: BTreeMap<String, usize>,
    pub capabilities_host_bridges: BTreeSet<BridgeItem>,
}

type ProductDependencies = BTreeMap<String, BTreeSet<String>>;

fn check_dependency(name: &str, dep: &str, products: &ProductDependencies) -> Result<()> {
    if name == "dim-agent-types" && !modules::TYPES_VALUE_DEPENDENCIES.contains(&dep) {
        return Err("types must not depend on runtime/capabilities".into());
    }
    if name == "dim-agent-runtime" && (dep == "dim-agent-capabilities" || dep == "dim-app-server") {
        return Err("runtime must not depend on capabilities/server".into());
    }
    if name == "dim-agent-capabilities" && dep == "dim-app-server" {
        return Err("capabilities must not depend on server".into());
    }
    if name == "xtask-check"
        && (products.contains_key(dep) || dep.starts_with("dim-") || dep == "rutis")
    {
        return Err(format!("xtask-check must stay free of business/runtime crate {dep}").into());
    }
    Ok(())
}

fn visit_dependencies(
    metadata: &CargoMetadata,
    mut visit: impl FnMut(&str, &str) -> Result<()>,
) -> Result<()> {
    for package in &metadata.packages {
        let name = package["name"].as_str().ok_or("package name missing")?;
        let deps = package["dependencies"]
            .as_array()
            .ok_or("package dependencies missing")?;
        for dep in deps {
            let dep_name = dep["name"].as_str().ok_or("dependency name missing")?;
            visit(name, dep_name)?;
        }
    }
    Ok(())
}

fn load_boundaries(root: &Path) -> Result<ModuleBoundaries> {
    let path = root.join(FILE);
    let text =
        std::fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?)
}

fn role_map(roles: &PackageRoles) -> Result<BTreeMap<String, Role>> {
    let mut map = BTreeMap::new();
    let groups = [
        (&roles.foundation, Role::Foundation),
        (&roles.client_or_isolated, Role::ClientOrIsolated),
        (&roles.leaf_plugin, Role::LeafPlugin),
        (&roles.host_or_delivery, Role::HostOrDelivery),
        (&roles.legacy_fragment_or_split, Role::LegacyFragmentOrSplit),
    ];
    for (packages, role) in groups {
        for package in packages {
            if map.insert(package.clone(), role).is_some() {
                return Err(format!("{FILE}: duplicate package role entry for {package}").into());
            }
        }
    }
    Ok(map)
}

fn verify_package_roles(
    boundaries: &ModuleBoundaries,
    crate_deps: &ProductDependencies,
) -> Result<BTreeMap<String, Role>> {
    let roles = role_map(&boundaries.package_roles)?;
    for name in crate_deps.keys() {
        if !roles.contains_key(name) {
            return Err(format!(
                "unclassified crate {name}: classify its architectural role in {FILE}"
            )
            .into());
        }
    }
    for name in roles.keys() {
        if !crate_deps.contains_key(name) {
            return Err(
                format!("{FILE}: stale package {name} no longer exists under crates/").into(),
            );
        }
    }
    let mut actual_leaf_server_deps = BTreeSet::new();
    for (name, normal_deps) in crate_deps {
        let role = roles[name];
        for dep in normal_deps {
            if !crate_deps.contains_key(dep) && dep != "dimcode" && !dep.starts_with("dim-") {
                continue;
            }
            match role {
                Role::Foundation => match name.as_str() {
                    "dim-agent-types" => {
                        return Err(format!("dim-agent-types cannot depend on {dep}").into());
                    }
                    "dim-agent-runtime" if dep != "dim-agent-types" => {
                        return Err(format!("dim-agent-runtime cannot depend on {dep}").into());
                    }
                    "dim-agent-capabilities"
                        if dep != "dim-agent-types" && dep != "dim-agent-runtime" =>
                    {
                        return Err(format!("dim-agent-capabilities cannot depend on {dep}").into());
                    }
                    _ => {
                        if !boundaries.package_roles.foundation.contains(dep) {
                            return Err(format!(
                                "foundation crate {name} cannot depend on \
                                 non-foundation crate {dep}"
                            )
                            .into());
                        }
                    }
                },
                Role::ClientOrIsolated => {
                    let allowed = dep == "dim-agent-types"
                        || boundaries.package_roles.client_or_isolated.contains(dep);
                    if !allowed {
                        return Err(format!(
                            "client/isolated crate {name} cannot depend on host/agent crate {dep}"
                        )
                        .into());
                    }
                }
                Role::LeafPlugin => {
                    if dep == "dim-cli" || dep == "dimcode" {
                        return Err(format!(
                            "leaf plugin {name} cannot depend on delivery crate {dep}"
                        )
                        .into());
                    }
                    if boundaries
                        .package_roles
                        .legacy_fragment_or_split
                        .contains(dep)
                    {
                        return Err(format!(
                            "leaf plugin {name} cannot depend on internal fragment {dep}"
                        )
                        .into());
                    }
                    if dep == "dim-app-server" {
                        actual_leaf_server_deps.insert(name.clone());
                        if !boundaries.leaf_plugin_server_dependencies.contains(name) {
                            return Err(format!(
                                "leaf plugin {name} cannot depend on dim-app-server"
                            )
                            .into());
                        }
                    }
                }
                Role::HostOrDelivery | Role::LegacyFragmentOrSplit => {
                    if name == "dim-endpoint"
                        && !matches!(dep.as_str(), "dim-agent-types" | "dim-agent-capabilities")
                    {
                        return Err(format!(
                            "dim-endpoint may depend only on dim-agent-types or dim-agent-capabilities, not {dep}"
                        )
                        .into());
                    }
                    if name == "dim-app-server" && (dep == "dim-cli" || dep == "dimcode") {
                        return Err(format!("dim-app-server cannot depend on {dep}").into());
                    }
                    if name == "dim-cli" && dep == "dimcode" {
                        return Err("dim-cli cannot depend on dimcode".into());
                    }
                    if role == Role::LegacyFragmentOrSplit && (dep == "dim-cli" || dep == "dimcode")
                    {
                        return Err(format!(
                            "legacy fragment {name} cannot depend on delivery crate {dep}"
                        )
                        .into());
                    }
                }
            }
        }
    }
    for listed in &boundaries.leaf_plugin_server_dependencies {
        if !boundaries.package_roles.leaf_plugin.contains(listed) {
            return Err(format!(
                "{FILE}: {listed} in leafPluginServerDependencies is not a leafPlugin"
            )
            .into());
        }
        if !actual_leaf_server_deps.contains(listed) {
            return Err(
                format!("{FILE}: stale leafPluginServerDependencies entry {listed}").into(),
            );
        }
    }
    if let Some(path) = find_path(crate_deps, "dim-cli", "dim-app-server") {
        return Err(format!(
            "dim-cli must not reach dim-app-server via normal dependencies: {}",
            path.join(" -> ")
        )
        .into());
    }
    Ok(roles)
}

fn find_path(crate_deps: &ProductDependencies, from: &str, target: &str) -> Option<Vec<String>> {
    let mut queue = std::collections::VecDeque::from([vec![from.to_owned()]]);
    let mut seen = BTreeSet::from([from.to_owned()]);
    while let Some(path) = queue.pop_front() {
        let current = path.last()?;
        let Some(deps) = crate_deps.get(current) else {
            continue;
        };
        for dep in deps {
            if dep == target {
                let mut found = path;
                found.push(dep.clone());
                return Some(found);
            }
            if seen.insert(dep.clone()) {
                let mut next = path.clone();
                next.push(dep.clone());
                queue.push_back(next);
            }
        }
    }
    None
}

fn product_dependencies(metadata: &CargoMetadata) -> Result<ProductDependencies> {
    let mut normal_deps = BTreeMap::new();
    for package in metadata.product_packages() {
        let name = package["name"].as_str().ok_or("package name missing")?;
        let deps = package["dependencies"]
            .as_array()
            .ok_or("dependencies missing")?;
        let mut normal = BTreeSet::new();
        for dep in deps {
            if dep["kind"].is_null() {
                let dep_name = dep["name"].as_str().ok_or("dependency name missing")?;
                normal.insert(dep_name.to_owned());
            }
        }
        normal_deps.insert(name.to_owned(), normal);
    }
    Ok(normal_deps)
}

fn verify_sources(boundaries: &ModuleBoundaries, sources: &SourceInventory) -> Result<()> {
    for (package, cap) in &boundaries.root_module_caps {
        let Some(&count) = sources.root_modules.get(package) else {
            return Err(
                format!("{FILE}: no product library for rootModuleCaps key {package}").into(),
            );
        };
        if count > *cap {
            return Err(
                format!("{package} has {count} top-level modules (cap {cap} in {FILE})").into(),
            );
        }
        if count < *cap {
            return Err(format!(
                "{package} top-level modules shrank to {count}; lower {cap} in {FILE}"
            )
            .into());
        }
    }
    let found = &sources.capabilities_host_bridges;
    let allowed = &boundaries.capabilities_host_bridges;
    if let Some(added) = found.difference(allowed).next() {
        return Err(format!("new capabilities Host/Cell bridge not in {FILE}: {added}").into());
    }
    if let Some(stale) = allowed.difference(found).next() {
        return Err(format!("{FILE}: remove stale capabilities Host/Cell bridge {stale}").into());
    }
    Ok(())
}

fn verify_ratchet_against_base(
    base: &ModuleBoundaries,
    candidate: &ModuleBoundaries,
    roles: &BTreeMap<String, Role>,
) -> Result<()> {
    for (package, base_cap) in &base.root_module_caps {
        if !roles.contains_key(package) {
            continue;
        }
        let Some(candidate_cap) = candidate.root_module_caps.get(package) else {
            return Err(format!(
                "{FILE}: cannot drop rootModuleCaps entry for {package} \
                 (accepted base cap {base_cap})"
            )
            .into());
        };
        if candidate_cap > base_cap {
            return Err(format!(
                "{FILE}: rootModuleCaps for {package} increased from {base_cap} \
                 to {candidate_cap} (only shrink)"
            )
            .into());
        }
    }

    fn reject_additions<T: Ord + std::fmt::Display>(
        field: &str,
        accepted: &BTreeSet<T>,
        proposed: &BTreeSet<T>,
    ) -> Result<()> {
        if let Some(added) = proposed.difference(accepted).next() {
            return Err(format!("{FILE}: cannot add {field} entry {added} (only shrink)").into());
        }
        Ok(())
    }
    reject_additions(
        "leafPluginServerDependencies",
        &base.leaf_plugin_server_dependencies,
        &candidate.leaf_plugin_server_dependencies,
    )?;
    reject_additions(
        "capabilitiesHostBridges",
        &base.capabilities_host_bridges,
        &candidate.capabilities_host_bridges,
    )?;
    reject_additions(
        "legacyFragmentOrSplit",
        &base.package_roles.legacy_fragment_or_split,
        &candidate.package_roles.legacy_fragment_or_split,
    )?;
    for (package, previous) in role_map(&base.package_roles)? {
        if let Some(current) = roles.get(&package)
            && current.strictness() < previous.strictness()
        {
            return Err(format!(
                "{FILE}: cannot weaken role of {package} from {previous:?} to {current:?}"
            )
            .into());
        }
    }
    Ok(())
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git").current_dir(root).args(args).output()?;
    if !output.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}

fn local_base(root: &Path) -> Result<String> {
    let refs = git(
        root,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/remotes/origin/main",
            "refs/heads/main",
        ],
    )?;
    let mut args = vec!["merge-base", "HEAD"];
    args.extend(refs.lines());
    let main = (!refs.is_empty()).then(|| git(root, &args)).transpose()?;
    if let Ok(second) = git(root, &["rev-parse", "--verify", "HEAD^2"])
        && main.as_ref() != Some(&second)
    {
        return Ok("HEAD^1".into());
    }
    if let Some(base) = main {
        return Ok(base);
    }
    Ok(git(root, &["rev-parse", "--verify", "HEAD^1"]).unwrap_or_else(|_| "HEAD".into()))
}

fn load_direct_base_boundaries(
    root: &Path,
    event: Option<&str>,
    push_before: Option<&str>,
) -> Result<Option<ModuleBoundaries>> {
    let commit = match event {
        Some("pull_request") => "HEAD^1".to_owned(),
        Some("push") => push_before
            .filter(|sha| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
            .filter(|sha| git(root, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_ok())
            .unwrap_or("HEAD^1")
            .to_owned(),
        Some("schedule" | "workflow_dispatch") => "HEAD".to_owned(),
        _ if !root.join(".git").exists() => return Ok(None),
        _ => local_base(root)?,
    };
    let listed = git(root, &["ls-tree", "--name-only", &commit, "--", FILE]).map_err(|error| {
        format!("cannot read direct base {commit} (need fetch-depth >= 2): {error}")
    })?;
    if listed.is_empty() {
        return Ok(None);
    }
    let object = format!("{commit}:{FILE}");
    let text = git(root, &["show", &object])?;
    Ok(Some(
        serde_json::from_str(&text).map_err(|error| format!("{object}: {error}"))?,
    ))
}

fn check_with_env(root: &Path, event: Option<&str>, push_before: Option<&str>) -> Result<()> {
    let metadata = modules::cargo_metadata(root)?;
    let root = &metadata.workspace_root;
    let deps = product_dependencies(&metadata)?;
    visit_dependencies(&metadata, |name, dep| check_dependency(name, dep, &deps))?;
    let boundaries = load_boundaries(root)?;
    let roles = verify_package_roles(&boundaries, &deps)?;
    if let Some(base) = load_direct_base_boundaries(root, event, push_before)? {
        verify_ratchet_against_base(&base, &boundaries, &roles)?;
    }
    let sources = modules::check_with_metadata(&metadata)?;
    verify_sources(&boundaries, &sources)?;
    println!("crate and module boundaries passed");
    Ok(())
}

pub fn check(root: &Path) -> Result<()> {
    check_with_env(
        root,
        std::env::var("GITHUB_EVENT_NAME").ok().as_deref(),
        std::env::var("DIM_CI_PUSH_BEFORE").ok().as_deref(),
    )
}

pub fn write(root: &Path, out: &Path) -> Result<()> {
    let metadata = modules::cargo_metadata(root)?;
    let products = product_dependencies(&metadata)?;
    let mut edges = Vec::new();
    let mut graph = String::from("%% Generated from cargo metadata; do not edit.\nflowchart LR\n");
    visit_dependencies(&metadata, |name, dep| {
        if !products.contains_key(dep) && !dep.starts_with("dim-") && dep != "rutis" {
            return Ok(());
        }
        edges.push(json!({"from":name,"to":dep}));
        graph += &format!(
            "  {}[\"{name}\"] --> {}[\"{dep}\"]\n",
            name.replace('-', "_"),
            dep.replace('-', "_")
        );
        Ok(())
    })?;
    std::fs::write(
        out.join("crates.json"),
        serde_json::to_string_pretty(&edges)? + "\n",
    )?;
    std::fs::write(out.join("crates.mmd"), graph)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xtask_check_rejects_business_and_runtime_crates() {
        let products = BTreeMap::from([("custom-product".to_owned(), BTreeSet::new())]);
        assert!(check_dependency("xtask-check", "dim-agent-types", &products).is_err());
        assert!(check_dependency("xtask-check", "dim-app-server", &products).is_err());
        assert!(check_dependency("xtask-check", "custom-product", &products).is_err());
        assert!(check_dependency("xtask-check", "rutis", &products).is_err());
        assert!(check_dependency("xtask-check", "rutis-types", &products).is_ok());
        assert!(check_dependency("xtask-check", "syn", &products).is_ok());
    }

    #[test]
    fn package_roles_enforce_classification_and_leaf_ratchets() {
        let boundaries = ModuleBoundaries {
            package_roles: PackageRoles {
                foundation: BTreeSet::from(["dim-agent-types".into(), "dim-agent-runtime".into()]),
                client_or_isolated: BTreeSet::from(["dim-client".into(), "plain-helper".into()]),
                leaf_plugin: BTreeSet::from(["dim-goal".into(), "dim-codemode".into()]),
                host_or_delivery: BTreeSet::from(["dim-app-server".into()]),
                legacy_fragment_or_split: BTreeSet::new(),
            },
            leaf_plugin_server_dependencies: BTreeSet::from(["dim-goal".into()]),
            root_module_caps: BTreeMap::new(),
            capabilities_host_bridges: BTreeSet::new(),
        };
        let mut deps = BTreeMap::from([
            ("dim-agent-types".into(), BTreeSet::new()),
            (
                "dim-agent-runtime".into(),
                BTreeSet::from(["dim-agent-types".into()]),
            ),
            (
                "dim-client".into(),
                BTreeSet::from(["dim-agent-types".into()]),
            ),
            ("plain-helper".into(), BTreeSet::new()),
            ("dim-goal".into(), BTreeSet::from(["dim-app-server".into()])),
            (
                "dim-codemode".into(),
                BTreeSet::from(["dim-agent-runtime".into()]),
            ),
            (
                "dim-app-server".into(),
                BTreeSet::from(["dim-agent-runtime".into(), "plain-helper".into()]),
            ),
        ]);
        verify_package_roles(&boundaries, &deps).unwrap();

        let mut upward_non_dim_dep = deps.clone();
        upward_non_dim_dep
            .get_mut("dim-agent-types")
            .unwrap()
            .insert("plain-helper".into());
        assert!(verify_package_roles(&boundaries, &upward_non_dim_dep).is_err());

        let mut unapproved_leaf = deps.clone();
        unapproved_leaf
            .get_mut("dim-codemode")
            .unwrap()
            .insert("dim-app-server".into());
        assert!(verify_package_roles(&boundaries, &unapproved_leaf).is_err());

        let mut stale_leaf = deps.clone();
        stale_leaf.get_mut("dim-goal").unwrap().clear();
        assert!(verify_package_roles(&boundaries, &stale_leaf).is_err());

        let mut upward_client = deps.clone();
        upward_client
            .get_mut("plain-helper")
            .unwrap()
            .insert("dim-app-server".into());
        assert!(verify_package_roles(&boundaries, &upward_client).is_err());

        deps.insert("unclassified-pkg".into(), BTreeSet::new());
        assert!(verify_package_roles(&boundaries, &deps).is_err());
    }

    #[test]
    fn dim_cli_cannot_reach_dim_app_server_via_normal_dependencies() {
        let boundaries = ModuleBoundaries {
            package_roles: PackageRoles {
                host_or_delivery: BTreeSet::from([
                    "dim-app-server".into(),
                    "dim-cli".into(),
                    "dim-migration".into(),
                ]),
                ..PackageRoles::default()
            },
            ..ModuleBoundaries::default()
        };
        let clean = BTreeMap::from([
            ("dim-app-server".into(), BTreeSet::new()),
            ("dim-cli".into(), BTreeSet::new()),
            (
                "dim-migration".into(),
                BTreeSet::from(["dim-app-server".into()]),
            ),
        ]);
        verify_package_roles(&boundaries, &clean).unwrap();

        let mut direct = clean.clone();
        direct
            .get_mut("dim-cli")
            .unwrap()
            .insert("dim-app-server".into());
        let error = verify_package_roles(&boundaries, &direct)
            .unwrap_err()
            .to_string();
        assert!(error.contains("dim-cli -> dim-app-server"), "{error}");

        let mut transitive = clean;
        transitive
            .get_mut("dim-cli")
            .unwrap()
            .insert("dim-migration".into());
        let error = verify_package_roles(&boundaries, &transitive)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("dim-cli -> dim-migration -> dim-app-server"),
            "{error}"
        );

        let metadata = CargoMetadata {
            workspace_root: Path::new(".").to_path_buf(),
            packages: vec![
                json!({
                    "name": "dim-app-server",
                    "manifest_path": "./crates/dim-app-server/Cargo.toml",
                    "dependencies": []
                }),
                json!({
                    "name": "dim-cli",
                    "manifest_path": "./crates/dim-cli/Cargo.toml",
                    "dependencies": [
                        {"name": "dim-app-server", "kind": "dev", "target": null}
                    ]
                }),
                json!({
                    "name": "dim-migration",
                    "manifest_path": "./crates/dim-migration/Cargo.toml",
                    "dependencies": []
                }),
            ],
        };
        let deps = product_dependencies(&metadata).unwrap();
        verify_package_roles(&boundaries, &deps).unwrap();

        let metadata = CargoMetadata {
            workspace_root: Path::new(".").to_path_buf(),
            packages: vec![
                json!({
                    "name": "dim-app-server",
                    "manifest_path": "./crates/dim-app-server/Cargo.toml",
                    "dependencies": []
                }),
                json!({
                    "name": "dim-cli",
                    "manifest_path": "./crates/dim-cli/Cargo.toml",
                    "dependencies": [
                        {"name": "dim-migration", "kind": null, "target": "cfg(windows)"}
                    ]
                }),
                json!({
                    "name": "dim-migration",
                    "manifest_path": "./crates/dim-migration/Cargo.toml",
                    "dependencies": [
                        {"name": "dim-app-server", "kind": null, "target": null}
                    ]
                }),
            ],
        };
        let deps = product_dependencies(&metadata).unwrap();
        let error = verify_package_roles(&boundaries, &deps)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("dim-cli -> dim-migration -> dim-app-server"),
            "{error}"
        );
    }

    #[test]
    fn dim_endpoint_depends_only_on_types_or_capabilities() {
        let boundaries = ModuleBoundaries {
            package_roles: PackageRoles {
                foundation: BTreeSet::from([
                    "dim-agent-types".into(),
                    "dim-agent-runtime".into(),
                    "dim-agent-capabilities".into(),
                ]),
                host_or_delivery: BTreeSet::from(["dim-app-server".into(), "dim-endpoint".into()]),
                ..PackageRoles::default()
            },
            ..ModuleBoundaries::default()
        };
        let allowed = BTreeMap::from([
            ("dim-agent-types".into(), BTreeSet::new()),
            ("dim-agent-runtime".into(), BTreeSet::new()),
            ("dim-agent-capabilities".into(), BTreeSet::new()),
            ("dim-app-server".into(), BTreeSet::new()),
            (
                "dim-endpoint".into(),
                BTreeSet::from(["dim-agent-types".into(), "dim-agent-capabilities".into()]),
            ),
        ]);
        verify_package_roles(&boundaries, &allowed).unwrap();

        for forbidden in ["dim-agent-runtime", "dim-app-server"] {
            let mut bad = allowed.clone();
            bad.get_mut("dim-endpoint")
                .unwrap()
                .insert(forbidden.into());
            let error = verify_package_roles(&boundaries, &bad)
                .unwrap_err()
                .to_string();
            assert!(error.contains("dim-endpoint may depend only on"), "{error}");
        }
    }

    #[test]
    fn accepted_boundaries_reject_self_approval_and_allow_debt_removal() {
        use std::fs;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let cli = root.join("crates/dim-cli/src/lib.rs");
        let host = root.join("crates/dim-agent-capabilities/src/host.rs");
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nresolver = '2'\nmembers = ['crates/*']\n",
        )
        .unwrap();
        let package = |name: &str, deps: &str, source: &str| {
            let path = root.join("crates").join(name);
            fs::create_dir_all(path.join("src")).unwrap();
            fs::write(
                path.join("Cargo.toml"),
                format!("[package]\nname = '{name}'\nversion = '0.0.0'\nedition = '2024'\n{deps}"),
            )
            .unwrap();
            fs::write(path.join("src/lib.rs"), source).unwrap();
        };
        let normal = "[dependencies]\ndim-app-server = { path = '../dim-app-server' }";
        let dev = "[dev-dependencies]\ndim-app-server = { path = '../dim-app-server' }";
        package("dim-app-server", "", "");
        package("dim-cli", "", "mod a {} mod b {} #[cfg(test)] mod tests {}");
        package("dim-goal", normal, "");
        package("plain-tool", dev, "");
        package(
            "dim-agent-capabilities",
            "",
            "pub mod host; #[cfg(test)] mod tests { pub mod inner { pub struct TestHost; } }",
        );
        fs::write(&host, "pub struct ModelHost;").unwrap();
        let bridge = BridgeItem {
            file: "crates/dim-agent-capabilities/src/host.rs".into(),
            module: "dim_agent_capabilities::host".into(),
            item: "ModelHost".into(),
        };
        let base = ModuleBoundaries {
            package_roles: PackageRoles {
                foundation: BTreeSet::from(["dim-agent-capabilities".into()]),
                leaf_plugin: BTreeSet::from(["dim-goal".into(), "plain-tool".into()]),
                host_or_delivery: BTreeSet::from(["dim-app-server".into(), "dim-cli".into()]),
                ..PackageRoles::default()
            },
            leaf_plugin_server_dependencies: BTreeSet::from(["dim-goal".into()]),
            root_module_caps: BTreeMap::from([("dim-cli".into(), 2)]),
            capabilities_host_bridges: BTreeSet::from([bridge.clone()]),
        };
        fs::create_dir(root.join("xtask")).unwrap();
        let save = |candidate: &ModuleBoundaries| {
            fs::write(root.join(FILE), serde_json::to_vec(candidate).unwrap()).unwrap();
        };
        let commit = |message: &str| {
            git(
                root,
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    message,
                ],
            )
            .unwrap();
        };
        let pr = || check_with_env(root, Some("pull_request"), None);
        let reject = |expected: &str| {
            let error = pr().unwrap_err().to_string();
            assert!(error.contains(expected), "expected {expected}: {error}");
        };
        git(root, &["init", "-q", "-b", "main"]).unwrap();
        commit("No baseline yet");
        save(&base);
        reject("cannot read direct base HEAD^1");
        git(root, &["add", "--", FILE]).unwrap();
        commit("Bootstrap");
        pr().unwrap();
        check_with_env(&root.join("crates/.."), Some("pull_request"), None).unwrap();
        let before = git(root, &["rev-parse", "HEAD"]).unwrap();
        git(root, &["switch", "-qc", "candidate"]).unwrap();
        let mut raised = base.clone();
        raised.root_module_caps.insert("dim-cli".into(), 3);
        fs::write(&cli, "mod a {} mod b {} mod c {}").unwrap();
        save(&raised);
        git(root, &["add", "--", FILE]).unwrap();
        commit("Raise cap alongside new module");
        reject("increased from 2 to 3");
        assert!(check_with_env(root, None, None).is_err());
        assert!(check_with_env(root, Some("push"), None).is_err());

        let mut candidate = base.clone();
        candidate.root_module_caps.clear();
        save(&candidate);
        reject("cannot drop rootModuleCaps");
        save(&base);
        reject("3 top-level modules");
        fs::write(&cli, "mod a {} mod b {}").unwrap();

        let nested = "pub mod secondary { pub struct ModelHost(pub fn()); }";
        fs::write(&host, format!("pub struct ModelHost; {nested}")).unwrap();
        reject("host::secondary::ModelHost");
        let mut moved = bridge.clone();
        moved.module.push_str("::secondary");
        let mut candidate = base.clone();
        candidate.capabilities_host_bridges.insert(moved.clone());
        save(&candidate);
        reject("cannot add capabilitiesHostBridges");
        fs::write(&host, nested).unwrap();
        candidate.capabilities_host_bridges = BTreeSet::from([moved]);
        save(&candidate);
        reject("cannot add capabilitiesHostBridges");
        let mut moved = bridge;
        moved.file = "crates/dim-agent-capabilities/src/host/mod.rs".into();
        candidate.capabilities_host_bridges = BTreeSet::from([moved]);
        save(&candidate);
        reject("cannot add capabilitiesHostBridges");
        save(&base);
        fs::write(
            &host,
            "#[cfg(unix)] pub struct ModelHost; #[cfg(windows)] pub struct ModelHost;",
        )
        .unwrap();
        reject("duplicate capabilities bridge");
        fs::write(&host, "pub struct ModelHost;").unwrap();

        let mut candidate = base.clone();
        candidate.package_roles.leaf_plugin.remove("plain-tool");
        save(&candidate);
        reject("unclassified crate plain-tool");
        candidate
            .package_roles
            .host_or_delivery
            .insert("plain-tool".into());
        save(&candidate);
        reject("cannot weaken role");
        candidate
            .package_roles
            .host_or_delivery
            .remove("plain-tool");
        candidate
            .package_roles
            .legacy_fragment_or_split
            .insert("plain-tool".into());
        save(&candidate);
        reject("cannot add legacyFragmentOrSplit");
        let mut candidate = base.clone();
        package("dim-goal", dev, "");
        package("plain-tool", normal, "");
        candidate.leaf_plugin_server_dependencies = BTreeSet::from(["plain-tool".into()]);
        save(&candidate);
        reject("cannot add leafPluginServerDependencies");

        package("plain-tool", dev, "");
        candidate.leaf_plugin_server_dependencies.clear();
        fs::write(&host, "").unwrap();
        save(&candidate);
        reject("stale capabilities");
        candidate.capabilities_host_bridges.clear();
        fs::write(&cli, "mod a {}").unwrap();
        save(&candidate);
        reject("shrank to 1");
        candidate.root_module_caps.insert("dim-cli".into(), 1);
        save(&candidate);
        pr().unwrap();
        check_with_env(root, None, None).unwrap();

        commit("Another commit on the candidate");
        save(&raised);
        fs::write(&cli, "mod a {} mod b {} mod c {}").unwrap();
        fs::write(&host, "pub struct ModelHost;").unwrap();
        package("dim-goal", normal, "");
        let error = check_with_env(root, Some("push"), Some(&before)).unwrap_err();
        assert!(error.to_string().contains("increased from 2 to 3"));
    }
}
