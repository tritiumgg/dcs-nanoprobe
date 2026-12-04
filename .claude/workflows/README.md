# Review workflow

`review-round.js` is a Claude Code workflow that reviews a finished step before it is
committed. Run it as `/review-round`, or from a session with
`Workflow({ name: "review-round", args: {...} })`. A session whose working folder is
not the repository passes `scriptPath: ".claude/workflows/review-round.js"`.

## The loop

1. Finish the step. Run `cargo fmt --all`, the workspace clippy and the tests of the
   crates it changed.
2. Run a round (`mode: "round"`): 3 reviewers with different lenses and 1 agent that
   merges duplicate issues. It returns `issues` and the count of High ones.
3. Read each issue and check it against the code before fixing it. Fix the real ones,
   and list the others in `rejected` with the reason. Before the first fix, record the
   tree with `sh .claude/workflows/snapshot.sh`. After the fixes, run `cargo fmt --all`,
   clippy and the tests of the crates the fixes touched, not `mise run check`.
4. Run the next round with `since` (the tree recorded before the fixes), `upto` (a
   tree recorded now), `fixed` and `rejected`. The reviewers read only that change and
   report High and Medium issues only.
5. Stop early when a round finds nothing to fix.
6. After the last round's fixes, run `mise run check` once, and `mise run dll` when a
   DLL input changed. Then run the judge (`mode: "judge"`) with the result in `check`.
   The judge reads all of the work and rules whether it is complete and mergeable. Fix
   what it calls blocking, rerun the checks the fix affects, then commit.

## How many rounds

Choose before the first round. The number is a cap:

| Work | Rounds |
|---|---|
| A specification, a wire format, the public API, or code that runs inside DCS | 3 |
| Host-only code and tooling of ordinary size | 2 |
| A small change: a fix, a test, a document edit of a few dozen lines | 1 |

A High issue in the last round is fixed and goes to the judge in `fixed`; it does not
add a round. A round beyond the cap needs the owner. Work added during the review,
such as a new command, is a step of its own with its own rounds.

## Arguments

| Key | Meaning |
|---|---|
| `mode` | `"round"` (default) or `"judge"` |
| `root` | The repository's absolute path |
| `step` | The step, such as `S6 Transport and inspector` |
| `work` | What to review: the files, how to see the change (`git status`, `git diff`), the exit test, and what belongs to a later step |
| `context` | What the work must satisfy, with absolute paths: plan sections, specs, results documents |
| `lenses` | Optional. Three `{key, prompt}` for the reviewers. The defaults are conformance, correctness, and tests and evidence. Write others when the work is not code. Leave it out for the defaults: `[]` runs no reviewer. |
| `round`, `of` | The round's number and the planned total. From round 2 on, Low issues are not reported. |
| `since`, `upto` | Round 2 on: tree ids from `snapshot.sh`, before the fixes and now. The round reviews only `git diff <since> <upto>`. |
| `fixed` | Short lines: what was fixed after earlier rounds |
| `rejected` | Short lines: what was rejected after reading, with the reason |
| `intended` | Known and intended differences, which reviewers do not report |
| `history` | Judge only: one line per round |
| `check` | Judge only: the result of `mise run check` (and `mise run dll`) on the tree under review |

`fixed`, `rejected`, `intended` and `history` each take a list of strings. A single
string counts as a one-item list, and an empty string as none. Any other type stops the
run with an error.

## Notes

- A round runs 4 agents. The agents are read-only and run no check or build; the
  script tells them so.
- Later rounds mostly find defects in what earlier fixes added. Keep fixes small.
- Say in `work` what is out of scope and in `intended` what is deliberate, or the
  reviewers report it again.
- `snapshot.sh` writes git objects through a temporary index. It changes no ref, no
  index and no file.
