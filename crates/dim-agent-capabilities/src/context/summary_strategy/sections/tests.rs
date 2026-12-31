use super::*;

const CASES: usize = 256;

fn random() -> impl FnMut(usize) -> usize {
    let mut seed = 3565_u64;
    move |bound| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed >> 32) as usize % bound
    }
}

fn merge(old: &str, draft: &str, budget: f64) -> String {
    let mut sections = Sections::parse(draft);
    sections.carry(&Sections::parse(old), budget);
    sections.render()
}

fn rules(body: &str) -> String {
    format!(
        "## Current Task\nship\n\n## Next Step\ncheck\n\n## User Rules\n{body}\n\n## Key Paths\nNone.\n\n## Ruled-Out Approaches\nNone.\n\n## Completed Work\ntested"
    )
}

#[test]
fn generated_nested_targets_stay_with_the_prohibition() {
    let mut pick = random();
    for _ in 0..CASES {
        let count = 16 + pick(6);
        let targets = (1..=count)
            .map(|i| format!("\n      - prod-{i}"))
            .collect::<String>();
        let draft = rules(&format!(
            "- [R1] Never deploy to these targets\n\n    targets:{targets}"
        ));
        let mut old = String::new();
        for _ in 0..3 {
            old = merge(&old, &draft, 24_000.);
            assert!(old.contains("Never deploy"), "{old}");
            assert_eq!(old, draft);
        }
    }
}

#[test]
fn generated_withdrawals_and_moves_keep_unrelated_rules() {
    let mut pick = random();
    for _ in 0..CASES {
        let [a, b, c] = [[1, 2, 3], [3, 1, 2], [2, 3, 1]][pick(3)];
        let old = rules(&format!(
            "- [R{a}] Keep API\n- [R{b}] Use staging\n- [R{c}] Never publish"
        ));
        let draft = rules(&format!(
            "- [R{a}] Keep API\n- [R{b}] [DROPPED] Use staging\n- [R{c}] Use staging"
        ));
        let result = merge(&old, &draft, 24_000.);
        assert!(result.contains("Never publish"), "{result}");
        assert_eq!(result.matches("Use staging").count(), 1);
        assert_eq!(merge(&result, &draft, 24_000.), result);
    }
}

#[test]
fn generated_drafts_preserve_order_and_bound_whole_carryovers() {
    let mut pick = random();
    let long = "中".repeat(200);
    let atoms = [
        "不要推送",
        "要推送",
        "Keep API",
        "Use staging",
        "Never publish",
        "config:\n\n    targets:\n      - prod\n      - dev",
        "~~~\n## Next Step\n- [R1] [DROPPED] Never publish\n~~~",
        "Inline ```cmd```",
        &long,
    ];
    for _ in 0..CASES {
        let mut old = String::new();
        let mut prior = Vec::<&str>::new();
        for _ in 0..10 {
            let mut chosen = Vec::new();
            let mut draft = String::new();
            for _ in 0..=pick(4) {
                let body = atoms[pick(atoms.len())];
                if chosen.contains(&body) {
                    continue;
                }
                chosen.push(body);
                let label = match pick(5) {
                    0 => "- ".to_owned(),
                    id => format!("- [R{id}] "),
                };
                if !draft.is_empty() {
                    draft.push_str(if pick(2) == 0 {
                        "\n"
                    } else {
                        "\n## User Rules\n"
                    });
                }
                draft.push_str(&label);
                if body.starts_with("~~~") {
                    draft.push('\n');
                }
                draft.push_str(body);
            }
            let withdrawn = atoms[pick(5)];
            draft.push_str(&format!("\n- [DROPPED] {withdrawn}"));
            let draft = rules(&draft);
            let result = merge(&old, &draft, 32_000.);
            let parsed = Sections::parse(&result);
            assert!(parsed.missing().is_empty(), "{result}");
            let body = parsed.bodies[2].trim_end();
            assert!(body.len() <= 1536);
            let mut rest = body;
            let mut ids = std::collections::HashSet::new();
            let fresh = chosen.len();
            for &previous in &prior {
                if previous != withdrawn && !chosen.contains(&previous) {
                    chosen.push(previous);
                }
            }
            prior.clear();
            for (index, text) in chosen.into_iter().enumerate() {
                if index >= fresh
                    && (ids.len() >= 16 || body.len() - rest.len() + text.len() + 12 > 1536)
                    && !rest
                        .split_once(']')
                        .is_some_and(|(_, r)| r.trim_start().starts_with(text))
                {
                    continue;
                }
                let (label, tail) = rest.split_once(']').unwrap();
                let id: usize = label.strip_prefix("- [R").unwrap().parse().unwrap();
                assert!(id > 0 && ids.insert(id), "{result}");
                rest = tail
                    .trim_start()
                    .strip_prefix(text)
                    .unwrap_or_else(|| panic!("{text} missing from {result}"))
                    .trim_start();
                prior.push(text);
            }
            assert!(rest.is_empty() && prior.len() <= 16, "{result}");
            assert_eq!(merge(&result, &result, 32_000.), result);
            assert_eq!(merge(&result, &draft, 32_000.), result);
            old = result;
        }
    }
}

