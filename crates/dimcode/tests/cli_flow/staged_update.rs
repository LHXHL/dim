use super::*;
use std::path::Path;

const CURRENT: &str = env!("CARGO_PKG_VERSION");

fn channel() -> &'static str {
    CURRENT
        .split_once('-')
        .map_or("latest", |(_, pre)| pre.split('.').next().unwrap())
}

fn npm_package() -> &'static str {
    if channel() == "alpha" {
        "dimcode-alpha"
    } else {
        "dimcode"
    }
}

fn launcher_name() -> &'static str {
    if channel() == "alpha" {
        "dima"
    } else {
        "dimcode"
    }
}

fn next_version() -> String {
    bump(CURRENT)
}

fn bump(version: &str) -> String {
    let (head, tail) = version.rsplit_once('.').unwrap();
    format!("{head}.{}", tail.parse::<u64>().unwrap() + 1)
}

fn package_json(version: &str, bins: &[(&str, &str)]) -> String {
    let map = bins
        .iter()
        .map(|(key, file)| format!("\"{key}\":\"{file}\""))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"name\":\"{}\",\"version\":\"{version}\",\"bin\":{{{map}}}}}",
        npm_package()
    )
}

const REPORTS_VERSION: &str = r#"#!/bin/sh
target=$0
while [ -L "$target" ]; do
  link=$(readlink "$target")
  case $link in
    /*) target=$link ;;
    *) target=$(dirname "$target")/$link ;;
  esac
done
directory=$(cd "$(dirname "$target")" && pwd) || exit 1
while [ ! -f "$directory/package.json" ] && [ "$directory" != / ]; do directory=$(dirname "$directory"); done
sed -n 's/.*"version":"\([^"]*\)".*/\1/p' "$directory/package.json"
"#;

const BREAKS: &str = "#!/bin/sh\nexit 1\n";

const SLOW_VERSION: &str = r#"#!/bin/sh
target=$0
while [ -L "$target" ]; do
  link=$(readlink "$target")
  case $link in
    /*) target=$link ;;
    *) target=$(dirname "$target")/$link ;;
  esac
done
directory=$(cd "$(dirname "$target")" && pwd) || exit 1
while [ ! -f "$directory/package.json" ] && [ "$directory" != / ]; do directory=$(dirname "$directory"); done
if [ -n "$UPDATE_SLOW" ]; then
  printf 'checking %s\n' "$directory" >> "$UPDATE_CHECKING"
  sleep 2
fi
sed -n 's/.*"version":"\([^"]*\)".*/\1/p' "$directory/package.json"
"#;

struct Installed {
    updater: PathBuf,
    prefix: PathBuf,
    home: Home,
    _root: InstallRoot,
}

struct InstallRoot(PathBuf);

