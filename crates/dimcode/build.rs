use std::{
    path::{Path, PathBuf},
    process::Command,
};

const FROM_CALLER: &str = "DIM_BUILD_COMMIT";

const BUILD_ID: &str = "DIM_BUILD_ID";

const COMMIT: &str = "DIM_GIT_COMMIT";

const RELEASE: &str = "DIM_RELEASE_BUILD";

fn main() {
    println!("cargo:rerun-if-env-changed={RELEASE}");
    println!("cargo:rerun-if-env-changed={FROM_CALLER}");
    println!("cargo:rerun-if-env-changed={BUILD_ID}");
    let stamp = std::env::var(BUILD_ID)
        .ok()
        .map(|stamp| stamp.trim().to_owned())
        .filter(|stamp| !stamp.is_empty());
    if std::env::var_os(RELEASE).is_some_and(|value| !value.is_empty()) {
        println!("cargo:rustc-env={RELEASE}=1");
        if let Some(stamp) = stamp {
            println!("cargo:rustc-env={BUILD_ID}={stamp}");
        }
        return;
    }
    watch_refs();
    let commit = std::env::var(FROM_CALLER)
        .ok()
        .map(|commit| commit.trim().to_owned())
        .filter(|commit| !commit.is_empty())
        .or_else(|| git(&["rev-parse", "--short=8", "HEAD"]));
    match &commit {
        Some(commit) => println!("cargo:rustc-env={COMMIT}={commit}"),
        None => println!(
            "cargo:warning=git could not resolve HEAD, so this build reports the bare version"
        ),
    }
    if let Some(stamp) = stamp {
        println!("cargo:rustc-env={BUILD_ID}={stamp}");
    }
}

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| text.trim().to_owned())
}

fn resolve(path: &str) -> Option<PathBuf> {
    let path = git(&["rev-parse", "--git-path", path])?;
    let path = Path::new(&path);
    Some(if path.is_absolute() {
        path.to_path_buf()
    } else {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)
    })
}

fn watch_refs() {
    let Some(head) = resolve("HEAD") else {
        return;
    };
    println!("cargo:rerun-if-changed={}", head.display());
    if let Some(reftable) = resolve("reftable").filter(|path| path.is_dir()) {
        println!("cargo:rerun-if-changed={}", reftable.display());
        return;
    }
    if let Some(packed) = resolve("packed-refs").filter(|path| path.is_file()) {
        println!("cargo:rerun-if-changed={}", packed.display());
    }
    let some_ref = git(&["symbolic-ref", "-q", "HEAD"]).and_then(|reference| resolve(&reference));
    let Some(reference) = some_ref else {
        return;
    };
    if reference.exists() {
        println!("cargo:rerun-if-changed={}", reference.display());
        return;
    }
    let Some(refs) = resolve("refs") else {
        return;
    };
    if let Some(inside) = reference
        .ancestors()
        .find(|parent| parent.is_dir() && parent.starts_with(&refs))
    {
        println!("cargo:rerun-if-changed={}", inside.display());
    }
}
