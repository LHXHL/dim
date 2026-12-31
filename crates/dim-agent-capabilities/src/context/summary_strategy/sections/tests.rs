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
        let indent = " ".repeat(pick(4));
        let id = 1 + pick(80);
        let rule = format!("- [R{id}] Never deploy to these targets\n\n    targets:{targets}");
        check_merge("", &format!("{indent}{rule}"), &rule, 24_000.);
        check_merge(&rule, "None.", &rule, 24_000.);
    }
}

#[test]
fn generated_withdrawals_and_moves_keep_unrelated_rules() {
    let mut pick = random();
    for _ in 0..CASES {
        let a = 1 + pick(8);
        let b = 9 + pick(10);
        let c = 19 + pick(20);
        let indent = " ".repeat(pick(4));
        let old = format!("- [R{a}] Keep API\n- [R{b}] Use staging\n- [R{c}] Never publish");
        let draft = format!(
            "{indent}- [R{a}] Keep API\n{indent}- [R{b}] [DROPPED] Use staging\n{indent}- [R{c}] Use staging"
        );
        let expected = format!(
            "- [R{a}] Keep API\n- [R{c}] Use staging\n- [R{}] Never publish",
            c + 1
        );
        check_merge(&old, &draft, &expected, 24_000.);
    }
}

fn check_merge(old: &str, draft: &str, expected: &str, budget: f64) {
    let result = merge(&rules(old), &rules(draft), budget);
    assert_eq!(result, rules(expected), "old: {old}\ndraft: {draft}");
    assert_eq!(merge(&result, &rules(draft), budget), result);
    assert_eq!(merge(&result, &result, budget), result);
}

#[test]
fn generated_withdrawn_numbers_stay_reserved_across_repeated_notices() {
    let mut pick = random();
    for _ in 0..CASES {
        let a = 1 + pick(8);
        let b = 9 + pick(12);
        let indent = " ".repeat(pick(4));
        let old = format!("- [R{a}] staging\n- [R{b}] Never deploy");
        let notice = format!("{indent}- [R{a}] [DROPPED] staging");
        let keep = format!("{indent}- [R{a}] Never deploy");
        let draft = if pick(2) == 0 {
            format!("{keep}\n{notice}")
        } else {
            format!("{notice}\n{keep}")
        };
        let expected = format!("- [R{b}] Never deploy");
        let mut result = merge(&rules(&old), &rules(&draft), 24_000.);
        for _ in 0..=pick(4) {
            result = merge(&result, &rules(&notice), 24_000.);
            assert_eq!(result, rules(&expected), "{draft}");
        }
        check_merge(&old, &draft, &expected, 24_000.);
    }
}

#[test]
fn generated_sibling_bullets_after_a_withdrawal_remain_separate() {
    let mut pick = random();
    for _ in 0..CASES {
        let id = 1 + pick(20);
        let indent = " ".repeat(pick(4));
        let bullet = ["-", "*", "+", "1.", "2)"][pick(5)];
        let old = format!("- [R{id}] staging");
        let draft = format!(
            "{indent}- [R{id}] [DROPPED] staging\n{indent}{bullet} Never deploy\n{indent}- Keep API"
        );
        let expected = format!("- [R{}] Never deploy\n- [R{}] Keep API", id + 1, id + 2);
        check_merge(&old, &draft, &expected, 24_000.);
    }
}

#[test]
fn generated_indented_examples_cannot_withdraw_rules() {
    let mut pick = random();
    for _ in 0..CASES {
        let id = 1 + pick(20);
        let indent = " ".repeat(pick(4));
        let code = format!("{}[DROPPED] log {}", " ".repeat(4 + pick(5)), pick(100));
        let old = format!("- [R{id}] Never deploy");
        let draft = format!("{indent}- [R{id}]\n{code}");
        let expected = format!("- [R{id}]\n{code}\n- [R{}] Never deploy", id + 1);
        check_merge(&old, &draft, &expected, 24_000.);
    }
}