impl InstallRoot {
    fn new() -> Self {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("dim-cli-update-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for InstallRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn install_updater(destination: &Path) {
    let source = Path::new(env!("CARGO_BIN_EXE_dimcode"));
    #[cfg(target_os = "macos")]
    if Command::new("cp")
        .arg("-c")
        .arg(source)
        .arg(destination)
        .status()
        .is_ok_and(|status| status.success())
    {
        return;
    }
    #[cfg(not(target_os = "macos"))]
    if fs::hard_link(source, destination).is_ok() {
        return;
    }
    let output = Command::new("install")
        .args(["-m", "700"])
        .arg(source)
        .arg(destination)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "install {source:?} at {destination:?} failed ({}):\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

impl Installed {
    fn new(version: &str, commands: &[&str]) -> Self {
        let home = Home::new();
        fs::remove_dir_all(home.0.join("rust")).unwrap();
        let root = InstallRoot::new();
        let prefix = root.0.join("node prefix");
        let package = prefix.join("lib/node_modules").join(npm_package());
        fs::create_dir_all(package.join("bin")).unwrap();
        fs::create_dir_all(package.join("node_modules/dimcode-darwin-arm64/bin")).unwrap();
        fs::create_dir_all(prefix.join("bin")).unwrap();
        let updater = package.join("bin/dimcode");
        install_updater(&updater);
        let launcher = package.join("bin/dimcode.mjs");
        fs::write(&launcher, REPORTS_VERSION).unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            package.join("package.json"),
            package_json(version, &[(launcher_name(), "bin/dimcode.mjs")]),
        )
        .unwrap();
        for command in commands {
            std::os::unix::fs::symlink(
                format!("../lib/node_modules/{}/bin/dimcode.mjs", npm_package()),
                prefix.join("bin").join(command),
            )
            .unwrap();
        }
        Self {
            updater: fs::canonicalize(updater).unwrap(),
            prefix: fs::canonicalize(prefix).unwrap(),
            home,
            _root: root,
        }
    }

    fn declare(&self, bins: &[(&str, &str)]) {
        fs::write(
            self.prefix
                .join("lib/node_modules")
                .join(npm_package())
                .join("package.json"),
            package_json(CURRENT, bins),
        )
        .unwrap();
    }

    fn mock_npm(&self) {
        let npm = self.prefix.join("bin/npm");
        fs::write(&npm, MOCK_NPM).unwrap();
        fs::set_permissions(&npm, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn update(&self, version: &str, bins: &[(&str, &str)], settings: &[(&str, &str)]) -> Command {
        let mut command = Command::new(&self.updater);
        let links = bins
            .iter()
            .map(|(key, file)| format!("{key}={file}"))
            .collect::<Vec<_>>()
            .join("\n");
        command
            .args(["--home", self.home.0.to_str().unwrap(), "update"])
            .env("DIMCODE_NPM_PACKAGE", npm_package())
            .env("UPDATE_ARGS", self.home.0.join("install-args"))
            .env("UPDATE_VERSION", version)
            .env("UPDATE_PACKAGE_JSON", package_json(version, bins))
            .env("UPDATE_BINS", links)
            .env("UPDATE_GATE", self.home.0.join("gate"))
            .env("UPDATE_WAITING", self.home.0.join("waiting"));
        for (name, value) in settings {
            command.env(name, value);
        }
        command
    }

    fn release(&self) {
        fs::write(self.home.0.join("gate"), "go").unwrap();
    }

    fn until_waiting(&self) {
        let deadline = Instant::now() + HANG_GUARD;
        while !self.home.0.join("waiting").exists() {
            assert!(
                Instant::now() < deadline,
                "the fake manager never reached its gate"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn try_version(&self, command: &str) -> Result<String, String> {
        let path = self.prefix.join("bin").join(command);
        let output = Command::new(&path)
            .arg("--version")
            .output()
            .map_err(|error| format!("{} does not run: {error}", path.display()))?;
        if !output.status.success() {
            return Err(format!(
                "{} failed ({}): {}",
                path.display(),
                output.status,
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        text.split_whitespace()
            .next_back()
            .map(str::to_owned)
            .ok_or_else(|| format!("{} printed nothing", path.display()))
    }

    fn version(&self, command: &str) -> String {
        self.try_version(command).unwrap()
    }

    fn installed(&self) -> String {
        self.version(launcher_name())
    }

    fn staging(&self) -> PathBuf {
        self.prefix.join(".dimcode-staging").join(npm_package())
    }

    fn recorded(&self) -> Vec<String> {
        fs::read_to_string(self.home.0.join("install-args"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

const MOCK_NPM: &str = r#"#!/bin/sh
: > "$UPDATE_ARGS"
prefix=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --prefix) printf '%s\n' "$1" >> "$UPDATE_ARGS"; prefix=$2; printf '\t%s\n' "$2" >> "$UPDATE_ARGS"; shift 2; continue ;;
    --globalconfig) printf '%s\n' "$1" >> "$UPDATE_ARGS"; printf '\t%s\n' "$2" >> "$UPDATE_ARGS"; shift 2; continue ;;
  esac
  printf '%s\n' "$1" >> "$UPDATE_ARGS"
  shift
done
echo 'Downloading package' >&2
package="$prefix/lib/node_modules/$DIMCODE_NPM_PACKAGE"
retired="$prefix/lib/node_modules/.$DIMCODE_NPM_PACKAGE.retired"
rm -rf "$retired"
if [ -d "$package" ]; then mv "$package" "$retired"; fi
: > "$UPDATE_WAITING"
# The gate lives in the test's own home: a fresh directory made for this test
# alone, removed only when this test ends. The loop can end only after its own
# test has ended, so no other test's home can end it early.
home=${UPDATE_GATE%/*}
while [ ! -f "$UPDATE_GATE" ]; do
  [ -d "$home" ] || exit 1
  sleep 0.1
done
if [ "$UPDATE_FAIL" = 1 ]; then exit 143; fi
if [ -z "$UPDATE_VERSION" ]; then echo 'Installed package'; exit 0; fi
payload="$package/node_modules/${UPDATE_PLATFORM_PACKAGE:-dimcode-darwin-arm64}"
mkdir -p "$payload/bin"
printf '%s' "$UPDATE_COMMAND" > "$payload/bin/dimcode"
chmod 700 "$payload/bin/dimcode"
if [ -n "$UPDATE_RELEASE_MANIFEST" ]; then
  printf '%s\n' "$UPDATE_RELEASE_MANIFEST" > "$payload/release-manifest.json"
fi
printf '%s\n' "$UPDATE_PACKAGE_JSON" > "$package/package.json"
# npm links each command under the normalized manifest key, not under the key
# as written: bin-links/lib/link-bins.js normalizes the manifest first, and
# npm-normalize-package-bin/lib/index.js:normalizeObject keeps the basename of
# the key with '\' and ':' read as '/'.
mkdir -p "$prefix/bin"
printf '%s\n' "$UPDATE_BINS" | while IFS= read -r line; do
  [ -n "$line" ] || continue
  key=${line%%=*}
  file=${line#*=}
  name=$(printf '%s' "$key" | tr '\\:' '//' | sed 's|.*/||')
  [ -n "$name" ] || continue
  mkdir -p "$(dirname "$package/$file")"
  printf '%s' "$UPDATE_COMMAND" > "$package/$file"
  chmod 700 "$package/$file"
  ln -sfn "../lib/node_modules/$DIMCODE_NPM_PACKAGE/$file" "$prefix/bin/$name"
done
if [ -n "$UPDATE_NATIVE" ]; then
  mkdir -p "$package/bin"
  if ! cp -c "$UPDATE_NATIVE" "$package/bin/dimcode" 2>/dev/null \
     && ! ln "$UPDATE_NATIVE" "$package/bin/dimcode" 2>/dev/null; then
    cp "$UPDATE_NATIVE" "$package/bin/dimcode"
    chmod 700 "$package/bin/dimcode"
  fi
fi
rm -rf "$retired"
echo 'Installed package'
"#;

#[test]
fn an_interrupted_staged_update_keeps_the_installed_command() {
    for dies in [true, false] {
        let case = if dies {
            "the manager exits at its gate"
        } else {
            "SIGTERM while the manager waits"
        };
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        installed.mock_npm();
        let mut command = installed.update(
            &next_version(),
            &[(launcher_name(), "bin/dimcode.mjs")],
            &[
                ("UPDATE_COMMAND", REPORTS_VERSION),
                ("UPDATE_FAIL", if dies { "1" } else { "0" }),
            ],
        );
        let child = OwnedChild::spawn(
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        );
        installed.until_waiting();
        assert_eq!(
            installed.try_version(launcher_name()).as_deref(),
            Ok(CURRENT),
            "{case}: the installed command must run while the manager retires and rewrites its package"
        );
        if !dies {
            assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
        }
        installed.release();
        let output = child.wait();
        let stderr = String::from_utf8_lossy_owned(output.stderr);
        assert!(!output.status.success(), "{case}: {stderr}");
        if !dies {
            assert!(stderr.contains("Update interrupted"), "{case}: {stderr}");
        }
        assert!(
            !stderr.contains("Updated "),
            "{case}: an interrupted update must not report success: {stderr}"
        );
        assert_eq!(
            installed.installed(),
            CURRENT,
            "{case}: the installed command must still report the old version"
        );
        assert!(
            !installed.staging().exists(),
            "{case}: an interrupted update must clear its staging directory"
        );
        fs::create_dir_all(installed.staging().join("staging-1/lib/node_modules")).unwrap();
        installed.release();
        let output = installed
            .update(
                &next_version(),
                &[(launcher_name(), "bin/dimcode.mjs")],
                &[("UPDATE_COMMAND", REPORTS_VERSION), ("UPDATE_FAIL", "1")],
            )
            .output()
            .unwrap();
        assert!(!output.status.success(), "{case}: {output:?}");
        assert!(
            !installed.staging().exists(),
            "{case}: the next update must clear what an earlier one left"
        );
    }
}

#[test]
fn an_update_that_installs_nothing_keeps_the_installed_command() {
    for (case, version) in [
        ("it exits without writing", String::new()),
        ("it writes the installed version", CURRENT.to_owned()),
    ] {
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        installed.mock_npm();
        installed.release();
        let output = installed
            .update(
                &version,
                &[(launcher_name(), "bin/dimcode.mjs")],
                &[("UPDATE_COMMAND", REPORTS_VERSION)],
            )
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy_owned(output.stderr);
        assert!(!output.status.success(), "{case}: {stderr}");
        assert!(!stderr.contains("Updated "), "{case}: {stderr}");
        assert!(
            !stderr.contains("Installed package"),
            "{case}: the manager's output stays captured: {stderr}"
        );
        assert_eq!(
            installed.installed(),
            CURRENT,
            "{case}: the installed command must be unchanged"
        );
        assert!(
            !installed.staging().exists(),
            "{case}: a failed update must clear its staging directory"
        );
    }
}

#[test]
fn a_staged_update_switches_the_package_its_commands_and_the_global_config() {
    let (command, added, expected) = match channel() {
        "alpha" => ("dima", "added", "dimcode-alpha@alpha"),
        "beta" => ("dimcode", "dim", "dimcode@beta"),
        "latest" => ("dimcode", "dim", "dimcode@latest"),
        other => panic!("unexpected npm channel: {other}"),
    };
    let installed = Installed::new(CURRENT, &[command, "retired"]);
    installed.declare(&[(command, "bin/dimcode.mjs"), ("retired", "bin/dimcode.mjs")]);
    installed.mock_npm();
    installed.release();
    let version = next_version();
    let output = installed
        .update(
            &version,
            &[(command, "bin/dimcode.mjs"), (added, "bin/dimcode.mjs")],
            &[("UPDATE_COMMAND", REPORTS_VERSION)],
        )
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy_owned(output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains(&format!("Updated {}", npm_package())),
        "{stderr}"
    );
    assert_eq!(installed.installed(), version);
    assert_eq!(
        installed.version(added),
        version,
        "a command the new version installs must run"
    );
    assert!(
        !installed.prefix.join("bin/retired").exists(),
        "a command only the old version installed must be gone"
    );
    assert!(
        !installed.staging().exists(),
        "a finished update must leave no staging directory"
    );
    let args = installed.recorded();
    let value = |flag: &str| {
        args.iter()
            .position(|arg| arg == flag)
            .map(|index| args[index + 1].trim_start().to_owned())
    };
    assert!(
        value("--globalconfig")
            .is_some_and(|found| Path::new(&found) == installed.prefix.join("etc/npmrc")),
        "the staged install must read the live global npm configuration: {args:?}"
    );
    let prefix = value("--prefix").unwrap();
    assert!(
        prefix.starts_with(&format!("{}/.dimcode-staging/", installed.prefix.display())),
        "the manager must install into staging, not the live prefix: {args:?}"
    );
    assert_eq!(args.last().map(String::as_str), Some(expected), "{args:?}");
}

#[test]
fn a_staged_update_whose_new_command_fails_puts_the_previous_version_back() {
    let installed = Installed::new(CURRENT, &[launcher_name()]);
    installed.mock_npm();
    installed.release();
    let output = installed
        .update(
            &next_version(),
            &[(launcher_name(), "bin/dimcode.mjs")],
            &[("UPDATE_COMMAND", BREAKS)],
        )
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy_owned(output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(!stderr.contains("Updated "), "{stderr}");
    assert_eq!(
        installed.installed(),
        CURRENT,
        "an update whose new command does not run must put the previous version back"
    );
    assert!(!installed.staging().exists(), "{stderr}");
}

#[test]
fn a_command_the_manager_renames_takes_the_name_of_its_link() {
    let installed = Installed::new(CURRENT, &[launcher_name()]);
    installed.mock_npm();
    installed.release();
    let version = next_version();
    let output = installed
        .update(
            &version,
            &[
                (launcher_name(), "bin/dimcode.mjs"),
                ("../bin2/escape", "bin/dimcode.mjs"),
            ],
            &[("UPDATE_COMMAND", REPORTS_VERSION)],
        )
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy_owned(output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(
        installed.version("escape"),
        version,
        "the command the manager linked is the one that must run: {stderr}"
    );
    assert!(
        !installed.prefix.join("bin2").exists(),
        "every command must stay directly inside the bin directory: {stderr}"
    );
}

#[test]
fn a_command_another_package_owns_is_never_taken() {
    let installed = Installed::new(CURRENT, &[launcher_name()]);
    installed.mock_npm();
    installed.release();
    let other = installed.prefix.join("lib/node_modules/other-cli");
    fs::create_dir_all(other.join("bin")).unwrap();
    let launcher = other.join("bin/other.mjs");
    fs::write(&launcher, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
    let shared = installed.prefix.join("bin/shared-cli");
    std::os::unix::fs::symlink("../lib/node_modules/other-cli/bin/other.mjs", &shared).unwrap();
    let output = installed
        .update(
            &next_version(),
            &[
                (launcher_name(), "bin/dimcode.mjs"),
                ("shared-cli", "bin/dimcode.mjs"),
            ],
            &[("UPDATE_COMMAND", REPORTS_VERSION)],
        )
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy_owned(output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("shared-cli") && stderr.contains("other-cli"),
        "the failure must name the command and its owner: {stderr}"
    );
    assert!(!stderr.contains("Updated "), "{stderr}");
    assert_eq!(
        fs::read_link(&shared).unwrap(),
        Path::new("../lib/node_modules/other-cli/bin/other.mjs"),
        "a command another package owns must still point into it"
    );
    assert!(
        launcher.is_file(),
        "the other package's launcher must still be there"
    );
    assert_eq!(installed.installed(), CURRENT, "{stderr}");
    assert!(
        !installed.staging().exists(),
        "the refused update must leave no staging directory"
    );
}

#[test]
fn one_packages_staging_survives_the_others_update() {
    let installed = Installed::new(CURRENT, &[launcher_name()]);
    installed.mock_npm();
    installed.release();
    let other = if npm_package() == "dimcode" {
        "dimcode-alpha"
    } else {
        "dimcode"
    };
    let retired = installed
        .staging()
        .parent()
        .unwrap()
        .join(other)
        .join("staging-4242/retired");
    fs::create_dir_all(retired.join("bin")).unwrap();
    fs::write(
        retired.join("package.json"),
        format!("{{\"name\":\"{other}\",\"version\":\"0.1.0-alpha.1\"}}"),
    )
    .unwrap();
    let payload = retired.join("bin/dim");
    fs::write(&payload, "stable payload\n").unwrap();
    let before = fs::read(&payload).unwrap();
    let version = next_version();
    let output = installed
        .update(
            &version,
            &[(launcher_name(), "bin/dimcode.mjs")],
            &[("UPDATE_COMMAND", REPORTS_VERSION)],
        )
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy_owned(output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(installed.installed(), version, "{stderr}");
    assert_eq!(
        fs::read(&payload).ok().as_deref(),
        Some(&before[..]),
        "the other package's only copy must be byte-identical afterwards: {stderr}"
    );
    assert!(
        retired.is_dir(),
        "an update must not remove the other package's staging: {stderr}"
    );

    let updater = installed.updater.with_file_name("other-updater");
    install_updater(&updater);
    let mut command = Command::new(fs::canonicalize(updater).unwrap());
    command
        .args(["--home", installed.home.0.to_str().unwrap(), "update"])
        .env("DIMCODE_NPM_PACKAGE", other)
        .env("UPDATE_ARGS", installed.home.0.join("install-args"))
        .env("UPDATE_VERSION", &version)
        .env(
            "UPDATE_PACKAGE_JSON",
            format!("{{\"name\":\"{other}\",\"version\":\"9.9.9\"}}"),
        )
        .env("UPDATE_BINS", "dim=bin/dimcode.mjs")
        .env("UPDATE_GATE", installed.home.0.join("gate"))
        .env("UPDATE_WAITING", installed.home.0.join("waiting"))
        .env("UPDATE_COMMAND", REPORTS_VERSION);
    let output = command.output().unwrap();
    let stderr = String::from_utf8_lossy_owned(output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains(&format!("An earlier update left {other} at")),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("mv {}", retired.display())),
        "the refusal must name the one move that restores the package: {stderr}"
    );
    assert_eq!(
        fs::read(&payload).ok().as_deref(),
        Some(&before[..]),
        "the refusal must keep the only copy: {stderr}"
    );
}

#[test]
fn an_interruption_during_the_post_switch_check_puts_the_previous_version_back() {
    let installed = Installed::new(CURRENT, &[launcher_name()]);
    installed.mock_npm();
    installed.release();
    let checking = installed.home.0.join("checking");
    let mut command = installed.update(
        &next_version(),
        &[(launcher_name(), "bin/dimcode.mjs")],
        &[("UPDATE_COMMAND", SLOW_VERSION), ("UPDATE_SLOW", "1")],
    );
    command.env("UPDATE_CHECKING", &checking);
    let child = OwnedChild::spawn(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    );
    let deadline = Instant::now() + HANG_GUARD;
    while !checking.exists() {
        assert!(
            Instant::now() < deadline,
            "the switched-in command never reached its check"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) },
        0,
        "the flow must be able to interrupt the update while it checks"
    );
    let output = child.wait();
    let stderr = String::from_utf8_lossy_owned(output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("interrupted while checking"),
        "an interrupted check must say so: {stderr}"
    );
    assert!(
        !stderr.contains("Updated "),
        "an interrupted check must not report success: {stderr}"
    );
    assert_eq!(
        installed.installed(),
        CURRENT,
        "the previous version must be live again: {stderr}"
    );
    assert!(
        !installed.staging().exists(),
        "an interrupted check must clear its staging directory: {stderr}"
    );
}

#[test]
fn an_alias_the_package_never_declared_survives_an_update() {
    let installed = Installed::new(CURRENT, &[launcher_name()]);
    installed.mock_npm();
    installed.release();
    let alias = installed.prefix.join("bin/mydima");
    std::os::unix::fs::symlink(
        format!("../lib/node_modules/{}/bin/dimcode.mjs", npm_package()),
        &alias,
    )
    .unwrap();
    let version = next_version();
    let output = installed
        .update(
            &version,
            &[(launcher_name(), "bin/dimcode.mjs")],
            &[("UPDATE_COMMAND", REPORTS_VERSION)],
        )
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy_owned(output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        alias.is_symlink(),
        "an alias the package never declared is not the update's to remove: {stderr}"
    );
    assert_eq!(
        installed.version("mydima"),
        version,
        "the alias must run the new version: {stderr}"
    );
}

#[test]
fn a_declared_command_the_new_version_drops_is_retired() {
    let installed = Installed::new(CURRENT, &[launcher_name(), "dropped"]);
    installed.declare(&[
        (launcher_name(), "bin/dimcode.mjs"),
        ("dropped", "bin/dimcode.mjs"),
    ]);
    installed.mock_npm();
    installed.release();
    let output = installed
        .update(
            &next_version(),
            &[(launcher_name(), "bin/dimcode.mjs")],
            &[("UPDATE_COMMAND", REPORTS_VERSION)],
        )
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy_owned(output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        !installed.prefix.join("bin/dropped").exists(),
        "a command the previous version declared and the new one drops must be retired: {stderr}"
    );
}

#[test]
fn a_live_manifest_that_cannot_be_read_retires_nothing_and_the_update_goes_on() {
    let installed = Installed::new(CURRENT, &[launcher_name(), "dropped"]);
    installed.mock_npm();
    installed.release();
    let manifest = installed
        .prefix
        .join("lib/node_modules")
        .join(npm_package())
        .join("package.json");
    fs::write(&manifest, "{").unwrap();
    let version = next_version();
    let output = installed
        .update(
            &version,
            &[(launcher_name(), "bin/dimcode.mjs")],
            &[("UPDATE_COMMAND", REPORTS_VERSION)],
        )
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy_owned(output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains(&format!("Updated {}", npm_package())),
        "a live manifest the update cannot read must not fail it: {stderr}"
    );
    assert!(
        stderr.contains("no command was retired"),
        "the update must say what it left alone: {stderr}"
    );
    assert_eq!(
        installed.installed(),
        version,
        "the new version must be live and its command must run it: {stderr}"
    );
    assert!(
        fs::symlink_metadata(installed.prefix.join("bin/dropped")).is_ok(),
        "nothing may be retired when the previous commands are unknown: {stderr}"
    );
}

const CHECK_WITH_CHILD: &str = r#"#!/bin/sh
target=$0
while [ -L "$target" ]; do
  link=$(readlink "$target")
  case $link in
    /*) target=$link ;;
    *) target=$(dirname "$target")/$link ;;
  esac
done
directory=$(cd "$(dirname "$target")" && pwd) || exit 1
while [ ! -f "$directory/package.json" ] && [ "$directory" != / ]; do directory=$(dirname "$directory"); done
if [ -n "$UPDATE_SLOW" ]; then
  printf 'checking %s\n' "$directory" >> "$UPDATE_CHECKING"
  # The loop ends only at this test's own `Home` drop; see the gate loop in MOCK_NPM.
  sh -c 'echo $$ > "$UPDATE_CHECK_CHILD"; sleep 1; echo survived > "$UPDATE_CHECK_MARKER"; home=${UPDATE_CHECK_MARKER%/*}; while [ -d "$home" ]; do sleep 0.2; done' &
  wait
fi
sed -n 's/.*"version":"\([^"]*\)".*/\1/p' "$directory/package.json"
"#;

#[test]
fn an_interrupted_check_ends_every_process_it_started() {
    let installed = Installed::new(CURRENT, &[launcher_name()]);
    installed.mock_npm();
    installed.release();
    let checking = installed.home.0.join("checking");
    let started = installed.home.0.join("check-child");
    let marker = installed.home.0.join("check-marker");
    let mut command = installed.update(
        &next_version(),
        &[(launcher_name(), "bin/dimcode.mjs")],
        &[("UPDATE_COMMAND", CHECK_WITH_CHILD), ("UPDATE_SLOW", "1")],
    );
    command
        .env("UPDATE_CHECKING", &checking)
        .env("UPDATE_CHECK_CHILD", &started)
        .env("UPDATE_CHECK_MARKER", &marker);
    let child = OwnedChild::spawn(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    );
    let started = recorded_pid(
        &started,
        "the pid the checked command's child records",
        HANG_GUARD,
    );
    assert_eq!(
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) },
        0,
        "the flow must be able to interrupt the update while it checks"
    );
    let output = child.wait();
    let stderr = String::from_utf8_lossy_owned(output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(!stderr.contains("Updated "), "{stderr}");
    assert_eq!(
        unsafe { libc::kill(started, 0) },
        -1,
        "the process the check started, {started}, must be gone before the update exits: {stderr}"
    );
    assert_eq!(
        installed.installed(),
        CURRENT,
        "the previous version must be live again: {stderr}"
    );
    thread::sleep(Duration::from_millis(2000));
    assert!(
        !marker.exists(),
        "nothing the check started may write after the update exited: {stderr}"
    );
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn release_manifest(platform: &str, version: &str, format: u32) -> String {
    json!({
        "schemaVersion": 1, "platform": platform, "version": version, "storeFormats": [format]
    })
    .to_string()
}

#[cfg(all(
    debug_assertions,
    feature = "dev-tests",
    any(target_os = "macos", target_os = "linux")
))]
fn target_platform() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("darwin-arm64"),
        ("macos", "x86_64") => Some("darwin-x64"),
        ("linux", "aarch64") => Some("linux-arm64"),
        ("linux", "x86_64") => Some("linux-x64"),
        _ => None,
    }
}

#[cfg(all(
    debug_assertions,
    feature = "dev-tests",
    any(target_os = "macos", target_os = "linux")
))]
mod recovery {
    use super::*;

    fn assert_newer_store_recovery(declared: Option<u32>, retry: bool, second_failure: bool) {
        let Some(platform) = target_platform() else {
            return;
        };
        let version = next_version();
        let future = dim_app_server::storage::STORE_FORMAT + 1;
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        installed.mock_npm();
        installed.release();
        let home = Home::new();
        let database = home.0.join("rust/dimcode.sqlite");
        rusqlite::Connection::open(&database)
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = {future}));
                 INSERT INTO agent_store_format VALUES ({future});"
            ))
            .unwrap();
        let original = fs::read(&database).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let registry = format!("http://{}", listener.local_addr().unwrap());
        let reply = json!({ (channel()): version }).to_string();
        let registry = if retry {
            drop(listener);
            registry
        } else {
            thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
                let mut request = String::new();
                BufReader::new(&stream).read_line(&mut request).unwrap();
                assert!(
                    request.starts_with(&format!("GET /-/package/{}/dist-tags ", npm_package()))
                );
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
            });
            registry
        };
        let cwd = home.0.join("workspace with spaces");
        fs::create_dir(&cwd).unwrap();
        let launcher = r#"#!/bin/sh
    if [ "$1" = "--version" ]; then printf 'dimcode %s\n' "$UPDATE_VERSION"; exit 0; fi
    printf '%s\n' "$DIMCODE_STARTUP_RETRY" "$PWD" "$@" > "$RECOVERY_RESTART"
    if [ "$RECOVERY_SECOND_FAILURE" = 1 ]; then exec "$RECOVERY_UPDATER" "$@"; fi
    printf 'Replacement launcher started\n'
    "#;
        let marker = home.0.join("restart");
        let mut command = Command::new(&installed.updater);
        command
            .current_dir(&cwd)
            .arg("--home")
            .arg(&home.0)
            .args(["tui", "-p", "original message"])
            .env_remove("DIMCODE_DISABLE_AUTOUPDATE")
            .env_remove("DIMCODE_AUTOUPDATE")
            .env_remove("DIMCODE_UPDATE_CHECK")
            .env_remove("DIMCODE_STARTUP_RETRY")
            .env("DIM_TEST_RELEASE_BUILD", "1")
            .env("DIM_TEST_UPDATE_TIMEOUT_MS", "60000")
            .env("DIM_TEST_DAEMON_START_TIMEOUT_MS", "60000")
            .env("DIM_TEST_APP_SERVER_STARTUP_TIMEOUT_MS", "60000")
            .env("DIMCODE_NPM_PACKAGE", npm_package())
            .env("DIMCODE_NPM_REGISTRY", registry)
            .env("NO_PROXY", "127.0.0.1")
            .env("RECOVERY_RESTART", &marker)
            .env(
                "RECOVERY_SECOND_FAILURE",
                if second_failure { "1" } else { "0" },
            )
            .env("RECOVERY_UPDATER", &installed.updater)
            .env("UPDATE_NATIVE", "")
            .env("UPDATE_PLATFORM_PACKAGE", format!("dimcode-{platform}"))
            .env("UPDATE_VERSION", &version)
            .env("UPDATE_ARGS", installed.home.0.join("install-args"))
            .env("UPDATE_GATE", installed.home.0.join("gate"))
            .env("UPDATE_WAITING", installed.home.0.join("waiting"))
            .env(
                "UPDATE_PACKAGE_JSON",
                package_json(&version, &[(launcher_name(), "bin/dimcode.mjs")]),
            )
            .env(
                "UPDATE_BINS",
                format!("{}=bin/dimcode.mjs", launcher_name()),
            )
            .env("UPDATE_COMMAND", launcher)
            .env(
                "UPDATE_RELEASE_MANIFEST",
                declared.map_or_else(String::new, |declared| {
                    json!({
                        "schemaVersion": 1, "platform": platform, "version": version,
                        "storeFormats": [declared]
                    })
                    .to_string()
                }),
            );
        if retry {
            command.env("DIMCODE_STARTUP_RETRY", "1");
        }
        if second_failure {
            command.env("UPDATE_NATIVE", &installed.updater);
        }
        let mut terminal = Terminal::launch_tui(command);
        let shown = format!("Store format: v{future}");
        let status = terminal.wait();
        let output = strip_ansi(&terminal.transcript);
        assert!(
            output.contains(&shown),
            "the flow exited with {status:?} before it showed {shown:?}: {output}"
        );
        assert!(!output.contains("store-newer"), "{output}");
        assert_eq!(fs::read(&database).unwrap(), original);
        assert!(!installed.staging().exists());
        let switched = declared == Some(future) && !retry;
        assert_eq!(status.success(), switched && !second_failure, "{output}");
        if switched {
            assert_eq!(
                installed.recorded().last().unwrap(),
                &format!("{}@{}", npm_package(), channel())
            );
            assert_eq!(
                output
                    .matches(&format!("Checking {}", npm_package()))
                    .count(),
                1,
                "{output}"
            );
            if !second_failure {
                assert!(output.contains("Replacement launcher started"), "{output}");
            }
            assert_eq!(
                fs::read_to_string(marker).unwrap(),
                format!(
                    "1\n{}\n--home\n{}\ntui\n-p\noriginal message\n",
                    fs::canonicalize(cwd).unwrap().display(),
                    home.0.display()
                )
            );
        } else {
            assert_eq!(installed.installed(), CURRENT);
            assert!(!marker.exists());
            if retry {
                assert!(
                    !output.contains(&format!("Checking {}", npm_package())),
                    "{output}"
                );
            } else if declared.is_some() {
                assert!(
                    output.contains(&format!(
                        "{version} does not support native store v{future}"
                    )),
                    "{output}"
                );
            } else {
                assert!(
                    output.contains(&format!(
                        "{version} does not declare support for native store v{future}"
                    )),
                    "{output}"
                );
            }
        }
    }

    #[test]
    fn a_newer_store_recovers_with_a_compatible_staged_release() {
        assert_newer_store_recovery(
            Some(dim_app_server::storage::STORE_FORMAT + 1),
            false,
            false,
        );
    }

    #[test]
    fn a_newer_store_refuses_a_staged_release_for_an_older_store_format() {
        assert_newer_store_recovery(Some(dim_app_server::storage::STORE_FORMAT), false, false);
    }

    #[test]
    fn a_newer_store_refuses_a_staged_release_without_declared_store_formats() {
        assert_newer_store_recovery(None, false, false);
    }

    #[test]
    fn a_newer_store_does_not_retry_recovery_when_already_restarted() {
        assert_newer_store_recovery(Some(dim_app_server::storage::STORE_FORMAT + 1), true, false);
    }

    #[test]
    fn a_newer_store_stops_if_replacement_launcher_fails_again() {
        assert_newer_store_recovery(Some(dim_app_server::storage::STORE_FORMAT + 1), false, true);
    }

    #[test]
    fn a_store_this_build_cannot_read_never_recovers() {
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        installed.mock_npm();
        installed.release();
        let home = Home::new();
        let database = home.0.join("rust/dimcode.sqlite");
        rusqlite::Connection::open(&database)
            .unwrap()
            .execute_batch(
                "CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = 14));
                 INSERT INTO agent_store_format VALUES (14);",
            )
            .unwrap();
        let original = fs::read(&database).unwrap();
        let mut command = Command::new(&installed.updater);
        command
            .arg("--home")
            .arg(&home.0)
            .args(["tui", "-p", "original message"])
            .env_remove("DIMCODE_DISABLE_AUTOUPDATE")
            .env_remove("DIMCODE_AUTOUPDATE")
            .env_remove("DIMCODE_UPDATE_CHECK")
            .env_remove("DIMCODE_STARTUP_RETRY")
            .env("DIM_TEST_RELEASE_BUILD", "1")
            .env("DIM_TEST_UPDATE_TIMEOUT_MS", "60000")
            .env("DIM_TEST_DAEMON_START_TIMEOUT_MS", "60000")
            .env("DIM_TEST_APP_SERVER_STARTUP_TIMEOUT_MS", "60000")
            .env("DIMCODE_NPM_PACKAGE", npm_package())
            .env("DIMCODE_NPM_REGISTRY", "http://127.0.0.1:1")
            .env("UPDATE_ARGS", installed.home.0.join("install-args"))
            .env("UPDATE_GATE", installed.home.0.join("gate"))
            .env("UPDATE_WAITING", installed.home.0.join("waiting"));
        let mut terminal = Terminal::launch_tui(command);
        let status = terminal.wait();
        let output = strip_ansi(&terminal.transcript);
        assert!(
            !status.success(),
            "unexpected success ({status:?}): {output}"
        );
        assert!(
            output.contains("Store format: v14 (no longer read by this daemon)"),
            "the flow exited with {status:?} before it showed the v14 store format notice: {output}"
        );
        assert!(
            output.contains("This daemon cannot read the store. Existing data was preserved."),
            "{output}"
        );
        assert!(
            !output.contains(&format!("Checking {}", npm_package())),
            "a store this build cannot read must not start a recovery: {output}"
        );
        assert!(!output.contains("store-newer"), "{output}");
        assert_eq!(installed.installed(), CURRENT);
        assert_eq!(fs::read(&database).unwrap(), original);
        assert!(!installed.staging().exists());
    }

    #[test]
    fn a_recovery_never_installs_the_skipped_release() {
        let Some(platform) = target_platform() else {
            return;
        };
        let skipped = next_version();
        let looked_up = bump(&skipped);
        let format = dim_app_server::storage::STORE_FORMAT;
        let future = format + 1;
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        installed.mock_npm();
        installed.release();
        let home = Home::new();
        fs::write(
            home.0.join("upgrade-skip.json"),
            json!({ "version": skipped }).to_string(),
        )
        .unwrap();
        let database = home.0.join("rust/dimcode.sqlite");
        rusqlite::Connection::open(&database)
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = {future}));
                 INSERT INTO agent_store_format VALUES ({future});"
            ))
            .unwrap();
        let original = fs::read(&database).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let registry = format!("http://{}", listener.local_addr().unwrap());
        let reply = json!({ (channel()): looked_up }).to_string();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
            let mut request = String::new();
            BufReader::new(&stream).read_line(&mut request).unwrap();
            assert!(request.starts_with(&format!("GET /-/package/{}/dist-tags ", npm_package())));
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        });
        let launcher = r#"#!/bin/sh
    if [ "$1" = "--version" ]; then printf 'dimcode %s\n' "$UPDATE_VERSION"; exit 0; fi
    printf '%s\n' "$@" > "$RECOVERY_RESTART"
    printf 'Replacement launcher started\n'
    "#;
        let marker = home.0.join("restart");
        let mut command = Command::new(&installed.updater);
        command
            .arg("--home")
            .arg(&home.0)
            .args(["tui", "-p", "original message"])
            .env_remove("DIMCODE_DISABLE_AUTOUPDATE")
            .env_remove("DIMCODE_AUTOUPDATE")
            .env_remove("DIMCODE_UPDATE_CHECK")
            .env_remove("DIMCODE_STARTUP_RETRY")
            .env("DIM_TEST_RELEASE_BUILD", "1")
            .env("DIM_TEST_UPDATE_TIMEOUT_MS", "60000")
            .env("DIM_TEST_DAEMON_START_TIMEOUT_MS", "60000")
            .env("DIM_TEST_APP_SERVER_STARTUP_TIMEOUT_MS", "60000")
            .env("DIMCODE_NPM_PACKAGE", npm_package())
            .env("DIMCODE_NPM_REGISTRY", registry)
            .env("NO_PROXY", "127.0.0.1")
            .env("RECOVERY_RESTART", &marker)
            .env("UPDATE_NATIVE", "")
            .env("UPDATE_PLATFORM_PACKAGE", format!("dimcode-{platform}"))
            .env("UPDATE_VERSION", &skipped)
            .env("UPDATE_ARGS", installed.home.0.join("install-args"))
            .env("UPDATE_GATE", installed.home.0.join("gate"))
            .env("UPDATE_WAITING", installed.home.0.join("waiting"))
            .env(
                "UPDATE_PACKAGE_JSON",
                package_json(&skipped, &[(launcher_name(), "bin/dimcode.mjs")]),
            )
            .env(
                "UPDATE_BINS",
                format!("{}=bin/dimcode.mjs", launcher_name()),
            )
            .env("UPDATE_COMMAND", launcher)
            .env(
                "UPDATE_RELEASE_MANIFEST",
                json!({
                    "schemaVersion": 1, "platform": platform, "version": skipped,
                    "storeFormats": [future]
                })
                .to_string(),
            );
        let mut terminal = Terminal::launch_tui(command);
        let shown = format!("Store format: v{future}");
        let status = terminal.wait();
        let output = strip_ansi(&terminal.transcript);
        assert!(
            output.contains(&shown),
            "the flow exited with {status:?} before it showed {shown:?}: {output}"
        );
        assert!(
            !status.success(),
            "unexpected success ({status:?}): {output}"
        );
        assert!(
            output.contains(&format!("{skipped} is marked as skipped")),
            "the recovery must report the skip: {output}"
        );
        assert_eq!(
            installed.installed(),
            CURRENT,
            "the skipped release must never be installed: {output}"
        );
        assert!(!marker.exists(), "nothing may restart: {output}");
        assert_eq!(fs::read(&database).unwrap(), original);
        assert!(
            !installed.staging().exists(),
            "a refused recovery must clear its staging directory: {output}"
        );
    }

    struct NewerStoreRecoveryCase<'a> {
        version: &'a str,
        platform: &'a str,
        registry: &'a str,
        installed: &'a Installed,
        home: &'a Home,
        gate: &'a Path,
        waiting: &'a Path,
        restart_marker: &'a Path,
    }

    fn setup_newer_store_recovery_case(case: NewerStoreRecoveryCase<'_>) -> Command {
        let future = dim_app_server::storage::STORE_FORMAT + 1;
        let database = case.home.0.join("rust/dimcode.sqlite");
        rusqlite::Connection::open(&database)
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = {future}));
                 INSERT INTO agent_store_format VALUES ({future});"
            ))
            .unwrap();
        let launcher = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then printf 'dimcode {}\\n'; exit 0; fi\n\
             printf '%s\\n' \"$@\" > \"$RECOVERY_RESTART\"\n\
             printf 'Replacement launcher started\\n'\n",
            case.version
        );
        let mut command = Command::new(&case.installed.updater);
        command
            .arg("--home")
            .arg(&case.home.0)
            .args(["tui", "-p", "original message"])
            .env_remove("DIMCODE_DISABLE_AUTOUPDATE")
            .env_remove("DIMCODE_AUTOUPDATE")
            .env_remove("DIMCODE_UPDATE_CHECK")
            .env_remove("DIMCODE_STARTUP_RETRY")
            .env("DIM_TEST_RELEASE_BUILD", "1")
            .env("DIM_TEST_UPDATE_TIMEOUT_MS", "60000")
            .env("DIM_TEST_DAEMON_START_TIMEOUT_MS", "60000")
            .env("DIM_TEST_APP_SERVER_STARTUP_TIMEOUT_MS", "60000")
            .env("DIMCODE_NPM_PACKAGE", npm_package())
            .env("DIMCODE_NPM_REGISTRY", case.registry)
            .env("NO_PROXY", "127.0.0.1")
            .env("RECOVERY_RESTART", case.restart_marker)
            .env("UPDATE_NATIVE", "")
            .env(
                "UPDATE_PLATFORM_PACKAGE",
                format!("dimcode-{}", case.platform),
            )
            .env("UPDATE_VERSION", case.version)
            .env("UPDATE_ARGS", case.installed.home.0.join("install-args"))
            .env("UPDATE_GATE", case.gate)
            .env("UPDATE_WAITING", case.waiting)
            .env(
                "UPDATE_PACKAGE_JSON",
                package_json(case.version, &[(launcher_name(), "bin/dimcode.mjs")]),
            )
            .env(
                "UPDATE_BINS",
                format!("{}=bin/dimcode.mjs", launcher_name()),
            )
            .env("UPDATE_COMMAND", launcher)
            .env(
                "UPDATE_RELEASE_MANIFEST",
                json!({
                    "schemaVersion": 1, "platform": case.platform, "version": case.version,
                    "storeFormats": [future]
                })
                .to_string(),
            );
        command
    }

    fn staging_entry(staging: &Path) -> PathBuf {
        let entries: Vec<PathBuf> = fs::read_dir(staging)
            .unwrap()
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("staging-"))
            })
            .collect();
        assert_eq!(entries.len(), 1, "expected one staging tree in {entries:?}");
        entries.into_iter().next().unwrap()
    }

    #[test]
    fn startup_recovery_and_update_serialize_on_the_staging_lock() {
        let Some(platform) = target_platform() else {
            return;
        };
        let version = next_version();
        let launcher = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then printf 'dimcode {version}\\n'; exit 0; fi\n"
        );

        {
            let installed = Installed::new(CURRENT, &[launcher_name()]);
            installed.mock_npm();
            let home = Home::new();
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let registry = format!("http://{}", listener.local_addr().unwrap());
            let reply = json!({ (channel()): version }).to_string();
            thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
                    let mut request = String::new();
                    BufReader::new(&stream).read_line(&mut request).unwrap();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                }
            });

            let gate_recovery = installed.home.0.join("gate-recovery");
            let waiting_recovery = installed.home.0.join("waiting-recovery");
            let gate_update = installed.home.0.join("gate-update");
            let waiting_update = installed.home.0.join("waiting-update");
            fs::write(&gate_update, "go").unwrap();
            let marker = home.0.join("restart");
            let command = setup_newer_store_recovery_case(NewerStoreRecoveryCase {
                version: &version,
                platform,
                registry: &registry,
                installed: &installed,
                home: &home,
                gate: &gate_recovery,
                waiting: &waiting_recovery,
                restart_marker: &marker,
            });
            let mut terminal = Terminal::launch_tui(command);
            let deadline = Instant::now() + HANG_GUARD;
            while !waiting_recovery.exists() {
                assert!(
                    Instant::now() < deadline,
                    "startup recovery never reached its staging gate"
                );
                thread::sleep(Duration::from_millis(10));
            }
            let active_staging = staging_entry(&installed.staging());

            let update_output = installed
                .update(
                    &version,
                    &[(launcher_name(), "bin/dimcode.mjs")],
                    &[
                        (
                            "UPDATE_PLATFORM_PACKAGE",
                            format!("dimcode-{platform}").as_str(),
                        ),
                        ("UPDATE_COMMAND", launcher.as_str()),
                        ("UPDATE_GATE", gate_update.to_str().unwrap()),
                        ("UPDATE_WAITING", waiting_update.to_str().unwrap()),
                    ],
                )
                .output()
                .unwrap();
            let update_stderr = String::from_utf8_lossy(&update_output.stderr);
            assert!(!update_output.status.success(), "{update_stderr}");
            assert!(
                update_stderr.contains("DimCode is currently running"),
                "concurrent update must block on the staging lock: {update_stderr}"
            );
            assert!(
                !waiting_update.exists(),
                "concurrent update must not enter prepare while recovery holds the staging lock"
            );
            assert!(
                active_staging.is_dir(),
                "concurrent update must not clear recovery's in-flight staging directory"
            );

            fs::write(&gate_recovery, "go").unwrap();
            let status = terminal.wait();
            let output = strip_ansi(&terminal.transcript);
            assert!(status.success(), "{output}");
            assert!(marker.exists(), "{output}");
            assert_eq!(installed.installed(), version);
            assert!(!installed.staging().exists());
        }

        {
            let installed = Installed::new(CURRENT, &[launcher_name()]);
            installed.mock_npm();
            let home = Home::new();
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let registry = format!("http://{}", listener.local_addr().unwrap());
            let reply = json!({ (channel()): version }).to_string();
            thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
                    let mut request = String::new();
                    BufReader::new(&stream).read_line(&mut request).unwrap();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                }
            });

            let gate_update = installed.home.0.join("gate-update");
            let waiting_update = installed.home.0.join("waiting-update");
            let gate_recovery = installed.home.0.join("gate-recovery");
            let waiting_recovery = installed.home.0.join("waiting-recovery");
            fs::write(&gate_recovery, "go").unwrap();
            let mut update_command = installed.update(
                &version,
                &[(launcher_name(), "bin/dimcode.mjs")],
                &[
                    (
                        "UPDATE_PLATFORM_PACKAGE",
                        format!("dimcode-{platform}").as_str(),
                    ),
                    ("UPDATE_COMMAND", launcher.as_str()),
                    ("UPDATE_GATE", gate_update.to_str().unwrap()),
                    ("UPDATE_WAITING", waiting_update.to_str().unwrap()),
                ],
            );
            let update_child = OwnedChild::spawn(
                update_command
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped()),
            );
            let deadline = Instant::now() + HANG_GUARD;
            while !waiting_update.exists() {
                assert!(
                    Instant::now() < deadline,
                    "update never reached its staging gate"
                );
                thread::sleep(Duration::from_millis(10));
            }
            let active_staging = staging_entry(&installed.staging());

            let marker = home.0.join("restart");
            let recovery_command = setup_newer_store_recovery_case(NewerStoreRecoveryCase {
                version: &version,
                platform,
                registry: &registry,
                installed: &installed,
                home: &home,
                gate: &gate_recovery,
                waiting: &waiting_recovery,
                restart_marker: &marker,
            });
            let mut terminal = Terminal::launch_tui(recovery_command);
            let status = terminal.wait();
            let output = strip_ansi(&terminal.transcript);
            assert!(!status.success(), "{output}");
            assert!(
                output.contains("DimCode is currently running"),
                "concurrent recovery must block on the staging lock: {output}"
            );
            assert!(
                !waiting_recovery.exists(),
                "concurrent recovery must not enter prepare while update holds the staging lock"
            );
            assert!(
                active_staging.is_dir(),
                "concurrent recovery must not clear update's in-flight staging directory"
            );
            assert!(!marker.exists());

            fs::write(&gate_update, "go").unwrap();
            let update_output = update_child.wait();
            assert!(
                update_output.status.success(),
                "{}",
                String::from_utf8_lossy(&update_output.stderr)
            );
            assert_eq!(installed.installed(), version);
            assert!(!installed.staging().exists());
        }
    }
}

