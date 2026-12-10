use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const SCOPES: [&str; 3] = ["npm", "runtime", "crates"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retired {
    pub old: String,
    pub new: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub file: String,
    pub line: usize,
    pub old: String,
    pub new: String,
}

pub fn check(root: &Path) -> Result<()> {
    let names = load(root)?;
    let files = files(root)?;
    let mut hits = Vec::new();
    for file in &files {
        let Ok(text) = std::fs::read_to_string(file) else {
            continue;
        };
        if !is_comment_bearing(file) {
            continue;
        }
        for (index, line) in text.lines().enumerate() {
            hits.extend(hits_on(&names, file, index + 1, line));
        }
    }
    if hits.is_empty() {
        println!(
            "retired names passed ({} names, {} files)",
            names.len(),
            files.len()
        );
        return Ok(());
    }
    let listing = hits
        .iter()
        .map(|hit| format!("{}:{}: {} -> {}", hit.file, hit.line, hit.old, hit.new))
        .collect::<Vec<_>>()
        .join("\n");
    Err(format!("retired names are still referenced:\n{listing}").into())
}

fn load(root: &Path) -> Result<Vec<Retired>> {
    let text = std::fs::read_to_string(root.join("xtask/retired-names.json"))?;
    let document: Value = serde_json::from_str(&text)?;
    let names = document["names"]
        .as_array()
        .ok_or("retired-names.json needs a names array")?
        .iter()
        .map(|entry| {
            Ok(Retired {
                old: entry["old"].as_str().ok_or("an entry needs old")?.into(),
                new: entry["new"].as_str().ok_or("an entry needs new")?.into(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(names)
}

fn files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for scope in SCOPES {
        let path = root.join(scope);
        if !path.exists() {
            continue;
        }
        for entry in walk(&path)? {
            let relative = entry
                .strip_prefix(root)
                .unwrap_or(&entry)
                .to_string_lossy()
                .replace('\\', "/");
            if is_scanned(&relative) {
                files.push(entry);
            }
        }
    }
    files.sort();
    Ok(files)
}

fn walk(path: &Path) -> Result<Vec<PathBuf>> {
    let output = Command::new("git")
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .arg(path)
        .output()?;
    if !output.status.success() {
        return Err(format!("git ls-files failed for {}", path.display()).into());
    }
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| PathBuf::from(String::from_utf8_lossy(entry).into_owned()))
        .collect())
}

fn is_scanned(relative: &str) -> bool {
    (relative.starts_with("npm/") && relative.ends_with(".d.ts"))
        || (relative.starts_with("runtime/") && relative.ends_with(".ts"))
        || (relative.starts_with("crates/") && relative.ends_with(".rs"))
}

fn is_comment_bearing(_file: &Path) -> bool {
    true
}

fn occurs(text: &str, name: &str) -> bool {
    let mut start = 0;
    while let Some(found) = text[start..].find(name) {
        let at = start + found;
        let after = text[at + name.len()..].chars().next();
        let before = text[..at].chars().next_back();
        let continues = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        let _ = before;
        if !continues(after) {
            return true;
        }
        start = at + name.len();
    }
    false
}

pub fn hits_on(names: &[Retired], file: &Path, line: usize, text: &str) -> Vec<Hit> {
    let migration = names.iter().any(|name| {
        text.contains(&name.old)
            && text.contains(&name.new)
            && (text.contains("->")
                || text.contains('→')
                || text.contains("retired")
                || text.contains("replaced"))
    });
    if migration {
        return Vec::new();
    }
    names
        .iter()
        .filter(|name| occurs(text, &name.old))
        .map(|name| Hit {
            file: file.to_string_lossy().into_owned(),
            line,
            old: name.old.clone(),
            new: name.new.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Vec<Retired> {
        vec![
            Retired {
                old: "TreeCommands".into(),
                new: "TimelineTree".into(),
            },
            Retired {
                old: "TimelineTree::query".into(),
                new: "timelineTree.read".into(),
            },
        ]
    }

    #[test]
    fn a_line_that_names_the_old_operation_is_a_hit() {
        let hits = hits_on(
            &names(),
            Path::new("crates/example/src/lib.rs"),
            7,
            "call `TreeCommands::get`",
        );
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].line, 7);
    }

    #[test]
    fn the_migration_sentence_stays_legal() {
        for line in [
            "`treeCommands` -> `timelineTree`",
            "the retired `TreeCommands` became `TimelineTree`",
            "`TimelineTree::query` was replaced by `timelineTree.read`",
        ] {
            assert!(
                hits_on(&names(), Path::new("crates/example/src/lib.rs"), 1, line).is_empty(),
                "{line}"
            );
        }
    }
}
