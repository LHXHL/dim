use crate::modules;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PackageRoles {
    pub foundation: BTreeSet<String>,
    pub client_or_isolated: BTreeSet<String>,
    pub leaf_plugin: BTreeSet<String>,
    pub host_or_delivery: BTreeSet<String>,
    pub legacy_fragment_or_split: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BridgeItem {
    pub file: String,
    pub item: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModuleBoundaries {
    pub package_roles: PackageRoles,
    pub leaf_plugin_server_dependencies: BTreeSet<String>,
    pub root_module_caps: BTreeMap<String, usize>,
    pub capabilities_host_bridges: BTreeSet<BridgeItem>,
}

fn check_dependency(name: &str, dep: &str) -> Result<()> {
    if name == "dim-agent-types" && !modules::TYPES_VALUE_DEPENDENCIES.contains(&dep) {
        return Err("types must not depend on runtime/capabilities".into());
    }
    if name == "dim-agent-runtime" && (dep == "dim-agent-capabilities" || dep == "dim-app-server") {
        return Err("runtime must not depend on capabilities/server".into());
    }
    if name == "dim-agent-capabilities" && dep == "dim-app-server" {
        return Err("capabilities must not depend on server".into());
    }
    if name == "xtask-check" && (dep.starts_with("dim-") || dep == "rutis") {
        return Err(format!("xtask-check must stay free of business/runtime crate {dep}").into());
    }
    Ok(())
}

fn cargo_metadata(root: &Path) -> Result<Value> {
    let output = std::process::Command::new("cargo")
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
        ])
        .current_dir(root)
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn visit_dependencies(
    metadata: &Value,
    mut visit: impl FnMut(&str, &str) -> Result<()>,
) -> Result<()> {
    let packages = metadata["packages"]
        .as_array()
        .ok_or("cargo metadata packages missing")?;
    for package in packages {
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

fn is_workspace_product_dep(dep: &str) -> bool {
    dep == "dimcode" || dep.starts_with("dim-")
}

fn verify_package_roles(
    boundaries: &ModuleBoundaries,
    crate_deps: &BTreeMap<String, BTreeSet<String>>,
) -> Result<()> {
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
            if !is_workspace_product_dep(dep) {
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
                    _ => {}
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
    Ok(())
}

fn crate_normal_dependencies(
    root: &Path,
    metadata: &Value,
) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let crates_dir = root.join("crates");
    let packages = metadata["packages"]
        .as_array()
        .ok_or("cargo metadata packages missing")?;
    let mut result = BTreeMap::new();
    for package in packages {
        let manifest = package["manifest_path"]
            .as_str()
            .ok_or("manifest_path missing")?;
        if !Path::new(manifest).starts_with(&crates_dir) {
            continue;
        }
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
        result.insert(name.to_owned(), normal);
    }
    Ok(result)
}

fn verify_root_module_caps(root: &Path, caps: &BTreeMap<String, usize>) -> Result<()> {
    for (package, cap) in caps {
        let lib_path = root.join("crates").join(package).join("src/lib.rs");
        let text = std::fs::read_to_string(&lib_path)
            .map_err(|error| format!("{}: {error}", lib_path.display()))?;
        let ast =
            syn::parse_file(&text).map_err(|error| format!("{}: {error}", lib_path.display()))?;
        let count = ast
            .items
            .iter()
            .filter(|item| {
                matches!(
                    item,
                    syn::Item::Mod(module) if !crate::access::is_cfg_test(&module.attrs)
                )
            })
            .count();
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
    Ok(())
}

fn collect_rust_files(directory: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    if !directory.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_rust_files(&path, files)?;
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
    Ok(())
}

fn scan_host_bridge_items(items: &[syn::Item], file: &str, found: &mut BTreeSet<BridgeItem>) {
    for item in items {
        match item {
            syn::Item::Mod(module) if !crate::access::is_cfg_test(&module.attrs) => {
                if let Some((_, inner)) = &module.content {
                    scan_host_bridge_items(inner, file, found);
                }
            }
            syn::Item::Struct(structure)
                if !crate::access::is_cfg_test(&structure.attrs)
                    && matches!(structure.vis, syn::Visibility::Public(_)) =>
            {
                let name = structure.ident.to_string();
                if name.ends_with("Host") || name.ends_with("Cell") {
                    found.insert(BridgeItem {
                        file: file.to_owned(),
                        item: name,
                    });
                }
            }
            _ => {}
        }
    }
}

fn verify_capabilities_host_bridges(root: &Path, allowed: &BTreeSet<BridgeItem>) -> Result<()> {
    let src_dir = root.join("crates/dim-agent-capabilities/src");
    let mut files = Vec::new();
    collect_rust_files(&src_dir, &mut files)?;
    files.sort();
    let mut found = BTreeSet::new();
    for path in files {
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if crate::access::is_test_file(&relative) {
            continue;
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let ast = syn::parse_file(&text).map_err(|error| format!("{}: {error}", path.display()))?;
        scan_host_bridge_items(&ast.items, &relative, &mut found);
    }
    let added: Vec<_> = found
        .difference(allowed)
        .map(|entry| format!("{}: {}", entry.file, entry.item))
        .collect();
    if !added.is_empty() {
        return Err(format!(
            "new capabilities Host/Cell bridges are not in {FILE} (only shrink):\n{}",
            added.join("\n")
        )
        .into());
    }
    let stale: Vec<_> = allowed
        .difference(&found)
        .map(|entry| format!("{}: {}", entry.file, entry.item))
        .collect();
    if !stale.is_empty() {
        return Err(format!(
            "stale capabilitiesHostBridges entries in {FILE} must be deleted:\n{}",
            stale.join("\n")
        )
        .into());
    }
    Ok(())
}

pub fn check(root: &Path) -> Result<()> {
    let metadata = cargo_metadata(root)?;
    visit_dependencies(&metadata, check_dependency)?;
    let boundaries = load_boundaries(root)?;
    let crate_deps = crate_normal_dependencies(root, &metadata)?;
    verify_package_roles(&boundaries, &crate_deps)?;
    verify_root_module_caps(root, &boundaries.root_module_caps)?;
    verify_capabilities_host_bridges(root, &boundaries.capabilities_host_bridges)?;
    modules::check(root)?;
    println!("crate and module boundaries passed");
    Ok(())
}

pub fn write(root: &Path, out: &Path) -> Result<()> {
    let metadata = cargo_metadata(root)?;
    let mut edges = Vec::new();
    let mut graph = String::from("%% Generated from cargo metadata; do not edit.\nflowchart LR\n");
    visit_dependencies(&metadata, |name, dep| {
        if !dep.starts_with("dim-") && dep != "rutis" {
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
        assert!(check_dependency("xtask-check", "dim-agent-types").is_err());
        assert!(check_dependency("xtask-check", "dim-app-server").is_err());
        assert!(check_dependency("xtask-check", "rutis").is_err());
        assert!(check_dependency("xtask-check", "rutis-types").is_ok());
        assert!(check_dependency("xtask-check", "syn").is_ok());
    }

    #[test]
    fn package_roles_enforce_classification_and_leaf_ratchets() {
        let boundaries = ModuleBoundaries {
            package_roles: PackageRoles {
                foundation: BTreeSet::from(["dim-agent-types".into(), "dim-agent-runtime".into()]),
                client_or_isolated: BTreeSet::from(["dim-client".into()]),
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
            ("dim-goal".into(), BTreeSet::from(["dim-app-server".into()])),
            (
                "dim-codemode".into(),
                BTreeSet::from(["dim-agent-runtime".into()]),
            ),
            (
                "dim-app-server".into(),
                BTreeSet::from(["dim-agent-runtime".into()]),
            ),
        ]);
        verify_package_roles(&boundaries, &deps).unwrap();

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
            .get_mut("dim-client")
            .unwrap()
            .insert("dim-app-server".into());
        assert!(verify_package_roles(&boundaries, &upward_client).is_err());

        deps.insert("dim-unclassified".into(), BTreeSet::new());
        assert!(verify_package_roles(&boundaries, &deps).is_err());
    }

    #[test]
    fn root_module_caps_and_host_bridges_only_shrink() {
        let dir = tempfile::tempdir().unwrap();
        let cap_src = dir.path().join("crates/dim-agent-capabilities/src");
        std::fs::create_dir_all(&cap_src).unwrap();
        std::fs::write(
            cap_src.join("lib.rs"),
            "pub mod a;\nmod b;\n#[cfg(test)]\nmod tests {}\npub struct AlphaHost;\n",
        )
        .unwrap();

        let caps = BTreeMap::from([("dim-agent-capabilities".to_owned(), 2usize)]);
        verify_root_module_caps(dir.path(), &caps).unwrap();
        assert!(
            verify_root_module_caps(
                dir.path(),
                &BTreeMap::from([("dim-agent-capabilities".to_owned(), 1usize)]),
            )
            .is_err()
        );
        assert!(
            verify_root_module_caps(
                dir.path(),
                &BTreeMap::from([("dim-agent-capabilities".to_owned(), 3usize)]),
            )
            .is_err()
        );

        let allowed = BTreeSet::from([BridgeItem {
            file: "crates/dim-agent-capabilities/src/lib.rs".into(),
            item: "AlphaHost".into(),
        }]);
        verify_capabilities_host_bridges(dir.path(), &allowed).unwrap();
        assert!(verify_capabilities_host_bridges(dir.path(), &BTreeSet::new()).is_err());
    }
}
