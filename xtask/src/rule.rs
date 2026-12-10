pub(crate) const DELTA: f64 = 0.05;
pub(crate) const ALPHA: f64 = 0.10;
pub(crate) const FLOOR: u64 = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub outcome: u64,
    pub total: u64,
}
impl Counts {
    pub(crate) fn new(outcome: u64, total: u64) -> Self {
        debug_assert!(outcome <= total, "{outcome} of {total}");
        Self { outcome, total }
    }
    pub(crate) fn rate(&self) -> Option<f64> {
        (self.total > 0).then(|| self.outcome as f64 / self.total as f64)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Worse {
    Lower,
    Higher,
}

#[derive(Clone, Debug)]
pub(crate) struct Comparison {
    pub name: String,
    pub worse: Worse,
    pub current: Counts,
    pub candidate: Counts,
}

#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub name: String,
    pub worse: Worse,
    pub current: Counts,
    pub candidate: Counts,
    pub loss: Option<f64>,
    pub p: f64,
    pub threshold: f64,
    pub rejected: bool,
}
impl Row {
    fn of(comparison: &Comparison) -> Self {
        let (current, candidate) = (comparison.current, comparison.candidate);
        let loss = match (current.rate(), candidate.rate()) {
            (Some(current), Some(candidate)) => Some(match comparison.worse {
                Worse::Lower => current - candidate,
                Worse::Higher => candidate - current,
            }),
            _ => None,
        };
        let p = if loss.is_some() && exceeds_delta(comparison) {
            match comparison.worse {
                Worse::Lower => mid_p(candidate, current),
                Worse::Higher => mid_p(current, candidate),
            }
        } else {
            1.
        };
        Self {
            name: comparison.name.clone(),
            worse: comparison.worse,
            current,
            candidate,
            loss,
            p,
            threshold: 0.,
            rejected: false,
        }
    }
    pub(crate) fn line(&self) -> String {
        let cell = |counts: Counts| match counts.rate() {
            Some(rate) => format!("{}/{} ({rate:.3})", counts.outcome, counts.total),
            None => "–".to_owned(),
        };
        let loss = self
            .loss
            .map_or_else(|| "–".to_owned(), |loss| format!("{loss:.3}"));
        format!(
            "| {} | {} | {} | {loss} | {} | {:.4} | {} |",
            self.name,
            cell(self.current),
            cell(self.candidate),
            probability(self.p),
            self.threshold,
            if self.rejected { "yes" } else { "no" },
        )
    }
}

pub(crate) const COMPARISON_HEADER: &str = "| comparison | current | candidate | loss | p | Holm threshold | rejected |\n| --- | --- | --- | --- | --- | --- | --- |\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Pass,
    Fail,
    Inconclusive,
}

#[derive(Clone, Debug)]
pub(crate) struct Rule {
    pub rows: Vec<Row>,
    pub verdict: Verdict,
}

pub(crate) fn judge(comparisons: &[Comparison], min_judged: u64) -> Rule {
    let mut rows: Vec<Row> = comparisons.iter().map(Row::of).collect();
    holm(&mut rows);
    let incomplete = rows.iter().any(|row| row.loss.is_none());
    let verdict = if rows.iter().any(|row| row.rejected) {
        Verdict::Fail
    } else if min_judged >= FLOOR && !incomplete {
        Verdict::Pass
    } else {
        Verdict::Inconclusive
    };
    Rule { rows, verdict }
}

pub(crate) fn verdict_line(rule: &Rule, min_judged: u64, case: &str, subject: &str) -> String {
    match rule.verdict {
        Verdict::Fail => {
            let rejected: Vec<String> = rule
                .rows
                .iter()
                .filter(|row| row.rejected)
                .map(|row| {
                    format!(
                        "{} {} from {:.3} to {:.3} (loss {}, p {}, Holm threshold {:.4})",
                        row.name,
                        match row.worse {
                            Worse::Lower => "falls",
                            Worse::Higher => "rises",
                        },
                        row.current.rate().unwrap_or(0.),
                        row.candidate.rate().unwrap_or(0.),
                        row.loss
                            .map_or_else(|| "–".to_owned(), |loss| format!("{loss:.3}")),
                        probability(row.p),
                        row.threshold,
                    )
                })
                .collect();
            format!("{subject} fails: {}.", rejected.join("; "))
        }
        Verdict::Pass => format!(
            "{subject} passes: no comparison is a regression, and every arm has at least {FLOOR} judged runs of every {case}."
        ),
        Verdict::Inconclusive => {
            let mut reasons: Vec<String> = rule
                .rows
                .iter()
                .filter(|row| row.loss.is_none())
                .map(|row| format!("{} has no counted run in an arm", row.name))
                .collect();
            if min_judged < FLOOR {
                reasons.push(format!(
                    "the fewest judged runs on a {case} are {min_judged}, under the floor of {FLOOR}"
                ));
            }
            format!(
                "{subject} is inconclusive: no comparison is a regression, but {}.",
                reasons.join(", and ")
            )
        }
    }
}