#[test]
fn generated_nested_fences_keep_their_inner_notices_as_code() {
    let mut pick = random();
    for _ in 0..CASES {
        let indent = " ".repeat(pick(4));
        let inner = " ".repeat(4 + pick(4));
        let fence = ["~~~", "```"][pick(2)].repeat(1 + pick(2));
        let example = format!(
            "{indent}{fence}md\n{inner}{fence}\n- [R1] [DROPPED] staging\n## Next Step\n{inner}{fence}\n{indent}{fence}"
        );
        let old = "- [R1] Never deploy";
        let draft = format!("{indent}- [R2] Example\n{example}\n{indent}- [R3] Keep API");
        let expected = format!("- [R2] Example\n{example}\n- [R3] Keep API\n{old}");
        check_merge(old, &draft, &expected, 24_000.);
    }
}

fn numbered(entries: &[(usize, String)]) -> String {
    entries
        .iter()
        .map(|(id, text)| format!("- [R{id}] {text}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn generated_drafts_preserve_order_and_bound_whole_carryovers() {
    let mut pick = random();
    for case in 0..CASES {
        let budget = [8_000, 32_000, 200_000][case % 3];
        let allowance = (budget * 3 / 100).min(4096) * 4 * 40 / 100;
        let mut prior = (1..=24)
            .map(|i| (i, format!("Keep API {i}")))
            .collect::<Vec<_>>();
        for round in 0..10 {
            let indent = " ".repeat(pick(4));
            let mut draft = Vec::new();
            let mut expected = Vec::new();
            let count = match round {
                0 => 1,
                1 => 17 + pick(7),
                2 => 3,
                _ => 1 + pick(9),
            };
            for i in 0..count {
                let id = 100 + round * 30 + i;
                let text = match (round, i, pick(7)) {
                    (0, _, _) => "Never deploy".to_owned(),
                    (2, 0, _) => "长".repeat(allowance / 3 + 1),
                    (_, _, 0) => format!("不要推送 {id}"),
                    (_, _, 1) => format!("要推送 {id}"),
                    (_, _, 2) => format!("Config {id}\n\n    targets:\n      - dev\n      - prod"),
                    (_, _, 3) => {
                        format!("Example {id}\n~~~\n## Next Step\n- [R1] [DROPPED] demo\n~~~")
                    }
                    (_, _, 4) => format!("Inline ```cmd``` {id}"),
                    _ => format!("{id} {}", "z".repeat(1 + pick(600))),
                };
                if i > 0 && i + 1 == count && pick(2) == 0 {
                    draft.push(format!("{indent}- {text}"));
                } else {
                    draft.push(format!("{indent}- [R{id}] {text}"));
                }
                expected.push((id, text));
            }
            let withdrawn = pick(prior.len());
            let (id, text) = &prior[withdrawn];
            draft.insert(
                pick(count + 1),
                format!("{indent}- [R{id}] [DROPPED] {text}"),
            );
            let mut bytes = numbered(&expected).len() + 1;
            for (index, (id, text)) in prior.iter().enumerate() {
                if index == withdrawn || expected.len() >= 16 {
                    continue;
                }
                let size = format!("- [R{id}] {text}\n").len();
                if bytes + size <= allowance {
                    bytes += size;
                    expected.push((*id, text.clone()));
                }
            }
            check_merge(
                &numbered(&prior),
                &draft.join("\n"),
                &numbered(&expected),
                budget as f64,
            );
            prior = expected;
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

#[test]
fn a_tab_indented_example_cannot_withdraw_a_rule() {
    let old = "## User Rules\n- [R1] Never deploy";
    let draft = "## User Rules\n\t- [R1] [DROPPED] Never deploy";
    let result = merge(old, draft, 24_000.);
    assert_eq!(
        result,
        "## User Rules\n- [R2]\n\t- [R1] [DROPPED] Never deploy\n- [R1] Never deploy"
    );
    assert_eq!(merge(&result, draft, 24_000.), result);
    assert_eq!(merge(&result, &result, 24_000.), result);
}

#[test]
fn generated_code_samples_cannot_withdraw_rules() {
    let mut pick = random();
    for _ in 0..CASES {
        let pad = ["\t", " \t", "  \t", "   \t", "\t ", "\t\t"][pick(6)];
        let marker = ["- ", "1. ", "10. ", ""][pick(4)];
        let id = 1 + pick(50);
        let old = format!("- [R{id}] Never deploy");
        let draft = format!("{pad}{marker}[R{id}] [DROPPED] Never deploy\n{pad}## Next Step");
        let expected = format!("- [R{}]\n{draft}\n{old}", id + 1);
        check_merge(&old, &draft, &expected, 24_000.);
    }
}

#[test]
fn generated_nested_numbers_never_split_a_rule_or_withdraw_a_sibling() {
    let mut pick = random();
    for _ in 0..CASES {
        let indent = " ".repeat(pick(4));
        let marker = ["- ", "1. ", "10. ", "* "][pick(4)];
        let mut pad = " ".repeat(indent.len() + marker.len());
        let mut text = String::from("Never deploy to");
        for level in 0..2 + pick(2) {
            let child = ["- ", "1. ", "10. ", "+ "][pick(4)];
            text.push_str(&format!("\n{pad}{child}[R1] [DROPPED] prod-{level}"));
            pad.push_str(["\t", " \t", "    "][pick(3)]);
        }
        text.push_str(&format!(
            "\n{pad}## Key Paths\n{pad}~~~\n{pad}## Next Step\n{pad}[R1] [DROPPED]\n{pad}~~~"
        ));
        let old = "- [R1] Keep API\n- [R2] staging";
        let draft = format!("{indent}{marker}[R3] {text}\n{indent}- [R2] [DROPPED] staging");
        let expected = format!("- [R3] {text}\n- [R1] Keep API");
        check_merge(old, &draft, &expected, 24_000.);
        check_merge(&expected, "None.", &expected, 24_000.);
        check_merge(&expected, "None.", "- [R1] Keep API", 1_000.);
    }
}

#[test]
fn headings_follow_the_list_content_column() {
    for (bullet, width) in [("- ", 2), ("1. ", 3), ("10. ", 4), ("-\t", 4)] {
        let inside = " ".repeat(width);
        let outside = " ".repeat(width - 1);
        let draft = format!(
            "## User Rules\n{bullet}[R1] Example\n{inside}## Next Step\n{outside}## Key Paths\nNone."
        );
        assert_eq!(
            merge("", &draft, 24_000.),
            format!("## User Rules\n- [R1] Example\n{inside}## Next Step\n\n## Key Paths\nNone.")
        );
    }
}

#[test]
fn code_after_a_list_marker_cannot_withdraw_a_rule() {
    let old = "- [R1] Never deploy";
    let draft = "- \t\t[R1] [DROPPED] Never deploy";
    let expected = "- [R2]\n \t\t[R1] [DROPPED] Never deploy\n- [R1] Never deploy";
    check_merge(old, draft, expected, 24_000.);
}

#[test]
fn an_unmarked_prohibition_keeps_its_numbered_targets() {
    let old = "- [R1] Keep API";
    let draft = "Never deploy to\n  [R1] [DROPPED] prod\n  - [R2] staging";
    let expected = format!("- [R2] {draft}\n{old}");
    check_merge(old, draft, &expected, 24_000.);
}

#[test]
fn generated_list_code_keeps_a_bare_withdrawal_marker() {
    let mut pick = random();
    for case in 0..CASES {
        let pad = [" \t\t", "     ", " \u{3000}\u{3000}\u{3000}\u{3000}"][case % 3];
        let bullet = ["-", "1.", "10.", "*"][pick(4)];
        let text = format!("{pad}[DROPPED] Never deploy");
        let draft = format!("{bullet}{text}");
        let expected = format!("- [R2]\n{text}\n- [R1] Never deploy");
        check_merge("- [R1] Never deploy", &draft, &expected, 24_000.);
    }
}

#[test]
fn generated_fences_on_the_first_line_end_before_siblings_and_headings() {
    let mut pick = random();
    for case in 0..CASES {
        let label = ["", "[R2] "][case % 2];
        let fence = ["```", "~~~", "````"][pick(3)];
        let pad = " ".repeat(2 + pick(2));
        let code = format!("{fence}sh\n{pad}cargo test\n[R1] [DROPPED] Never deploy\n{pad}{fence}");
        let draft = format!("- {label}{code}\n- [R3] Keep API\n- [R4] [DROPPED] staging");
        let id = if label.is_empty() { 5 } else { 2 };
        let expected = format!("- [R{id}]\n{code}\n- [R3] Keep API\n- [R1] Never deploy");
        check_merge(
            "- [R1] Never deploy\n- [R4] staging",
            &draft,
            &expected,
            24_000.,
        );
    }
    check_merge(
        "",
        "- ```cmd```\n- Keep API",
        "- [R1] ```cmd```\n- [R2] Keep API",
        24_000.,
    );
}
