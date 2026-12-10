use dim_agent_runtime::{opening_advanced, wait_active};
use rutis::host::CtxHost;
use rutis::{Ctx, Plugin};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

struct Progressing {
    steps: usize,
    gap: Duration,
    reports: bool,
}
impl Plugin for Progressing {
    type Deps = ();
    fn name(&self) -> &str {
        "opening.progressing"
    }
    async fn apply(&self, ctx: &Ctx, (): Self::Deps) -> rutis::Result {
        for _ in 0..self.steps {
            tokio::time::sleep(self.gap).await;
            if self.reports {
                opening_advanced(ctx);
            }
        }
        Ok(())
    }
}

async fn opened(reports: bool) -> dim_agent_runtime::Result<()> {
    let root = Ctx::root().unwrap();
    let view = root.plugin(Progressing {
        steps: 6,
        gap: Duration::from_millis(60),
        reports,
    });
    if !reports {
        root.plugin(Progressing {
            steps: 6,
            gap: Duration::from_millis(60),
            reports: true,
        });
    }
    let result = wait_active(
        &root,
        std::slice::from_ref(&view),
        Duration::from_millis(300),
        &CancellationToken::new(),
    )
    .await;
    root.shutdown().await.unwrap();
    result
}

#[tokio::test]
async fn an_opening_that_reports_progress_outlives_its_interval() {
    opened(true)
        .await
        .expect("reported progress renews the interval");
}

#[tokio::test]
async fn progress_in_a_sibling_does_not_renew_an_opening() {
    let error = opened(false)
        .await
        .expect_err("an inactive opening must time out");
    assert!(error.to_string().contains("timed out"), "{error}");
}
