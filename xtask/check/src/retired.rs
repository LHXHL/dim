use crate::Result;
use ra_ap_rustc_lexer::{FrontmatterAllowed, TokenKind, tokenize};
use serde::Deserialize;
use std::{fs, io, path::Path, process::Command};

#[derive(Deserialize)]
struct RetiredNames {
    names: Vec<Retired>,
}

#[derive(Deserialize)]
struct Retired {
    old: String,
    new: String,
}

pub(super) fn check(root: &Path) -> Result<()> {
    let RetiredNames { names } =
        serde_json::from_str(&fs::read_to_string(root.join("xtask/retired-names.json"))?)?;
    let output = Command::new("git")
        .current_dir(root)
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "--deduplicate",
            "-z",
            "--",
            ":(glob)*.md",
            ":(glob)docs/**/*.md",
            ":(glob)npm/**/*.d.ts",
            ":(glob)runtime/**/*.ts",
            ":(glob)crates/**/*.rs",
        ])
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let paths = std::str::from_utf8(&output.stdout)?;
    let mut hits = Vec::new();
    let mut scanned = 0;
    for file in paths.split_terminator('\0') {
        let text = match fs::read_to_string(root.join(file)) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("{file}: {error}").into()),
        };
        scanned += 1;
        let mut scan_line = |line, text: &str| {
            for name in &names {
                if occurs(text, &name.old) && !is_migration(text, name) {
                    hits.push(format!("{file}:{line}: {} -> {}", name.old, name.new));
                }
            }
        };
        if file.ends_with(".rs") {
            let mut offset = 0;
            let mut line = 1;
            for token in tokenize(&text, FrontmatterAllowed::Yes) {
                let end = offset + token.len as usize;
                let token_text = &text[offset..end];
                if matches!(
                    token.kind,
                    TokenKind::LineComment { .. } | TokenKind::BlockComment { .. }
                ) {
                    for (index, text) in token_text.lines().enumerate() {
                        scan_line(line + index, text);
                    }
                }
                line += token_text.bytes().filter(|&byte| byte == b'\n').count();
                offset = end;
            }
        } else {
            for (index, text) in text.lines().enumerate() {
                scan_line(index + 1, text);
            }
        }
    }
    if !hits.is_empty() {
        hits.sort();
        hits.dedup();
        return Err(format!("retired names are still referenced:\n{}", hits.join("\n")).into());
    }
    println!(
        "retired names passed ({} names, {scanned} files)",
        names.len()
    );
    Ok(())
}

fn occurs(text: &str, name: &str) -> bool {
    let continues =
        |character: char| character.is_alphanumeric() || character == '_' || character == '$';
    text.match_indices(name).any(|(at, _)| {
        !text[..at].chars().next_back().is_some_and(continues)
            && !text[at + name.len()..]
                .chars()
                .next()
                .is_some_and(continues)
    })
}

fn is_migration(text: &str, name: &Retired) -> bool {
    occurs(text, &name.new)
        && (text.contains("->")
            || text.contains('→')
            || occurs(text, "retired")
            || occurs(text, "replaced"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_stale_documentation_without_flagging_migrations_or_rust_code() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        assert!(
            Command::new("git")
                .current_dir(root)
                .args(["init", "-q"])
                .status()?
                .success()
        );
        for path in [
            "xtask",
            "docs/design",
            "docs/architecture/rust-agent/plugins",
            "crates/example/src",
            "runtime",
            "npm",
        ] {
            fs::create_dir_all(root.join(path))?;
        }
        fs::write(
            root.join("xtask/retired-names.json"),
            include_str!("../../retired-names.json"),
        )?;
        let docs = root.join("docs/design/timeline-branches.md");
        let plugin = root.join("docs/architecture/rust-agent/plugins/TimelineTree.md");
        let rust = root.join("crates/example/src/lib.rs");
        let ts = root.join("runtime/example.ts");
        let declarations = root.join("npm/example.d.ts");
        fs::write(
            &rust,
            r###"const _: &str = "// TimelineTree::query";
const _: &str = r#"
/* TimelineTree::query */
"#;
fn f() { let _ = TimelineTree::query; }
/// TimelineTree::query
/* nested /* comment */
TimelineTree::input
*/
"###,
        )?;
        fs::write(&ts, "timelineTree.input\ntimelineTree.read\n")?;
        fs::write(&declarations, "timelineTreeControl\n")?;
        fs::write(
            &docs,
            "# Branches\n- treeCommands -> timelineTree; also use timelineTree.query.\n",
        )?;
        fs::write(
            &plugin,
            "# Plugin
Calling timelineTree.input
",
        )?;
        let error = check(root).expect_err("stale names must be rejected");
        assert_eq!(
            error.to_string(),
            concat!(
                "retired names are still referenced:\n",
                "crates/example/src/lib.rs:6: TimelineTree::query -> timelineTree.read\n",
                "crates/example/src/lib.rs:8: TimelineTree::input -> timelineContext.input\n",
                "docs/architecture/rust-agent/plugins/TimelineTree.md:2: timelineTree.input -> timelineContext.input\n",
                "docs/design/timeline-branches.md:2: timelineTree.query -> timelineTree.read\n",
                "npm/example.d.ts:1: timelineTreeControl -> TimelineLifecycle\n",
                "runtime/example.ts:1: timelineTree.input -> timelineContext.input",
            )
        );
        fs::write(
            docs,
            "# Branches\nthe retired treeCommands became timelineTree\nCalling timelineTree.read\n",
        )?;
        fs::write(rust, "const _: &str = \"// TimelineTree::query\";\n")?;
        fs::write(ts, "timelineTree.read\n")?;
        fs::remove_file(declarations)?;
        fs::remove_file(plugin)?;
        check(root)
    }
}