#[cfg(all(
    debug_assertions,
    feature = "dev-tests",
    any(target_os = "macos", target_os = "linux")
))]
mod tui_update {
    use super::*;

    fn assert_tui_update_case(case: &'static str) {
        let Some(platform) = target_platform() else {
            return;
        };
        let version = next_version();
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        installed.mock_npm();
        installed.release();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let registry = format!("http://{}", listener.local_addr().unwrap());
        let reply = json!({ (channel()): version }).to_string();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = String::new();
                BufReader::new(&stream).read_line(&mut request).unwrap();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        let home = Home::new();
        let socket = home.0.join("rust/daemon.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
        let (asked, shutdown_asked) = std::sync::mpsc::channel();
        let daemon = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
            let mut wire = Wire::new(stream);
            let shutdown = ["daemon.shutdown.completed", "daemon.shutdown.ifIdle"];
            wire.hello(if case == "old" {
                &shutdown[..1]
            } else {
                &shutdown
            });
            let attach = wire.read("session.attach");
            wire.reply(&attach, attach_record(&attach));
            wire.notice(
                "session.state",
                json!({"sessionId":"session","branchId":"main","running":false,"stopping":false}),
            );
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":8,"nextAfter":8,"done":true}),
            );
            wire.no_context();
            let providers = loop {
                let request = wire.read_any();
                if request["method"] == "account.providers" {
                    break request;
                }
                assert_eq!(request["method"], "session.context.usage", "{request}");
                wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                    "code":-32601,"message":"Unknown method: session.context.usage",
                    "data":{"appError":"unknown_method"}}}));
            };
            wire.reply(&providers, json!([]));
            while let Some(request) = wire.trailing_request() {
                let request: Value = serde_json::from_str(&request).unwrap();
                assert_ne!(request["method"], "daemon.shutdown", "{request}");
                wire.reply(&request, json!({}));
            }
            if case == "old" {
                return;
            }
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
            let mut wire = Wire::new(stream);
            wire.hello(&shutdown);
            while let Some(shutdown) = wire.trailing_request() {
                let shutdown: Value = serde_json::from_str(&shutdown).unwrap();
                assert_eq!(shutdown["method"], "daemon.shutdown");
                assert_eq!(shutdown["params"], json!({"ifIdle": true}));
                match case {
                    "idle" => {
                        wire.reply(&shutdown, json!({}));
                        return;
                    }
                    "cancelled" => {
                        asked.send(()).unwrap();
                        continue;
                    }
                    _ => {}
                }
                wire.send(json!({"jsonrpc":"2.0","id":shutdown["id"],"error":{
                    "code":-32000,"message":"The App Server is in use",
                    "data":{"appError":"daemon_busy","connections":1,"attachedSessions":1,"running":0}}}));
            }
        });
        let launcher = format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then printf 'dimcode {version}\n'; exit 0; fi