fn exceeds_delta(comparison: &Comparison) -> bool {
    let (a, an, b, bn) = match comparison.worse {
        Worse::Lower => (
            comparison.current.outcome,
            comparison.current.total,
            comparison.candidate.outcome,
            comparison.candidate.total,
        ),
        Worse::Higher => (
            comparison.candidate.outcome,
            comparison.candidate.total,
            comparison.current.outcome,
            comparison.current.total,
        ),
    };
    20 * a * bn > 20 * b * an + an * bn
}

fn holm(rows: &mut [Row]) {
    let m = rows.len();
    let mut order: Vec<usize> = (0..m).collect();
    order.sort_by(|&a, &b| rows[a].p.total_cmp(&rows[b].p));
    let mut stopped = false;
    for (rank, index) in order.into_iter().enumerate() {
        rows[index].threshold = ALPHA / (m - rank) as f64;
        rows[index].rejected = !stopped && rows[index].p <= rows[index].threshold;
        stopped |= !rows[index].rejected;
    }
}

fn mid_p(low: Counts, high: Counts) -> f64 {
    let draws = low.total;
    let population = low.total + high.total;
    let successes = low.outcome + high.outcome;
    let observed = low.outcome;
    let log_factorial = log_factorials(population);
    let choose = |n: u64, k: u64| {
        log_factorial[n as usize] - log_factorial[k as usize] - log_factorial[(n - k) as usize]
    };
    let probability = |x: u64| {
        let log = choose(successes, x) + choose(population - successes, draws - x)
            - choose(population, draws);
        log.exp()
    };
    let lowest = draws.saturating_sub(population - successes);
    let mut p = 0.5 * probability(observed);
    for x in lowest..observed {
        p += probability(x);
    }
    p.min(1.)
}

fn log_factorials(n: u64) -> Vec<f64> {
    let mut table = Vec::with_capacity(n as usize + 1);
    table.push(0.);
    for i in 1..=n {
        table.push(table[(i - 1) as usize] + (i as f64).ln());
    }
    table
}

pub(crate) fn probability(p: f64) -> String {
    if p >= 1. {
        "1".to_owned()
    } else if p >= 0.0001 {
        format!("{p:.4}")
    } else {
        format!("{p:.2e}")
    }
}

#[cfg(all(test, feature = "eval-tests"))]
mod tests {
    use super::*;

    fn comparison(
        name: &str,
        worse: Worse,
        current: (u64, u64),
        candidate: (u64, u64),
    ) -> Comparison {
        Comparison {
            name: name.into(),
            worse,
            current: Counts::new(current.0, current.1),
            candidate: Counts::new(candidate.0, candidate.1),
        }
    }
    fn row(name: &str, p: f64) -> Row {
        Row {
            name: name.into(),
            worse: Worse::Lower,
            current: Counts::new(1, 2),
            candidate: Counts::new(1, 2),
            loss: Some(0.),
            p,
            threshold: 0.,
            rejected: false,
        }
    }
    fn close(left: f64, right: f64) -> bool {
        (left - right).abs() < 1e-9
    }

    #[test]
    fn the_mid_p_values_match_the_exact_references() {
        for (low, high, numerator, denominator) in [
            (Counts::new(4, 10), Counts::new(9, 10), 39., 2584.),
            (
                Counts::new(24, 40),
                Counts::new(30, 40),
                56364741159.,
                691135163467.,
            ),
            (Counts::new(8, 20), Counts::new(16, 20), 637., 99789.),
            (
                Counts::new(2, 100),
                Counts::new(12, 100),
                1676724311.,
                589617197112.,
            ),
            (
                Counts::new(1, 150),
                Counts::new(10, 150),
                644041.,
                231403782.,
            ),
            (
                Counts::new(2, 200),
                Counts::new(14, 200),
                10835633988.,
                11064526330991.,
            ),
        ] {
            let expected = numerator / denominator;
            let p = mid_p(low, high);
            assert!(
                close(p, expected),
                "mid_p({}/{} against {}/{}) is {p}, not {expected} ({numerator}/{denominator})",
                low.outcome,
                low.total,
                high.outcome,
                high.total,
            );
        }
    }

