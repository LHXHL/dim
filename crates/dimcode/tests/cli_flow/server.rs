use super::*;

#[test]
fn the_product_executable_is_not_a_server_binary() {
    let home = Home::new();
    let executable = env!("CARGO_BIN_EXE_dimcode");
    let directory = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("server-link-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&directory).unwrap();
    let link = directory.join("dimcode-server");
    fs::hard_link(fs::canonicalize(executable).unwrap(), &link).unwrap();
    for server in [executable, link.to_str().unwrap()] {
        let output = home
            .command()
            .args(["--server", server, "exec", "-p", "hi"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("--server must name a standalone dim-app-server binary"),
            "{error}"
        );
        assert!(error.contains("not this executable"), "{error}");
        assert!(!error.contains("App Server exited"), "{error}");
    }
    fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn a_missing_server_names_the_flag() {
    let home = Home::new();
    let missing = home.0.join("missing-app-server");
    let output = home
        .command()
        .args(["--server", missing.to_str().unwrap(), "exec", "-p", "hi"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("--server must name a standalone dim-app-server binary"),
        "{error}"
    );
    assert!(error.contains("does not exist"), "{error}");
}
