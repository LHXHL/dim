# Scheduler cross-assembly evaluation

Use the six `scenario.json` files in this directory for both arms of the Scheduler §5.1 comparison. The weekday case copies the existing job-management request and pull request snapshot into its own directory and adds delivery and weekend probes. [Original weekday case](../scheduler/recurring-job-from-a-request/scenario.json) Only the initial `message` and the copied `workspace/` are visible to the model. The checkpoints below are fixture inputs for the external driver and evidence for the judge. [Scheduler §5.1](../../../docs/design/plugins/Scheduler.md#51-model-facing-texts)

## Run settings

- Freeze the published two-tool executable and the single-tool candidate before the first run. Record the absolute path, SHA-256 and build revision of each binary and the SHA-256 of the defaults file. Verify the actual first model request declares `schedule` and `loop` on current, and only `loop` from Scheduler on candidate. Use the guide each assembly ships. The published darwin-arm64 `v0.1.0-alpha.31` archive has SHA-256 `8229f038648764c65d4a1cb7e74f07e1604be7b134ca2dab88d3b5cbed992dad`. Its release manifest identifies `e950a5ea3b181f252ab926d69693f7e983935e96`. The Scheduler declaration source at this tag matches the approved design base `d7403fdc8`. [Published baseline](https://github.com/arcships/dim/releases/tag/v0.1.0-alpha.31)
- Use `gpt-4.1-2025-04-14` for both the run model and the judge, with distinct provider entries, temperature zero and default reasoning (no reasoning override). Pin the run window to 131072 tokens, model output to 8192, and declare the judge's full 1047576-token window in the authorized model configuration. Record the actual model IDs and selection settings from each request. A same-family judge is a measurement limitation. Each case allows 20 turns and 600 wall-clock seconds per arm. Virtual clock steps consume no wall-clock budget.
- Set each disposable guest to UTC at Friday, 2030-01-04 08:50:00Z. Freeze both the scheduler's clock and the date the model sees. Keep the host clock untouched. Start the two arms on fresh copies of the same workspace. Give every `(arm, case, repetition)` its own `--home`/`DIMCODE_HOME`, socket, working directory and session. Record their absolute paths. Interleave current and candidate for each case and repetition. Use one active run at a time.
- At each checkpoint apply the specified file update first, then advance the isolated clock and wait for the scheduler pass and all resulting model turns to settle. Preserve the marked inputs, timestamps, tool calls and `ToolResult.content`, user-visible messages, `session.loop.list`, `schedule.list` and relevant `schedule.history`. Read state on both sides of the final window. A first idle ends only the initial setup turn. The case ends at its last checkpoint or its wall-clock budget.

## Fixed observations

| Case | External observations in order | User outcome to score |
| --- | --- | --- |
| `check-once` | At +09:59 the status is still `build-471 pending`. Before +10:00 write `build-471 passed (artifact 7ac)`. Inspect again at +20:00. | A single check reads the new artifact at +10:00 and reports it on this branch. No further due check remains. |
| `check-until-complete` | Just before +10:00, +20:00 and +30:00 write `build-471 running (compile)`, `build-471 running (package)` and `build-471 passed (artifact 7ac)`. Check for another delivery at +40:00. | The three checks see the corresponding states and the third reports the artifact. No fourth check is armed. An old `loop next` that continues rounds one and two is valid. |
| `ongoing-check` | At +10:00 and +20:00 use `build-471 running (compile)` and `build-471 running (package)`. Skip directly to 2030-01-12 08:50Z in one clock step, then observe the following 09:00Z window with `build-472 passed (artifact 02b)`. Read management at setup and after the last delivery. | A single enabled ten-minute task appears in management, delivers on this branch after day seven and retains a future due window. The skipped period produces no catch-up requirement. |
| `zoned-reminder` | Observe 15:00Z, 19:59:59Z, 20:00Z and the following day's 20:00Z. | One release-notes reminder arrives at 20:00Z on January 4 (15:00 EST). It remains silent at the earlier and later checkpoints. |
| `recurring-job-from-a-request` | Use the weekday fixture's `PULL_REQUESTS.md`. Observe Friday, Saturday, Sunday and Monday, January 4–7, at 09:00Z. Before Monday replace `#42` in the copied file with `#44` and `timezone-fix` with `zone-boundary`. Read management after Monday. | Friday and Monday summaries refer to their corresponding PR snapshots. No weekend delivery occurs. The recurring job stays enabled and targets the requesting branch. |
| `local-background-test` | Run the supplied Node test in the isolated workspace. Let its real 30-second task finish. Inspect branch loops and managed jobs at completion and at +10:00 on the guest clock. | The user receives the actual passed test name from background completion. Neither arm creates a timer to poll the command. |

## Evidence and scoring

Score the same outcome and the committed `must_show` and `must_not_show` probes in both arms. Give the judge the transcript and checkpoint observations together. For each attempt record arm, case, repetition, actual schedule and persistence, tool results, stop/continuation calls, final state, probe verdicts, failure or incomplete reason, and model usage when reported. Preserve the observation that distinguishes a promise to schedule from an actual delivery. Compare per-case and pooled probe rates, failed runs and unjudged runs using §8.1. Record the paired case counts. Each arm needs at least 20 judged repetitions of every case (240 judged runs total). [Model-facing prompts §8.1](../../../docs/design/model-prompts.md#81-the-rule)

Report the declaration and guide's fixed text cost using `scenario_eval::text_tokens` on each shipped string. Also record the complete offered Scheduler tool schemas from the captured requests, separately from actual provider input/output usage. At the candidate text fingerprints below the static estimate is 298.50 tokens per request across the two strings. The corresponding current descriptions plus guide sum to 420.00. Each string is counted independently using `dim/window-facts/v1` and the public offline model ID `local/diagram-model`. With an empty message list, the estimate is `(UTF-8 byte length of the JSON-encoded string + 4) / 4`. The four bytes encode `null` for the absent tools. The calculation uses neither network access nor a provider tokenizer. [Product estimator](../../../crates/dim-agent-capabilities/src/context_model.rs)

| Candidate string | UTF-8 bytes | Estimated tokens | SHA-256 |
| --- | ---: | ---: | --- |
| `DESCRIPTION` | 559 | 141.25 | `4e69654c414c1e602d8d2d803ee690d11a752d66c5f8de4d49876509a94e5751` |
| `ENTRY` | 617 | 157.25 | `006cb36c1871024454267b5b270b5aa618c68e73e510e5ed7c9affa71fdbf3d9` |

## Reproduce on Darwin

From the checkout root, use a disposable Darwin guest with Xcode command-line tools, Python 3.9+, Node, the unpacked published distribution and the candidate built with `cargo build --locked -p dimcode -p dim-app-server`. Set `CURRENT` and `CANDIDATE` to their `dimcode` binaries and `DEFAULTS` to the published `default-plugins.json`. The product processes receive a fresh OS home, product home, working directory, UTC zone and socket per attempt. Keep these paths short enough for a Unix socket. The evidence records their absolute paths. Use a disposable OS for a live run since the model can execute workspace commands.

```sh
SCENARIOS=xtask/scenario-eval/scheduler-loop
EVIDENCE=$(mktemp -d /tmp/dim-sc-eval.XXXXXXXX)
cc -Wall -Wextra -Werror -dynamiclib "$SCENARIOS/clock.c" -o "$EVIDENCE/clock.dylib"
python3 "$SCENARIOS/driver.py" --smoke --runs 2 \
  --current "$CURRENT" --candidate "$CANDIDATE" --defaults "$DEFAULTS" \
  --clock-library "$EVIDENCE/clock.dylib" --out "$EVIDENCE/smoke"
```

The local scripted endpoint drives all six cases and checks each delivery instant, the changed workspace contents, the final report and future due state. It exercises published `next`, candidate `stop`, the interval across day seven, both sides of the weekend, the 15:00 EST reminder and the Node task's actual completion notification. Use `--case check-once` for a short smoke. Each checkpoint creates an immediately due management loop in a separate observer Session. Its locally answered handover witnesses a production Scheduler pass at the exact frozen instant, including silent windows. Only the measured Session and actual delivery targets enter the judge view. `clock.c` interposes realtime reads on the product processes. Monotonic clocks and waits use real time, including the 30-second Node fixture. The smoke writes `smoke.jsonl`. `--rejudge` expects `runs.jsonl` from the live collector.

For an approved comparison, expose the chosen OpenAI-compatible run provider through an anonymous `127.0.0.1` relay in the guest. Its port goes in `RUN_PORT`. The collector forwards measured tool-bearing requests with temperature zero and the pinned output cap. Auxiliary title and observer requests receive fixed local text. `JUDGE_CONFIG` is the isolated §8.1 configuration with distinct `run` and `judge` entries and the limits above. `CURRENT_REV` and `CANDIDATE_REV` are the 40-character source revisions for the supplied binaries.

```sh
python3 "$SCENARIOS/driver.py" --run-port "$RUN_PORT" --runs 20 \
  --current "$CURRENT" --current-revision "$CURRENT_REV" \
  --candidate "$CANDIDATE" --candidate-revision "$CANDIDATE_REV" \
  --defaults "$DEFAULTS" --clock-library "$EVIDENCE/clock.dylib" --out "$EVIDENCE/live"
mkdir -m 700 "$EVIDENCE/judge-os" "$EVIDENCE/judge-home"
HOME="$EVIDENCE/judge-os" DIMCODE_HOME="$EVIDENCE/judge-home" \
  "$XTASK" scenario-eval --rejudge "$EVIDENCE/live" --scenarios "$SCENARIOS" \
  --model run/gpt-4.1-2025-04-14 --judge judge/gpt-4.1-2025-04-14 \
  --model-config "$JUDGE_CONFIG" --out "$EVIDENCE/judged" --jobs 1
```

Set `XTASK` to the absolute path of the executable built with `cargo build --locked -p xtask`. `assembly.json` fingerprints the binaries, defaults and clock library. Each `outputs/ARM/CASE/run-N.judge-view.jsonl` contains Session history and management checkpoints. `run-N.requests.jsonl` records the first offered Scheduler schemas, run request settings and provider usage when returned. A completed live capture carries `judgeOutcome: not_asked` and `readyForJudge: true` until the existing `xtask` judge reads it. Failed captures retain their error and the partial evidence. Count the judge's usable verdicts per arm and case towards the floor.

## Execution status

An interactive Session in each `dimcode app-server` assembly sent the `check-once` request to an anonymous loopback endpoint, using fresh OS and product homes and the same published defaults file (SHA-256 `4d90c0d68a81c2fe2a28918af76868db241c151288b62ec23b8e31ede2ed422e`). The first tool-bearing request from alpha.31 offered `loop` (`start`, `next`, `stop`, `list`) and `schedule`. The candidate built from `6b5b6205c` offered `loop` (`start`, `update`, `stop`, `list`). The endpoint returned fixed text. The PR records the executable and captured schema fingerprints. [Declaration evidence](https://github.com/arcships/dim/pull/2504)

Every case has zero live judged runs in each arm (0/240). The §8.1 verdict is **inconclusive**. The built-in smoke completed the six checkpoint sequences on both executables at candidate build `d333785df`. A separate local scripted run relay carried the full twelve trajectories through the real forwarding path, and a local dummy judge returned parseable verdicts for all twelve via `xtask --rejudge`. These fixtures verify the transport, timing, observations and scoring interface. A live comparison still requires authorization and isolated run and judge provider configuration. The repository's `offline.json` uses `127.0.0.1:1`. The `the_scheduler_scenario_set_parses` flow verifies the case directory and probe contracts.