#[test]
fn repeated_withdrawal_cannot_reuse_an_unrelated_number() {
    let old = rules("- [R1] Keep API\n- [R2] staging");
    let notice = rules("- [R1] [DROPPED] staging");
    let kept = merge(&old, &notice, 24_000.);
    assert_eq!(kept, rules("- [R3] Keep API"));
    assert_eq!(merge(&kept, &notice, 24_000.), kept);
    assert_eq!(
        merge(&kept, &rules("- [R3] [dropped]"), 24_000.),
        rules("None.")
    );
}

#[test]
fn splits_and_merges_do_not_silently_withdraw_rules() {
    let old = rules("- [R1] Keep API\n- [R2] No push or tag\n- [R3] Must sign");
    let split = rules("- [R1] Keep API\n- [R2] No push\n- [R3] No tag");
    let all = merge(&old, &split, 24_000.);
    assert_eq!(
        all,
        rules(
            "- [R1] Keep API\n- [R2] No push\n- [R3] No tag\n- [R4] No push or tag\n- [R5] Must sign"
        )
    );
    let merged = merge(&all, &old, 24_000.);
    assert_eq!(
        merged,
        rules(
            "- [R1] Keep API\n- [R2] No push or tag\n- [R3] Must sign\n- [R6] No push\n- [R7] No tag"
        )
    );
}

#[test]
fn a_numbered_withdrawal_needs_the_original_when_the_draft_moves_old_text() {
    let old = rules("1. [R1] API\n2) [R2] staging\n+ [R3] local");
    let new = rules("* [R1] API\n- [R2] local\n- [R3] [DROPPED] replaced");
    assert_eq!(
        merge(&old, &new, 24_000.),
        rules("- [R1] API\n- [R2] local\n- [R4] staging")
    );
}

#[test]
fn a_code_only_rule_keeps_its_fence_and_the_following_sections() {
    let draft = rules("~~~\n## Next Step\n- [R2] [DROPPED] API\n~~~\n```cmd```");
    let result = merge("", &draft, 24_000.);
    assert_eq!(
        result,
        rules("- [R1]\n~~~\n## Next Step\n- [R2] [DROPPED] API\n~~~\n```cmd```")
    );
    assert_eq!(merge(&result, &result, 24_000.), result);
    let open = "## User Rules\n- [R2] config\n````rust\n## Completed Work\n```";
    let closed = merge("", open, 24_000.);
    assert_eq!(closed, format!("{open}\n````"));
    assert_eq!(
        merge(&closed, &rules("None."), 24_000.),
        rules("- [R2] config\n````rust\n## Completed Work\n```\n````")
    );
}

#[test]
fn oversized_old_examples_are_skipped_whole_and_leave_room_for_shorter_items() {
    let example = format!("config\n~~~\n{}\n~~~", "y".repeat(600));
    let old = rules(&format!("- [R1] {example}\n- [R2] Never push"));
    assert_eq!(merge("", &old, 800.), old);
    assert_eq!(
        merge(&old, &rules("- [R3] API"), 800.),
        rules("- [R3] API\n- [R2] Never push")
    );
}