printf '%s\n' "$@" > "$UPDATE_RESTART"
printf 'Updated launcher started\n'
"#
        );
        let marker = home.0.join("restart");
        let shot = home.0.join("shot.png");
        fs::write(&shot, noise_png(4, 4)).unwrap();
        let mut command = Command::new(&installed.updater);
        command
            .args([
                "--home",
                home.0.to_str().unwrap(),
                "tui",
                "--resume",
                "session",
            ])
            .env_remove("DIMCODE_DISABLE_AUTOUPDATE")
            .env_remove("DIMCODE_AUTOUPDATE")
            .env_remove("DIMCODE_UPDATE_CHECK")
            .env("DIM_TEST_RELEASE_BUILD", "1")
            .env("DIM_TEST_UPDATE_TIMEOUT_MS", "60000")
            .env("DIMCODE_NPM_PACKAGE", npm_package())
            .env("DIMCODE_NPM_REGISTRY", &registry)
            .env("NO_PROXY", "127.0.0.1")
            .env("UPDATE_RESTART", &marker)
            .env("UPDATE_PLATFORM_PACKAGE", format!("dimcode-{platform}"))
            .env("UPDATE_VERSION", &version)
            .env("UPDATE_ARGS", installed.home.0.join("install-args"))
            .env("UPDATE_GATE", installed.home.0.join("gate"))
            .env("UPDATE_WAITING", installed.home.0.join("waiting"))
            .env(
                "UPDATE_PACKAGE_JSON",
                package_json(&version, &[(launcher_name(), "bin/dimcode.mjs")]),
            )
            .env(
                "UPDATE_BINS",
                format!("{}=bin/dimcode.mjs", launcher_name()),
            )
            .env("UPDATE_COMMAND", &launcher);
        if case == "idle" {
            command.args(["-p", "first message", "--image", shot.to_str().unwrap()]);
        }
        sized(&mut command, 100, 30);
        let mut terminal = Terminal::launch_tui(command);
        if case == "old" {
            terminal.until_plain(&format!(
                "To update, exit DimCode and run: {} update",
                launcher_name()
            ));
            assert!(!strip_ansi(&terminal.transcript).contains("Update now"));
            terminal.write(b"\t\r");
            terminal.write(b"/exit\r");
            assert!(terminal.wait().success(), "{}", terminal.transcript);
            daemon.join().unwrap();
            assert!(!installed.home.0.join("install-args").exists());
            return;
        }
        terminal.until_plain("Update now");
        terminal.write(b"\r");
        if case == "cancelled" {
            shutdown_asked.recv_timeout(HANG_GUARD).unwrap();
            terminal.signal(libc::SIGINT);
        }
        let status = terminal.wait();
        daemon.join().unwrap();
        let output = strip_ansi(&terminal.transcript);
        let selected = format!("{} --home {}", launcher_name(), home.0.display());
        if case != "idle" {
            assert!(!status.success(), "{output}");
            let blocker = if case == "busy" {
                "Other DimCode windows or tasks are using the server"
            } else {
                "Update cancelled."
            };
            assert!(output.contains(blocker), "{output}");
            assert!(output.contains(&format!("{selected} update")), "{output}");
            assert!(
                output.contains(&format!(
                    "Resume this session with: {selected} --resume session"
                )),
                "{output}"
            );
            assert!(
                !installed.staging().exists(),
                "a failed or cancelled update must clear its staging directory"
            );
            assert!(!marker.exists());
            assert_eq!(installed.installed(), CURRENT);
        } else {
            assert!(status.success(), "{output}");
            assert!(output.contains("Updated launcher started"), "{output}");
            assert_eq!(installed.installed(), version);
            assert_eq!(
                fs::read_to_string(&marker).unwrap(),
                format!(
                    "--home\n{}\ntui\n--scrollback\n--resume\nsession\n",
                    home.0.display()
                )
            );
        }
    }

    #[test]
    fn update_now_stops_an_idle_daemon_and_restarts_on_the_same_session() {
        assert_tui_update_case("idle");
    }

    #[test]
    fn update_now_refuses_a_busy_daemon_and_prints_manual_command() {
        assert_tui_update_case("busy");
    }

    #[test]
    fn update_now_falls_back_to_manual_command_for_an_old_daemon() {
        assert_tui_update_case("old");
    }

    #[test]
    fn update_now_cancels_cleanly_on_sigint_while_stopping_daemon() {
        assert_tui_update_case("cancelled");
    }

    #[test]
    fn update_now_drains_daemon_and_hands_over_composer_draft() {
        let Some(platform) = target_platform() else {
            return;
        };
        let version = next_version();
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        installed.mock_npm();
        installed.release();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let registry = format!("http://{}", listener.local_addr().unwrap());
        let reply = json!({ (channel()): version }).to_string();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = String::new();
                BufReader::new(&stream).read_line(&mut request).unwrap();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        let home = Home::new();
        let socket = home.0.join("rust/daemon.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
        let daemon = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
            let mut wire = Wire::new(stream);
            let features = [
                "daemon.shutdown.completed",
                "daemon.shutdown.ifIdle",
                "daemon.shutdown.drain",
            ];
            wire.hello(&features);
            let attach = wire.read("session.attach");
            wire.reply(&attach, attach_record(&attach));
            wire.notice(
                "session.state",
                json!({"sessionId":"session","branchId":"main","running":false,"stopping":false}),
            );
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":8,"nextAfter":8,"done":true}),
            );
            wire.no_context();
            let providers = loop {
                let request = wire.read_any();
                if request["method"] == "account.providers" {
                    break request;
                }
                wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                    "code":-32601,"message":"Unknown method",
                    "data":{"appError":"unknown_method"}}}));
            };
            wire.reply(&providers, json!([]));
            while let Some(request) = wire.trailing_request() {
                let request: Value = serde_json::from_str(&request).unwrap();
                assert_ne!(request["method"], "daemon.shutdown", "{request}");
                wire.reply(&request, json!({}));
            }
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
            let mut wire = Wire::new(stream);
            wire.hello(&features);
            let shutdown = wire.read("daemon.shutdown");
            assert_eq!(
                shutdown["params"],
                json!({"drain": true, "drainTimeoutMs": 30_000})
            );
            wire.reply(&shutdown, json!({}));
        });
        let launcher = format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then printf 'dimcode {version}\n'; exit 0; fi