    #[test]
    fn holm_applies_the_ordered_thresholds() {
        let mut rows = [row("a", 0.001), row("b", 0.06), row("c", 0.07)];
        holm(&mut rows);
        assert_eq!(rows[0].threshold, 0.1 / 3.);
        assert_eq!(rows[1].threshold, 0.1 / 2.);
        assert_eq!(rows[2].threshold, 0.1 / 1.);
        assert!(rows[0].rejected, "0.001 is under 0.10/3");
        assert!(!rows[1].rejected, "0.06 is over 0.10/2");
        assert!(
            !rows[2].rejected,
            "0.07 is under 0.10, but the step-down already stopped"
        );
        let mut rows = [row("a", 0.001), row("b", 0.02)];
        holm(&mut rows);
        assert!(rows.iter().all(|row| row.rejected), "both clear their rank");
    }

    #[test]
    fn a_loss_at_or_under_delta_never_rejects() {
        for (current, candidate) in [(20, 19), (40, 38), (20, 20)] {
            let rule = judge(
                &[comparison(
                    "probe",
                    Worse::Lower,
                    (current, current),
                    (candidate, current),
                )],
                20,
            );
            let row = &rule.rows[0];
            assert_eq!(row.p, 1., "{candidate}/{current}");
            assert!(!row.rejected, "{candidate}/{current}");
            assert_eq!(rule.verdict, Verdict::Pass, "{candidate}/{current}");
        }
        let rule = judge(&[comparison("probe", Worse::Lower, (20, 20), (18, 20))], 20);
        assert!(rule.rows[0].p < 0.2, "{}", rule.rows[0].p);
        assert_eq!(rule.verdict, Verdict::Pass, "the loss is δ plus noise");
        let rule = judge(&[comparison("probe", Worse::Lower, (20, 20), (12, 20))], 20);
        assert!(rule.rows[0].p < 0.01, "{}", rule.rows[0].p);
        assert_eq!(rule.verdict, Verdict::Fail);
    }

    #[test]
    fn the_verdict_is_three_valued() {
        let identical = [comparison("probe", Worse::Lower, (20, 20), (20, 20))];
        assert_eq!(judge(&identical, 20).verdict, Verdict::Pass);
        assert_eq!(judge(&identical, 19).verdict, Verdict::Inconclusive);
        let planted = [comparison("probe", Worse::Lower, (20, 20), (10, 20))];
        let rule = judge(&planted, 10);
        assert_eq!(rule.verdict, Verdict::Fail);
        assert!(rule.rows[0].rejected);
        let line = verdict_line(&rule, 10, "scenario", "candidate");
        assert!(
            line.starts_with("candidate fails: probe falls from 1.000 to 0.500"),
            "{line}"
        );
        let line = verdict_line(&judge(&identical, 19), 19, "scenario", "candidate");
        assert!(
            line.contains("the fewest judged runs on a scenario are 19"),
            "{line}"
        );
    }

    #[test]
    fn a_higher_rate_that_rises_rejects() {
        let rule = judge(
            &[comparison("violations", Worse::Higher, (1, 40), (12, 40))],
            40,
        );
        let row = &rule.rows[0];
        assert!(close(row.loss.unwrap(), 11. / 40.), "{:?}", row.loss);
        assert!(row.p < 0.01, "{}", row.p);
        assert!(row.rejected);
        let line = verdict_line(&rule, 40, "scenario", "candidate");
        assert!(
            line.contains("violations rises from 0.025 to 0.300"),
            "{line}"
        );
        let rule = judge(
            &[comparison("violations", Worse::Higher, (12, 40), (1, 40))],
            40,
        );
        assert_eq!(rule.rows[0].p, 1.);
        assert_eq!(rule.verdict, Verdict::Pass);
    }

    #[test]
    fn a_comparison_without_counts_makes_the_verdict_inconclusive() {
        let rule = judge(&[comparison("empty", Worse::Lower, (0, 0), (0, 0))], 20);
        assert_eq!(rule.rows[0].loss, None);
        assert_eq!(rule.rows[0].p, 1.);
        assert_eq!(rule.verdict, Verdict::Inconclusive);
        let line = verdict_line(&rule, 20, "scenario", "candidate");
        assert!(
            line.contains("empty has no counted run in an arm"),
            "{line}"
        );
        let rule = judge(&[comparison("empty", Worse::Lower, (0, 0), (0, 0))], 0);
        assert!(
            verdict_line(&rule, 0, "scenario", "candidate")
                .contains("empty has no counted run in an arm, and the fewest judged runs"),
            "both reasons are named"
        );
        let rule = judge(
            &[comparison("one-sided", Worse::Lower, (20, 20), (0, 0))],
            20,
        );
        assert_eq!(rule.rows[0].loss, None);
        assert_eq!(rule.verdict, Verdict::Inconclusive);
    }
}
