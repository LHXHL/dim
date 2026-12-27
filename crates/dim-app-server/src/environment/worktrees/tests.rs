use super::*;

#[cfg(unix)]
fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("dim-worktrees-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&path).unwrap();
    path
}

#[cfg(unix)]
#[tokio::test]
async fn content_that_appears_after_the_check_is_not_deleted() {
    let entry = scratch("late-content");
    std::fs::write(entry.join("late.txt"), "keep").unwrap();
    let error = remove_checked_entry(&entry, &[], false)
        .await
        .expect_err("a file present after the check must refuse the removal");
    assert!(
        matches!(&error, WorktreeError::InUse(message) if message.contains("not empty")),
        "{error:?}"
    );
    assert_eq!(
        std::fs::read_to_string(entry.join("late.txt")).unwrap(),
        "keep"
    );
    std::fs::remove_dir_all(&entry).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn a_swapped_task_directory_does_not_redirect_the_removal() {
    let base = scratch("swapped-entry");
    let entry = base.join("aaaaaa");
    let victim = base.join("victim");
    std::fs::create_dir_all(entry.join("repo")).unwrap();
    std::fs::create_dir_all(victim.join("repo")).unwrap();
    let children = vec![entry.join("repo")];
    std::fs::rename(&entry, base.join("moved")).unwrap();
    std::os::unix::fs::symlink(&victim, &entry).unwrap();
    let error = remove_checked_entry(&entry, &children, false)
        .await
        .expect_err("a redirected task directory must refuse the removal");
    assert!(
        matches!(&error, WorktreeError::InUse(message) if message.contains("not a plain directory")),
        "{error:?}"
    );
    assert!(victim.join("repo").is_dir());
    std::fs::remove_dir_all(&base).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn a_swapped_child_does_not_redirect_the_removal() {
    let base = scratch("swapped-child");
    let entry = base.join("aaaaaa");
    let victim = base.join("victim");
    std::fs::create_dir_all(&entry).unwrap();
    std::fs::create_dir_all(victim.join("repo")).unwrap();
    let children = vec![entry.join("repo")];
    std::os::unix::fs::symlink(victim.join("repo"), entry.join("repo")).unwrap();
    let error = remove_checked_entry(&entry, &children, false)
        .await
        .expect_err("a redirected child must refuse the removal");
    assert!(
        matches!(&error, WorktreeError::InUse(message) if message.contains("not a plain directory")),
        "{error:?}"
    );
    assert!(victim.join("repo").is_dir());
    assert!(entry.is_dir());
    std::fs::remove_dir_all(&base).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn content_that_appears_in_a_checked_child_is_not_deleted() {
    let entry = scratch("late-child");
    let child = entry.join("repo");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::write(child.join("late.txt"), "keep").unwrap();
    let error = remove_checked_entry(&entry, std::slice::from_ref(&child), false)
        .await
        .expect_err("content in a checked child must refuse the removal");
    assert!(matches!(&error, WorktreeError::InUse(_)), "{error:?}");
    assert_eq!(
        std::fs::read_to_string(child.join("late.txt")).unwrap(),
        "keep"
    );
    assert!(child.is_dir());
    std::fs::remove_dir_all(&entry).unwrap();
}

#[tokio::test]
async fn a_cancelled_root_lookup_reports_interruption_instead_of_falling_back() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = managed_root(
        async { Err::<PathBuf, _>(WorktreeError::Store("unavailable".into())) },
        &cancel,
    )
    .await;
    assert!(matches!(result, Err(WorktreeError::Interrupted(_))));
}

#[tokio::test]
async fn an_active_root_lookup_falls_back_when_the_root_is_unavailable() {
    let result = managed_root(
        async { Err::<PathBuf, _>(WorktreeError::Store("unavailable".into())) },
        &CancellationToken::new(),
    )
    .await;
    assert_eq!(result.unwrap(), None);
}

#[tokio::test]
async fn a_pending_root_lookup_is_abandoned_on_cancellation() {
    let cancel = CancellationToken::new();
    let later = cancel.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        later.cancel();
    });
    let result = managed_root(std::future::pending(), &cancel).await;
    assert!(matches!(result, Err(WorktreeError::Interrupted(_))));
}