printf '%s\n' "$@" > "$UPDATE_RESTART"
if [ -n "$DIMCODE_UPDATE_DRAFT" ] && [ -f "$DIMCODE_UPDATE_DRAFT" ]; then
  cat "$DIMCODE_UPDATE_DRAFT" > "$UPDATE_DRAFT_SEEN"
fi
printf 'Updated launcher started\n'
"#
        );
        let marker = home.0.join("restart");
        let draft_seen = home.0.join("draft-seen");
        let mut command = Command::new(&installed.updater);
        command
            .args([
                "--home",
                home.0.to_str().unwrap(),
                "tui",
                "--resume",
                "session",
            ])
            .env_remove("DIMCODE_DISABLE_AUTOUPDATE")
            .env_remove("DIMCODE_AUTOUPDATE")
            .env_remove("DIMCODE_UPDATE_CHECK")
            .env("DIM_TEST_RELEASE_BUILD", "1")
            .env("DIM_TEST_UPDATE_TIMEOUT_MS", "60000")
            .env("DIMCODE_NPM_PACKAGE", npm_package())
            .env("DIMCODE_NPM_REGISTRY", &registry)
            .env("NO_PROXY", "127.0.0.1")
            .env("UPDATE_RESTART", &marker)
            .env("UPDATE_DRAFT_SEEN", &draft_seen)
            .env("UPDATE_PLATFORM_PACKAGE", format!("dimcode-{platform}"))
            .env("UPDATE_VERSION", &version)
            .env("UPDATE_ARGS", installed.home.0.join("install-args"))
            .env("UPDATE_GATE", installed.home.0.join("gate"))
            .env("UPDATE_WAITING", installed.home.0.join("waiting"))
            .env(
                "UPDATE_PACKAGE_JSON",
                package_json(&version, &[(launcher_name(), "bin/dimcode.mjs")]),
            )
            .env(
                "UPDATE_BINS",
                format!("{}=bin/dimcode.mjs", launcher_name()),
            )
            .env("UPDATE_COMMAND", &launcher);
        sized(&mut command, 100, 30);
        let mut terminal = Terminal::launch_tui(command);
        terminal.until_plain("Update now");
        terminal.write(b"\t\t\r");
        terminal.until_plain("Ask anything");
        terminal.write(b"draft across update");
        terminal.until_plain("draft across update");
        terminal.write(b"\x10");
        terminal.until_plain("Commands");
        terminal.write(b"update\r");
        terminal.until_plain("Update now");
        terminal.write(b"\r");
        let status = terminal.wait();
        daemon.join().unwrap();
        let output = strip_ansi(&terminal.transcript);
        assert!(status.success(), "{output}");
        assert!(output.contains("Updated launcher started"), "{output}");
        assert_eq!(installed.installed(), version);
        let seen_raw = fs::read_to_string(&draft_seen).unwrap_or_default();
        let seen_json: serde_json::Value =
            serde_json::from_str(&seen_raw).unwrap_or_else(|error| {
                panic!("expected JSON update draft envelope ({error}): {seen_raw}")
            });
        assert_eq!(seen_json["kind"], "dimcode.updateDrafts");
        assert_eq!(seen_json["version"], 1);
        assert_eq!(
            seen_json["drafts"]["composer"]["text"], "draft across update",
            "self-restart must hand the composer draft to the updated launcher: {seen_json}"
        );
        assert_eq!(seen_json["drafts"]["composer"]["cursor"], 19);
    }

    #[test]
    fn update_now_recovers_daemon_on_ctrl_c_or_error_during_drain() {
        let Some(platform) = target_platform() else {
            return;
        };
        for case in ["cancelled_aborted", "cancelled_stopped", "failed_rpc"] {
            let version = next_version();
            let installed = Installed::new(CURRENT, &[launcher_name()]);
            installed.mock_npm();
            installed.release();
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let registry = format!("http://{}", listener.local_addr().unwrap());
            let reply = json!({ (channel()): version }).to_string();
            thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    let mut request = String::new();
                    BufReader::new(&stream).read_line(&mut request).unwrap();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                }
            });
            let home = Home::new();
            let replacement = home.0.join("replacement");
            if case != "cancelled_aborted" {
                let script = format!(
                    r#"#!/bin/sh
if [ "$1" = "--version" ]; then printf 'dimcode {CURRENT}\n'; exit 0; fi
printf '%s\n' "$@" > "{}"
"#,
                    replacement.display()
                );
                let launcher = installed
                    .prefix
                    .join("lib/node_modules")
                    .join(npm_package())
                    .join("bin/dimcode.mjs");
                fs::write(&launcher, script).unwrap();
                fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
            }
            let socket = home.0.join("rust/daemon.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
            let (asked, shutdown_asked) = std::sync::mpsc::channel();
            let (probed, probe_seen) = std::sync::mpsc::channel();
            let daemon = thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
                let mut wire = Wire::new(stream);
                let features = [
                    "daemon.shutdown.completed",
                    "daemon.shutdown.ifIdle",
                    "daemon.shutdown.drain",
                ];
                wire.hello(&features);
                let attach = wire.read("session.attach");
                wire.reply(&attach, attach_record(&attach));
                wire.notice(
                    "session.state",
                    json!({"sessionId":"session","branchId":"main","running":false,"stopping":false}),
                );
                let history = wire.read("session.history");
                wire.reply(
                    &history,
                    json!({"events":[],"through":8,"nextAfter":8,"done":true}),
                );
                wire.no_context();
                let providers = loop {
                    let request = wire.read_any();
                    if request["method"] == "account.providers" {
                        break request;
                    }
                    assert_eq!(request["method"], "session.context.usage", "{request}");
                    wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                        "code":-32601,"message":"Unknown method: session.context.usage",
                        "data":{"appError":"unknown_method"}}}));
                };
                wire.reply(&providers, json!([]));
                while let Some(request) = wire.trailing_request() {
                    let request: Value = serde_json::from_str(&request).unwrap();
                    assert_ne!(request["method"], "daemon.shutdown", "{request}");
                    wire.reply(&request, json!({}));
                }

                let (stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
                let mut wire = Wire::new(stream);
                wire.hello(&features);
                let shutdown = wire.read("daemon.shutdown");
                assert_eq!(
                    shutdown["params"],
                    json!({"drain": true, "drainTimeoutMs": 30_000}),
                    "{case}"
                );
                match case {
                    "failed_rpc" => {
                        wire.send(json!({"jsonrpc":"2.0","id":shutdown["id"],"error":{
                            "code":-32000,"message":"Daemon cleanup failed",
                            "data":{"appError":"shutdown_failed"}}}));
                        drop(wire);
                        drop(listener);
                    }
                    "cancelled_stopped" => {
                        asked.send(()).unwrap();
                        assert_eq!(wire.trailing_request(), None);
                        drop(wire);
                        drop(listener);
                    }
                    "cancelled_aborted" => {
                        asked.send(()).unwrap();
                        assert_eq!(wire.trailing_request(), None);
                        drop(wire);
                        let (probe, _) = listener.accept().unwrap();
                        probe.set_read_timeout(Some(HANG_GUARD)).unwrap();
                        let mut probe_wire = Wire::new(probe);
                        probe_wire.hello(&features);
                        let _ = probed.send(());
                    }
                    _ => unreachable!(),
                }
            });
            let launcher = format!(
                r#"#!/bin/sh
if [ "$1" = "--version" ]; then printf 'dimcode {version}\n'; exit 0; fi
printf '%s\n' "$@" > "$UPDATE_RESTART"
printf 'Updated launcher started\n'
"#
            );
            let marker = home.0.join("restart");
            let mut command = Command::new(&installed.updater);
            command
                .args([
                    "--home",
                    home.0.to_str().unwrap(),
                    "tui",
                    "--resume",
                    "session",
                ])
                .env_remove("DIMCODE_DISABLE_AUTOUPDATE")
                .env_remove("DIMCODE_AUTOUPDATE")
                .env_remove("DIMCODE_UPDATE_CHECK")
                .env("DIM_TEST_RELEASE_BUILD", "1")
                .env("DIM_TEST_UPDATE_TIMEOUT_MS", "60000")
                .env("DIMCODE_NPM_PACKAGE", npm_package())
                .env("DIMCODE_NPM_REGISTRY", &registry)
                .env("NO_PROXY", "127.0.0.1")
                .env("UPDATE_RESTART", &marker)
                .env("UPDATE_PLATFORM_PACKAGE", format!("dimcode-{platform}"))
                .env("UPDATE_VERSION", &version)
                .env("UPDATE_ARGS", installed.home.0.join("install-args"))
                .env("UPDATE_GATE", installed.home.0.join("gate"))
                .env("UPDATE_WAITING", installed.home.0.join("waiting"))
                .env(
                    "UPDATE_PACKAGE_JSON",
                    package_json(&version, &[(launcher_name(), "bin/dimcode.mjs")]),
                )
                .env(
                    "UPDATE_BINS",
                    format!("{}=bin/dimcode.mjs", launcher_name()),
                )
                .env("UPDATE_COMMAND", &launcher);
            sized(&mut command, 100, 30);
            let mut terminal = Terminal::launch_tui(command);
            terminal.until_plain("Update now");
            terminal.write(b"\r");
            if case != "failed_rpc" {
                shutdown_asked.recv_timeout(HANG_GUARD).unwrap();
                terminal.signal(libc::SIGINT);
            }
            let status = terminal.wait();
            daemon.join().unwrap();
            let output = strip_ansi(&terminal.transcript);
            assert!(!status.success(), "{case}: {output}");
            assert!(!marker.exists(), "{case}: {output}");
            assert!(!installed.staging().exists(), "{case}: {output}");
            assert_eq!(installed.installed(), CURRENT, "{case}");
            match case {
                "cancelled_aborted" => {
                    assert!(output.contains("Update cancelled."), "{case}: {output}");
                    probe_seen.recv_timeout(HANG_GUARD).unwrap();
                    assert!(!replacement.exists(), "{case}: live daemon stayed up");
                }
                "cancelled_stopped" => {
                    assert!(output.contains("Update cancelled."), "{case}: {output}");
                    assert_eq!(
                        fs::read_to_string(&replacement).unwrap(),
                        format!("--home\n{}\ndaemon\nstart\n", home.0.display()),
                        "{case}: {output}"
                    );
                }
                "failed_rpc" => {
                    assert!(output.contains("Could not update:"), "{case}: {output}");
                    assert_eq!(
                        fs::read_to_string(&replacement).unwrap(),
                        format!("--home\n{}\ndaemon\nstart\n", home.0.display()),
                        "{case}: {output}"
                    );
                }
                _ => unreachable!(),
            }
        }
    }

    fn assert_history_lock_update(released: bool) {
        let Some(platform) = target_platform() else {
            return;
        };
        let version = next_version();
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        installed.mock_npm();
        installed.release();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let registry = format!("http://{}", listener.local_addr().unwrap());
        let reply = json!({ (channel()): version }).to_string();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = String::new();
                BufReader::new(&stream).read_line(&mut request).unwrap();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        let home = Home::new();
        let config = home.0.join("model.json");
        fs::write(
            &config,
            include_str!("../../../dim-agent-aimux/examples/offline.json"),
        )
        .unwrap();
        let history_lock = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(home.0.join("input-history.json.lock"))
            .unwrap();
        history_lock.lock().unwrap();
        let launcher = format!(
            r#"#!/bin/sh
    if [ "$1" = "--version" ]; then printf 'dimcode {version}\n'; exit 0; fi
    printf '%s\n' "$@" >> "$UPDATE_RESTART"
    printf 'Updated launcher started\n'
    "#
        );
        let marker = home.0.join("restart");
        let mut command = Command::new(&installed.updater);
        command
            .args(["--home", home.0.to_str().unwrap(), "--model-config"])
            .arg(&config)
            .arg("tui")
            .env_remove("DIMCODE_DISABLE_AUTOUPDATE")
            .env_remove("DIMCODE_AUTOUPDATE")
            .env_remove("DIMCODE_UPDATE_CHECK")
            .env("DIM_TEST_RELEASE_BUILD", "1")
            .env("DIM_TEST_UPDATE_TIMEOUT_MS", "60000")
            .env("DIM_TEST_DAEMON_START_TIMEOUT_MS", "60000")
            .env("DIM_TEST_APP_SERVER_STARTUP_TIMEOUT_MS", "60000")
            .env("DIMCODE_NPM_PACKAGE", npm_package())
            .env("DIMCODE_NPM_REGISTRY", &registry)
            .env("NO_PROXY", "127.0.0.1")
            .env("UPDATE_RESTART", &marker)
            .env("UPDATE_PLATFORM_PACKAGE", format!("dimcode-{platform}"))
            .env(
                "UPDATE_RELEASE_MANIFEST",
                release_manifest(platform, &version, dim_app_server::storage::STORE_FORMAT),
            )
            .env("UPDATE_VERSION", &version)
            .env("UPDATE_ARGS", installed.home.0.join("install-args"))
            .env("UPDATE_GATE", installed.home.0.join("gate"))
            .env("UPDATE_WAITING", installed.home.0.join("waiting"))
            .env(
                "UPDATE_PACKAGE_JSON",
                package_json(&version, &[(launcher_name(), "bin/dimcode.mjs")]),
            )
            .env(
                "UPDATE_BINS",
                format!("{}=bin/dimcode.mjs", launcher_name()),
            )
            .env("UPDATE_COMMAND", &launcher);
        sized(&mut command, 100, 30);
        let mut terminal = Terminal::launch_tui(command);
        terminal.until_plain("Update now");
        terminal.write(b"\t\t\r");
        terminal.until_plain("Ask anything");
        terminal.write(b"hello");
        terminal.until_plain("hello");
        terminal.write(b"\r");
        terminal.until_plain("Retrying");
        terminal.write(b"\x1b");
        terminal.until_plain("stopped");
        terminal.write(b"/update\r");
        terminal.until_plain("Update now");
        terminal.write(b"\r");
        terminal.until_plain(&format!(
            "Updated {} on the {} channel.",
            npm_package(),
            channel()
        ));
        thread::sleep(Duration::from_secs(2));
        assert!(
            !marker.exists(),
            "the new version must not start before the history write lands"
        );
        if released {
            drop(history_lock);
        }
        let status = terminal.wait();
        let history = fs::read_to_string(home.0.join("input-history.json")).unwrap_or_default();
        let output = strip_ansi(&terminal.transcript);
        let unsaved = "Input history is still waiting for its lock";
        if released {
            assert!(history.contains("\"hello\""), "{history}");
            assert!(!output.contains(unsaved), "{output}");
        } else {
            assert!(!history.contains("\"hello\""), "{history}");
            assert!(output.contains(unsaved), "{output}");
        }
        assert!(status.success(), "{output}");
        assert_eq!(
            output.matches("Updated launcher started").count(),
            1,
            "{output}"
        );
        assert_eq!(installed.installed(), version);
        let restarted = fs::read_to_string(&marker).unwrap();
        assert!(restarted.contains("--resume\n"), "{restarted}");
    }

    #[test]
    fn update_now_waits_for_a_released_history_lock_before_restarting() {
        assert_history_lock_update(true);
    }

    #[test]
    fn update_now_restarts_after_a_bounded_wait_when_history_lock_stays_held() {
        assert_history_lock_update(false);
    }

    #[test]
    fn update_now_skips_stopping_daemon_already_running_target_version() {
        let Some(platform) = target_platform() else {
            return;
        };
        let version = next_version();
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        installed.mock_npm();
        installed.release();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let registry = format!("http://{}", listener.local_addr().unwrap());
        let reply = json!({ (channel()): version }).to_string();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = String::new();
                BufReader::new(&stream).read_line(&mut request).unwrap();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        let launcher = format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then printf 'dimcode {version}\n'; exit 0; fi
printf '%s\n' "$@" > "$UPDATE_RESTART"
printf 'Updated launcher started\n'
"#
        );
        let live = installed
            .prefix
            .join("lib/node_modules")
            .join(npm_package());
        fs::write(
            live.join("package.json"),
            package_json(&version, &[(launcher_name(), "bin/dimcode.mjs")]),
        )
        .unwrap();
        let live_entry = live.join("bin/dimcode.mjs");
        fs::write(&live_entry, &launcher).unwrap();
        fs::set_permissions(&live_entry, fs::Permissions::from_mode(0o700)).unwrap();
        let shared_lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(installed.prefix.join(".dimcode-update.lock"))
            .unwrap();
        shared_lock.try_lock_shared().unwrap();

        let home = Home::new();
        let socket = home.0.join("rust/daemon.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
        let daemon_version = version.clone();
        let daemon = thread::spawn(move || {
            let features = [
                "session.create",
                "session.history",
                "session.history.latestTurn",
                "session.input.pending.blockPresence",
                "session.methods",
                "provider.list",
                "provider.models.query",
                "daemon.shutdown.completed",
                "daemon.shutdown.ifIdle",
                "daemon.shutdown.drain",
            ];
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
            let mut wire = Wire::new(stream);
            wire.2 = true;
            let hello = wire.read("hello");
            wire.reply(
                &hello,
                json!({
                    "instanceId": "current-daemon",
                    "serverVersion": daemon_version,
                    "protocolVersion": 4,
                    "daemonProfile": {"kind": "product"},
                    "features": features,
                }),
            );
            let attach = wire.read("session.attach");
            wire.reply(&attach, attach_record(&attach));
            wire.notice(
                "session.state",
                json!({"sessionId":"session","branchId":"main","running":true,"stopping":false}),
            );
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":8,"nextAfter":8,"done":true}),
            );
            wire.no_context();
            let providers = loop {
                let request = wire.read_any();
                if request["method"] == "account.providers" {
                    break request;
                }
                assert_eq!(request["method"], "session.context.usage", "{request}");
                wire.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                    "code":-32601,"message":"Unknown method: session.context.usage",
                    "data":{"appError":"unknown_method"}}}));
            };
            wire.reply(&providers, json!([]));
            while let Some(request) = wire.trailing_request() {
                let request: Value = serde_json::from_str(&request).unwrap();
                assert_ne!(request["method"], "daemon.shutdown", "{request}");
                wire.reply(&request, json!({}));
            }

            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
            let mut wire = Wire::new(stream);
            wire.2 = true;
            let hello = wire.read("hello");
            wire.reply(
                &hello,
                json!({
                    "instanceId": "current-daemon",
                    "serverVersion": daemon_version,
                    "protocolVersion": 4,
                    "daemonProfile": {"kind": "product"},
                    "features": features,
                }),
            );
            assert_eq!(
                wire.trailing_request(),
                None,
                "an already-current daemon must not receive daemon.shutdown"
            );
        });

        let marker = home.0.join("restart");
        let mut command = Command::new(&installed.updater);
        command
            .args([
                "--home",
                home.0.to_str().unwrap(),
                "tui",
                "--resume",
                "session",
            ])
            .env_remove("DIMCODE_DISABLE_AUTOUPDATE")
            .env_remove("DIMCODE_AUTOUPDATE")
            .env_remove("DIMCODE_UPDATE_CHECK")
            .env("DIM_TEST_RELEASE_BUILD", "1")
            .env("DIM_TEST_UPDATE_TIMEOUT_MS", "60000")
            .env("DIMCODE_NPM_PACKAGE", npm_package())
            .env("DIMCODE_NPM_REGISTRY", &registry)
            .env("NO_PROXY", "127.0.0.1")
            .env("UPDATE_RESTART", &marker)
            .env("UPDATE_PLATFORM_PACKAGE", format!("dimcode-{platform}"))
            .env("UPDATE_VERSION", &version)
            .env("UPDATE_ARGS", installed.home.0.join("install-args"))
            .env("UPDATE_GATE", installed.home.0.join("gate"))
            .env("UPDATE_WAITING", installed.home.0.join("waiting"))
            .env(
                "UPDATE_PACKAGE_JSON",
                package_json(&version, &[(launcher_name(), "bin/dimcode.mjs")]),
            )
            .env(
                "UPDATE_BINS",
                format!("{}=bin/dimcode.mjs", launcher_name()),
            )
            .env("UPDATE_COMMAND", &launcher);
        sized(&mut command, 100, 30);
        let mut terminal = Terminal::launch_tui(command);
        terminal.until_plain("Update now");
        terminal.write(b"\r");
        let status = terminal.wait();
        daemon.join().unwrap();
        let output = strip_ansi(&terminal.transcript);
        assert!(status.success(), "{output}");
        assert!(output.contains("Updated launcher started"), "{output}");
        assert!(!installed.staging().exists(), "{output}");
        assert_eq!(installed.installed(), version);
        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            format!(
                "--home\n{}\ntui\n--scrollback\n--resume\nsession\n",
                home.0.display()
            )
        );
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod update_orchestration {
    use super::*;

    fn platform() -> Option<&'static str> {
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", "aarch64") => Some("darwin-arm64"),
            ("macos", "x86_64") => Some("darwin-x64"),
            ("linux", "aarch64") => Some("linux-arm64"),
            ("linux", "x86_64") => Some("linux-x64"),
            _ => None,
        }
    }

    fn fake_daemon(home: &Path, busy: bool) -> thread::JoinHandle<()> {
        let rust = home.join("rust");
        fs::create_dir_all(&rust).unwrap();
        fs::set_permissions(&rust, fs::Permissions::from_mode(0o700)).unwrap();
        let socket = rust.join("daemon.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
            let mut wire = Wire::new(stream);
            wire.hello(&["daemon.shutdown.completed", "daemon.shutdown.ifIdle"]);
            while let Some(shutdown) = wire.trailing_request() {
                let shutdown: Value = serde_json::from_str(&shutdown).unwrap();
                assert_eq!(shutdown["method"], "daemon.shutdown");
                assert_eq!(shutdown["params"], json!({"ifIdle": true}));
                if busy {
                    wire.send(json!({"jsonrpc":"2.0","id":shutdown["id"],"error":{
                        "code":-32000,"message":"The App Server is in use",
                        "data":{"appError":"daemon_busy","connections":1,"attachedSessions":1,"running":0}}}));
                } else {
                    wire.reply(&shutdown, json!({}));
                    return;
                }
            }
        })
    }

    fn orchestration_command(installed: &Installed, version: &str, launcher: &str) -> Command {
        let platform = format!("dimcode-{}", platform().unwrap());
        installed.update(
            version,
            &[(launcher_name(), "bin/dimcode.mjs")],
            &[
                ("UPDATE_PLATFORM_PACKAGE", platform.as_str()),
                ("UPDATE_COMMAND", launcher),
            ],
        )
    }

    fn record_restarts(installed: &Installed, version: &str) {
        let launcher = installed
            .prefix
            .join("lib/node_modules")
            .join(npm_package())
            .join("bin/dimcode.mjs");
        fs::write(&launcher, launcher_script(version)).unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn launcher_script(version: &str) -> String {
        format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then printf 'dimcode {version}\n'; exit 0; fi
printf '%s\n' "$@" > "$UPDATE_RESTART"
"#
        )
    }

    #[test]
    fn update_stops_an_idle_daemon_and_starts_its_replacement() {
        if platform().is_none() {
            return;
        }
        let version = next_version();
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        installed.mock_npm();
        installed.release();
        let daemon = fake_daemon(&installed.home.0, false);
        let marker = installed.home.0.join("replacement");
        let mut command = orchestration_command(&installed, &version, &launcher_script(&version));
        command.env("UPDATE_RESTART", &marker);
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        daemon.join().unwrap();
        assert_eq!(installed.installed(), version);
        assert_eq!(
            fs::read_to_string(&marker).unwrap_or_else(|error| panic!(
                "missing restart marker ({error}); stdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )),
            format!("--home\n{}\ndaemon\nstart\n", installed.home.0.display())
        );
    }

    fn fake_drain_daemon(home: &Path, expected_timeout_ms: u64) -> thread::JoinHandle<()> {
        let rust = home.join("rust");
        fs::create_dir_all(&rust).unwrap();
        fs::set_permissions(&rust, fs::Permissions::from_mode(0o700)).unwrap();
        let socket = rust.join("daemon.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
            let mut wire = Wire::new(stream);
            wire.hello(&[
                "daemon.shutdown.completed",
                "daemon.shutdown.ifIdle",
                "daemon.shutdown.drain",
            ]);
            let shutdown = wire.read("daemon.shutdown");
            assert_eq!(
                shutdown["params"],
                json!({"drain": true, "drainTimeoutMs": expected_timeout_ms})
            );
            wire.reply(&shutdown, json!({}));
        })
    }

    #[test]
    fn update_leaves_daemon_untouched_when_staging_fails() {
        if platform().is_none() {
            return;
        }
        let version = next_version();
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        installed.mock_npm();
        record_restarts(&installed, CURRENT);
        installed.release();
        let rust = installed.home.0.join("rust");
        fs::create_dir_all(&rust).unwrap();
        fs::set_permissions(&rust, fs::Permissions::from_mode(0o700)).unwrap();
        let socket = rust.join("daemon.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let marker = installed.home.0.join("replacement");
        let mut command = orchestration_command(&installed, &version, &launcher_script(&version));
        command
            .env("UPDATE_RESTART", &marker)
            .env("UPDATE_FAIL", "1");
        let output = command.output().unwrap();
        assert!(
            !output.status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            matches!(
                listener.accept(),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
            ),
            "staging failure must not connect to or stop the running daemon"
        );
        assert_eq!(installed.installed(), CURRENT);
        assert!(!marker.exists());
    }

    #[test]
    fn update_restarts_a_stopped_daemon_when_post_drain_commit_fails() {
        if platform().is_none() {
            return;
        }
        let version = next_version();
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        installed.mock_npm();
        record_restarts(&installed, CURRENT);
        installed.release();
        let daemon = fake_daemon(&installed.home.0, false);
        let marker = installed.home.0.join("replacement");
        let broken = "#!/bin/sh\necho broken >&2\nexit 1\n";
        let mut command = orchestration_command(&installed, &version, broken);
        command.env("UPDATE_RESTART", &marker);
        let output = command.output().unwrap();
        assert!(
            !output.status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        daemon.join().unwrap();
        assert_eq!(installed.installed(), CURRENT);
        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            format!("--home\n{}\ndaemon\nstart\n", installed.home.0.display()),
            "a post-drain commit failure must restore the stopped App Server"
        );
    }

    #[test]
    fn update_drains_daemon_with_timeout_flags_and_starts_replacement() {
        if platform().is_none() {
            return;
        }
        for (flags, expected_ms) in [
            (vec![], 30_000_u64),
            (vec!["--drain-timeout", "7"], 7_000_u64),
            (vec!["--no-wait"], 0_u64),
        ] {
            let version = next_version();
            let installed = Installed::new(CURRENT, &[launcher_name()]);
            installed.mock_npm();
            installed.release();
            let daemon = fake_drain_daemon(&installed.home.0, expected_ms);
            let marker = installed.home.0.join("replacement");
            let mut command =
                orchestration_command(&installed, &version, &launcher_script(&version));
            command.args(&flags).env("UPDATE_RESTART", &marker);
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "flags={flags:?}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            daemon.join().unwrap();
            assert_eq!(installed.installed(), version);
            assert_eq!(
                fs::read_to_string(&marker).unwrap(),
                format!("--home\n{}\ndaemon\nstart\n", installed.home.0.display())
            );
        }
    }

    #[test]
    fn staged_update_succeeds_while_another_cli_client_from_the_same_installation_is_running() {
        if platform().is_none() {
            return;
        }
        let version = next_version();
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        installed.mock_npm();
        installed.release();
        let other_home = Home::new();
        let rust = other_home.0.join("rust");
        fs::create_dir_all(&rust).unwrap();
        fs::set_permissions(&rust, fs::Permissions::from_mode(0o700)).unwrap();
        let socket = rust.join("daemon.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
        let (connected_tx, connected_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let hold_server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
            let mut wire = Wire::new(stream);
            wire.hello(&["daemon.shutdown.completed", "daemon.shutdown.ifIdle"]);
            let _ = connected_tx.send(());
            let _ = release_rx.recv();
        });
        let mut sibling = Command::new(&installed.updater);
        sibling
            .args(["--home", other_home.0.to_str().unwrap(), "daemon", "stop"])
            .env("DIMCODE_NPM_PACKAGE", npm_package())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut sibling = sibling.spawn().unwrap();
        connected_rx
            .recv_timeout(HANG_GUARD)
            .expect("sibling CLI should connect without blocking the installation lock");

        let mut command = orchestration_command(&installed, &version, &launcher_script(&version));
        let output = command.output().unwrap();
        let _ = release_tx.send(());
        let _ = sibling.kill();
        let _ = sibling.wait();
        hold_server.join().unwrap();

        assert!(
            output.status.success(),
            "a live staged CLI client must not block dimcode update:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(installed.installed(), version);
    }

    #[test]
    fn daemon_holds_the_installation_lock_through_server_link() {
        if platform().is_none() {
            return;
        }
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        let started = Command::new(&installed.updater)
            .args([
                "--home",
                installed.home.0.to_str().unwrap(),
                "daemon",
                "start",
            ])
            .env("DIMCODE_NPM_PACKAGE", npm_package())
            .output()
            .unwrap();
        assert!(
            started.status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&started.stdout),
            String::from_utf8_lossy(&started.stderr)
        );
        let lock_path = installed.prefix.join(".dimcode-update.lock");
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        assert!(
            matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)),
            "running daemon must hold the shared installation lock even through server_link"
        );
        let stopped = Command::new(&installed.updater)
            .args([
                "--home",
                installed.home.0.to_str().unwrap(),
                "daemon",
                "stop",
            ])
            .env("DIMCODE_NPM_PACKAGE", npm_package())
            .output()
            .unwrap();
        assert!(
            stopped.status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&stopped.stdout),
            String::from_utf8_lossy(&stopped.stderr)
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)) {
            assert!(
                Instant::now() < deadline,
                "stopped daemon did not release the installation lock"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn update_refuses_a_busy_daemon_before_installing() {
        if platform().is_none() {
            return;
        }
        let version = next_version();
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        installed.mock_npm();
        installed.release();
        let daemon = fake_daemon(&installed.home.0, true);
        let marker = installed.home.0.join("replacement");
        let mut command = orchestration_command(&installed, &version, &launcher_script(&version));
        command.env("UPDATE_RESTART", &marker);
        let output = command.output().unwrap();
        assert!(
            !output.status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        daemon.join().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("Other DimCode windows or tasks are using the server"),
            "{stderr}"
        );
        assert_eq!(installed.installed(), CURRENT);
        assert!(!marker.exists());
    }

    #[test]
    fn update_without_a_daemon_starts_no_replacement() {
        if platform().is_none() {
            return;
        }
        let version = next_version();
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        installed.mock_npm();
        installed.release();
        let marker = installed.home.0.join("replacement");
        let mut command = orchestration_command(&installed, &version, &launcher_script(&version));
        command.env("UPDATE_RESTART", &marker);
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(installed.installed(), version);
        assert!(!marker.exists());
    }

    #[test]
    fn offline_update_checks_the_persisted_format_without_migrating_the_store() {
        let Some(platform) = platform() else {
            return;
        };
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        installed.mock_npm();
        installed.release();
        let rust = installed.home.0.join("rust");
        fs::create_dir(&rust).unwrap();
        fs::set_permissions(&rust, fs::Permissions::from_mode(0o700)).unwrap();
        let database = rust.join("dimcode.sqlite");
        let future = dim_app_server::storage::STORE_FORMAT + 1;
        rusqlite::Connection::open(&database)
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE agent_store_format (version INTEGER PRIMARY KEY);
                 INSERT INTO agent_store_format VALUES ({future});"
            ))
            .unwrap();
        let original = fs::read(&database).unwrap();
        let version = next_version();
        let mut command = orchestration_command(&installed, &version, &launcher_script(&version));
        let mut update = |declared| {
            command
                .env(
                    "UPDATE_RELEASE_MANIFEST",
                    release_manifest(platform, &version, declared),
                )
                .output()
                .unwrap()
        };
        let refused = update(future - 1);
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(!refused.status.success(), "{stderr}");
        assert!(
            stderr.contains(&format!("does not support native store v{future}")),
            "{stderr}"
        );
        assert_eq!(installed.installed(), CURRENT);
        assert_eq!(fs::read(&database).unwrap(), original);
        let accepted = update(future);
        assert!(accepted.status.success(), "{accepted:?}");
        assert_eq!(installed.installed(), version);
        assert_eq!(fs::read(&database).unwrap(), original);
    }

    fn test_rpc(wire: &mut Wire, id: u64, method: &str, params: Value) -> Value {
        wire.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        loop {
            let line = wire
                .trailing_request()
                .unwrap_or_else(|| panic!("daemon closed before answering {method}"));
            let message: Value = serde_json::from_str(&line).unwrap();
            if message.get("id") == Some(&json!(id)) {
                return message;
            }
        }
    }

    fn connect_client(socket: &Path) -> Wire {
        let stream = UnixStream::connect(socket).unwrap();
        stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
        let mut wire = Wire::new(stream);
        let hello = test_rpc(
            &mut wire,
            1,
            "hello",
            json!({"protocolVersion":4,"clientKind":"cli","clientName":"test"}),
        );
        assert!(hello.get("result").is_some(), "hello failed: {hello}");
        wire
    }

    #[test]
    fn update_ctrl_c_during_drain_aborts_drain_and_keeps_live_daemon_running() {
        if platform().is_none() {
            return;
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let model_server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            assert!(
                request_line.starts_with("POST /v1/chat/completions "),
                "{request_line}"
            );
            let mut length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            entered_tx.send(()).unwrap();
            let _ = release_rx.recv_timeout(HANG_GUARD);
            let sse = format!(
                "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                json!({"id":"drain-ctrl-c","choices":[{"index":0,"delta":{"content":"survived"},"finish_reason":null}]}),
                json!({"id":"drain-ctrl-c","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]})
            );
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                sse.len()
            );
            let stream = reader.get_mut();
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(sse.as_bytes());
            let _ = stream.flush();
        });

        let version = next_version();
        let installed = Installed::new(CURRENT, &[launcher_name()]);
        installed.mock_npm();
        installed.release();
        let config = installed.home.0.join("model.json");
        fs::write(
            &config,
            json!({
                "defaultModel": { "providerId": "local", "modelId": "test-model" },
                "providers": [
                    {
                        "id": "local",
                        "kind": "openai-compatible",
                        "baseUrl": format!("http://{address}/v1"),
                        "models": [
                            { "id": "test-model", "contextWindow": 128000, "maxOutputTokens": 4096, "config": { "maxTokens": 4096 } }
                        ]
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();

        let started = Command::new(&installed.updater)
            .args([
                "--home",
                installed.home.0.to_str().unwrap(),
                "--model-config",
                config.to_str().unwrap(),
                "daemon",
                "start",
            ])
            .env("DIMCODE_NPM_PACKAGE", npm_package())
            .env("DIMCODE_UPDATE_CHECK", "0")
            .output()
            .unwrap();
        assert!(
            started.status.success(),
            "daemon start failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&started.stdout),
            String::from_utf8_lossy(&started.stderr)
        );

        let socket = installed.home.0.join("rust/daemon.sock");
        let mut client = connect_client(&socket);
        let initial_ping = test_rpc(&mut client, 2, "daemon.ping", json!({}));
        assert!(initial_ping.get("result").is_some(), "{initial_ping}");
        let created = test_rpc(
            &mut client,
            3,
            "session.create",
            json!({"cwd": installed.home.0.to_str().unwrap()}),
        );
        let sid = created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("session.create failed: {created}"))
            .to_owned();
        let attached = test_rpc(&mut client, 4, "session.attach", json!({"sessionId": sid}));
        assert!(attached.get("result").is_some(), "{attached}");
        let submitted = test_rpc(
            &mut client,
            5,
            "session.submit",
            json!({"sessionId": sid, "branchId": "main", "text": "hold turn"}),
        );
        assert!(submitted.get("result").is_some(), "{submitted}");
        entered_rx
            .recv_timeout(HANG_GUARD)
            .expect("the turn never reached the model call");

        let mut command = orchestration_command(&installed, &version, &launcher_script(&version));
        command.args(["--model-config", config.to_str().unwrap()]);
        let format = dim_app_server::storage::STORE_FORMAT;
        let manifest = |supported| release_manifest(platform().unwrap(), &version, supported);
        for (declaration, expected) in [
            (String::new(), "does not declare support for"),
            (manifest(format - 1), "does not support"),
        ] {
            let refused = command
                .env("UPDATE_RELEASE_MANIFEST", declaration)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&refused.stderr);
            assert!(!refused.status.success(), "{stderr}");
            assert!(
                stderr.contains(&format!("{expected} native store v{format}")),
                "{stderr}"
            );
            assert!(!installed.staging().exists());
            assert_eq!(installed.installed(), CURRENT);
            let ping = test_rpc(&mut client, 6, "daemon.ping", json!({}));
            assert!(ping.get("result").is_some(), "{ping}");
        }
        command.env("UPDATE_RELEASE_MANIFEST", manifest(format));
        let update = OwnedChild::spawn(
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        );

        let deadline = Instant::now() + HANG_GUARD;
        let mut req_id = 10;
        loop {
            req_id += 1;
            let probe = test_rpc(
                &mut client,
                req_id,
                "session.create",
                json!({"cwd": installed.home.0.to_str().unwrap()}),
            );
            if probe["error"]["data"]["appError"] == "daemon_draining" {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "daemon never entered drain mode: {probe}"
            );
            thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(unsafe { libc::kill(update.id() as i32, libc::SIGINT) }, 0);
        let output = update.wait();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        assert!(stderr.contains("Update interrupted"), "{stderr}");
        assert!(!installed.staging().exists(), "{stderr}");
        assert_eq!(installed.installed(), CURRENT);

        let reopened_deadline = Instant::now() + HANG_GUARD;
        loop {
            req_id += 1;
            let probe = test_rpc(
                &mut client,
                req_id,
                "session.create",
                json!({"cwd": installed.home.0.to_str().unwrap()}),
            );
            if probe.get("result").is_some() {
                break;
            }
            assert!(
                Instant::now() < reopened_deadline,
                "daemon remained draining after Ctrl-C: {probe}"
            );
            thread::sleep(Duration::from_millis(10));
        }

        let mut second = connect_client(&socket);
        let ping = test_rpc(&mut second, 2, "daemon.ping", json!({}));
        assert!(ping.get("result").is_some(), "{ping}");

        let _ = release_tx.send(());
        let idle = test_rpc(
            &mut client,
            req_id + 1,
            "session.idle",
            json!({"sessionId": sid, "branchId": "main"}),
        );
        assert!(
            idle.get("result").is_some(),
            "active turn did not complete cleanly: {idle}"
        );
        model_server.join().unwrap();

        let stopped = Command::new(&installed.updater)
            .args([
                "--home",
                installed.home.0.to_str().unwrap(),
                "daemon",
                "stop",
            ])
            .env("DIMCODE_NPM_PACKAGE", npm_package())
            .env("DIMCODE_UPDATE_CHECK", "0")
            .output()
            .unwrap();
        assert!(stopped.status.success(), "{stopped:?}");
    }

    #[test]
    fn update_restarts_daemon_on_ctrl_c_error_or_timeout_after_drain_request() {
        if platform().is_none() {
            return;
        }
        let cases: &[&str] = if cfg!(debug_assertions) {
            &["ctrl_c_after_stop", "rpc_error", "client_timeout"]
        } else {
            &["ctrl_c_after_stop", "rpc_error"]
        };
        for &case in cases {
            let version = next_version();
            let installed = Installed::new(CURRENT, &[launcher_name()]);
            installed.mock_npm();
            record_restarts(&installed, CURRENT);
            installed.release();
            let rust = installed.home.0.join("rust");
            fs::create_dir_all(&rust).unwrap();
            fs::set_permissions(&rust, fs::Permissions::from_mode(0o700)).unwrap();
            let socket = rust.join("daemon.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
            let (asked_tx, asked_rx) = mpsc::channel();
            let daemon = thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
                let mut wire = Wire::new(stream);
                wire.hello(&[
                    "daemon.shutdown.completed",
                    "daemon.shutdown.ifIdle",
                    "daemon.shutdown.drain",
                ]);
                let shutdown = wire.read("daemon.shutdown");
                let expected_ms = if case == "client_timeout" { 0 } else { 30_000 };
                assert_eq!(
                    shutdown["params"],
                    json!({"drain": true, "drainTimeoutMs": expected_ms}),
                    "{case}"
                );
                match case {
                    "rpc_error" => {
                        wire.send(json!({"jsonrpc":"2.0","id":shutdown["id"],"error":{
                            "code":-32000,"message":"Daemon cleanup failed",
                            "data":{"appError":"shutdown_failed"}}}));
                    }
                    "ctrl_c_after_stop" => {
                        asked_tx.send(()).unwrap();
                        assert_eq!(wire.trailing_request(), None);
                    }
                    "client_timeout" => {
                        assert_eq!(wire.trailing_request(), None);
                    }
                    _ => unreachable!(),
                }
                drop(wire);
                drop(listener);
            });

            let marker = installed.home.0.join("replacement");
            let mut command =
                orchestration_command(&installed, &version, &launcher_script(&version));
            command.env("UPDATE_RESTART", &marker);
            if case == "client_timeout" {
                command
                    .arg("--no-wait")
                    .env("DIM_TEST_DAEMON_SHUTDOWN_TIMEOUT_MS", "200");
            }
            let output = if case == "ctrl_c_after_stop" {
                let child = OwnedChild::spawn(
                    command
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped()),
                );
                asked_rx.recv_timeout(HANG_GUARD).unwrap();
                assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
                child.wait()
            } else {
                command.output().unwrap()
            };
            daemon.join().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{case}: {stderr}");
            assert_eq!(installed.installed(), CURRENT, "{case}");
            assert_eq!(
                fs::read_to_string(&marker).unwrap_or_else(|error| panic!(
                    "{case}: missing replacement daemon restart ({error}); stderr: {stderr}"
                )),
                format!("--home\n{}\ndaemon\nstart\n", installed.home.0.display()),
                "{case}: {stderr}"
            );
        }
    }

    #[test]
    fn update_skips_stopping_daemon_already_running_target_version() {
        if platform().is_none() {
            return;
        }
        for pre_updated_disk in [true, false] {
            let version = next_version();
            let installed = Installed::new(CURRENT, &[launcher_name()]);
            installed.mock_npm();
            installed.release();
            let shared_lock = if pre_updated_disk {
                let live = installed
                    .prefix
                    .join("lib/node_modules")
                    .join(npm_package());
                fs::write(
                    live.join("package.json"),
                    package_json(&version, &[(launcher_name(), "bin/dimcode.mjs")]),
                )
                .unwrap();
                let live_entry = live.join("bin/dimcode.mjs");
                fs::write(&live_entry, launcher_script(&version)).unwrap();
                fs::set_permissions(&live_entry, fs::Permissions::from_mode(0o700)).unwrap();
                let lock = fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(installed.prefix.join(".dimcode-update.lock"))
                    .unwrap();
                lock.try_lock_shared().unwrap();
                Some(lock)
            } else {
                None
            };

            let rust = installed.home.0.join("rust");
            fs::create_dir_all(&rust).unwrap();
            fs::set_permissions(&rust, fs::Permissions::from_mode(0o700)).unwrap();
            let socket = rust.join("daemon.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
            let daemon_version = version.clone();
            let daemon = thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
                let mut wire = Wire::new(stream);
                let hello = wire.read("hello");
                wire.reply(
                    &hello,
                    json!({
                        "instanceId": "current-daemon",
                        "serverVersion": daemon_version,
                        "protocolVersion": 4,
                        "daemonProfile": {"kind": "product"},
                        "features": [
                            "session.create",
                            "session.history",
                            "daemon.shutdown.completed",
                            "daemon.shutdown.ifIdle",
                            "daemon.shutdown.drain",
                        ],
                    }),
                );
                assert_eq!(
                    wire.trailing_request(),
                    None,
                    "pre_updated_disk={pre_updated_disk}: already-current daemon must not receive daemon.shutdown"
                );
            });

            let marker = installed.home.0.join("replacement");
            let mut command =
                orchestration_command(&installed, &version, &launcher_script(&version));
            command.env("UPDATE_RESTART", &marker);
            let output = command.output().unwrap();
            daemon.join().unwrap();
            drop(shared_lock);

            assert!(
                output.status.success(),
                "pre_updated_disk={pre_updated_disk}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains(&format!("Updated {}", npm_package())),
                "stderr: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(installed.installed(), version);
            assert!(!installed.staging().exists());
            assert!(
                !marker.exists(),
                "must not start a replacement when the current daemon was left running"
            );
        }
    }
}
