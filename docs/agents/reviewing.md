# Reviewing: details for AGENTS.md

This guide applies to every PR review, by a person or an agent, and to an
agent asked to check a PR. Run the "Should This Land?" gate in AGENTS.md
section 4 first; this guide covers the review after it.

## Before reading the diff

- Read every existing review and comment first, and review the PR's exact
  head commit.
- A reviewer may lack context the author has. If you are the author, answer a
  finding with the reason instead of silently changing course, in a new
  comment rather than an edit, so other people's agents see the reply.
- After a full first round, later rounds review the PR's own changes since
  the last reviewed commit (not commits merged in from `main`), reading the
  earlier code a new change touches. Say which commits you reviewed.
- Read past the hunk: the callers of changed functions, the code around
  them, and the tests that cover them.

## Reporting findings

- Label each finding by two questions, reachability first, then impact.
  **Reachable** means a supported input or setting, or a plausible next
  change, gets there; **unreachable** means none does today (a shape no
  program has), and the finding names the trigger that would.
  - **blocker**: reachable, with wrong behaviour, data loss, a crash, or a
    broken invariant or hard rule.
  - **should**: a rule broken, or reachable with a harmful effect; fix
    before merge.
  - **nit**: style or wording, or reachable with an effect that is harmless
    or undoes itself; say the mechanism that makes it harmless. Optional.
  - **latent**: unreachable today, whatever its impact; a follow-up note with
    its trigger, and a suggested fix when that fix is small. It never holds
    the PR.
- Tie each finding to a concrete failure (the input or state, then the wrong
  result) or to a rule by name (from AGENTS.md or `docs/agents/`). A finding
  with neither is a nit at most.
- Quote `file:line` on the PR's head commit. Don't speculate about code you
  didn't read.
- Say what to change, in code terms. Findings are about the code, its tests
  and its PR text, not about how the author worked.
- Keep findings to this PR's changes. Problems that also exist on `main` go in
  a separate list, labelled pre-existing.
- End with what you did not check (a platform, a path, hardware runs).
- Verdict (AGENTS.md section 4): any blocker or should is `REQUEST-CHANGES`;
  only latent findings and nits is `APPROVE`, or `COMMENT` while a needed
  runtime or hardware check hasn't run. Pre-existing problems alone never
  block.

Accepted: "should: `batch.rs:114` clears `buf`, then line 120 reads
`buf.len()`, so an empty batch reports the previous batch's size. Read the
length before the clear."

Rejected: "This might cause issues on some systems; consider more testing."

Accepted: "nit: `helper.py:51` a TERM landing between `Popen` and the
assignment leaves the child running, but the child is the launcher's
watchdog (`while kill -0 <launcher pid>; do sleep 1; done`), which exits
within a second of the launcher, so the effect undoes itself. Blocking the
signals across the spawn would close it."

Accepted: "latent: `mod.rs:836` a one-wave program whose lane pairs are
refused falls back to the split form, which can hang on 32-lane hosts. No
program in the title has that shape today; the trigger is a loop-barrier
program that writes memory outside its group." (with an `APPROVE`)

Rejected: `REQUEST-CHANGES` for a fallback path that no program in the title
reaches, without naming an input that would reach it.

## Checklist

The hard invariants and PR rules in AGENTS.md sections 1 and 3 apply too.
Below, the rules in `docs/agents/` as questions; open the rule's section there when a question is unclear. Each
"no" is a should, or a blocker when you can state the concrete failure.

Code:

- One purpose: does every file and line serve the PR's stated fix or feature?
- Shared code: is the change right for every caller of each changed shared
  function, including error and exit paths?
- Commands and scripts: does anything that acts on many PRs, issues or files
  list its targets before acting, and touch only those?
- Shared helpers: does new code call the existing helper rather than repeat
  its logic, and is there one source rather than copies kept equal by a test?
- Replacements: does code that reproduces console behaviour match the
  original's types, view formats and arithmetic, with every deviation stated
  (`docs/agents/shaders.md`)?
- Gates: does each new gate test the property that causes the problem, and
  is a vendor or Wine gate only on a workaround for that vendor or Wine?
- Module conventions: does code in an existing module use its neighbours'
  error type and style?
- Switches: does each new `LARP_*` or `options.ini` switch have a plan to
  become the default or be removed?
- Comments and commits: do comments state constraints rather than history,
  PR numbers or people? Are commit messages free of AI-attribution trailers
  and session notes?
- Evidence: does a performance, shader or GPU claim carry before/after
  numbers as shaders.md's evidence section asks?
- Types and errors: can an invalid state be built that a type could rule
  out? Can input (title data, a driver, a file) reach a panic, an unchecked
  narrowing cast or an arithmetic wrap (`docs/agents/errors.md`)? Does
  anything that feeds a cache key, blob or log iterate in a defined order?
- Unsafe and FFI: does each `unsafe` block carry a `SAFETY` reason, each shared
  `repr(C)` struct a size and offset assert, and each FFI boundary a way out
  that doesn't unwind (`docs/agents/unsafe.md`)? Does a resource outlive every
  submission that uses it?
- Hot paths and threads: any allocation, lock or counter per call outside
  `diagnostics`; any lock held across a host call or wait; any GPU wait with
  no timeout; any non-`Relaxed` ordering with no comment
  (`docs/agents/hot-paths.md`, `docs/agents/concurrency.md`)?
- Shader cache: is each new translator source in `sources()` and each
  translator switch in `SWITCHES` (`docs/agents/shaders.md`)?
- Git: does the PR's history show a conflict resolved from one side only?
  Does a commit hold only its own files (`docs/agents/git.md`)?
- Currency: was `main` merged in rather than a rebase force-pushed, and does
  a stacked PR name the PR it builds on?

Tests:

- Does a bug fix carry a regression test (AGENTS.md lists the exempt PR
  kinds), shown failing on the old code?
- Does each test sit in the test module or file for the subject it tests?
- Do expected values come from the spec, the format or the original, rather
  than locking in the code's current output?
- Is it free of timing, shared log capture and unisolated process-wide state?
- Does each negative test have a positive control, and does a hardware test
  skip rather than panic when there is no device?
- Does the evidence show every test binary's `test result:` line, not only an
  exit code?
- Do slow and hardware suites stay out of the default `cargo test` run?

## Approving fork CI runs

A fork PR's `pull_request` CI run gets a read-only `GITHUB_TOKEN` and no
repository secrets. The realistic harm of approving one is wasted runner time,
unless a privileged job consumes what it produces.

### Before approving

- Only approve runs for a PR's current head: runs queued for commits a later
  push replaced test code nobody will merge.
- Inspect changes to anything that changes what CI executes:
  `.github/workflows/`, `**/build.rs`, `**/Cargo.toml`, `Cargo.lock` (new
  crates and their build scripts), `.cargo/config.toml`, `rust-toolchain.toml`.
- Scan the PR's added Rust lines for things a larp change has no reason to do
  in CI: network access, spawning processes, reading tokens or the
  environment wholesale, encoded blobs.

### Invariant for privileged workflows

Jobs triggered by `workflow_run` or `pull_request_target` run with the base
repository's permissions. They must never check out PR code or read artifacts
from a PR's run; reading the PR's metadata through the API (files, labels,
line counts) is safe.

## Re-reviewing resolved change requests

A new `COMMENT` review does **not** clear an earlier `CHANGES_REQUESTED` review from the same reviewer. This procedure supplements [AGENTS.md §4](../../AGENTS.md#4-reviewing-pull-requests-humans--review-agents); it does not waive required runtime evidence or grant anyone repository permissions.

### Who can do what

- **Any reviewer:** re-review the exact head, account for their previous findings, and post the remaining gate. Outside contributors should supply the review ID, fixed head and resolution summary when requesting maintainer action; they need not have triage access to do useful review work.
- **A reviewer with dismissal permission, or an authorized maintainer:** dismiss a resolved review, subject to the repository's review-dismissal restrictions. Do not assume that posting a review grants permission to dismiss it.
- **Someone with triage access or higher:** synchronize labels. Other contributors should request the label transition rather than attempt it or claim it occurred.

### Distinguish the remaining gate

Use `REQUEST-CHANGES` (`CHANGES_REQUESTED` on GitHub) for unresolved author-actionable findings, including evidence the author must supply. Use `COMMENT`, not `APPROVE`, for maintainer-policy or external hardware/soak holds with no outstanding author action. Name that remaining gate explicitly.

### Retire only a verified, resolved review

1. Read all reviews and comments and re-review the **exact current head SHA**. Map every blocking finding from your earlier review to a verified fix or an outstanding item. If any remains unresolved, keep that change request active and state what remains.
2. If all your blocking findings are fixed, identify your earlier review by reviewer, review ID and reviewed commit. Immediately before dismissal, re-fetch the head and reviews; if the head changed, re-review it first. A newer `COMMENT` alone is never evidence that the earlier findings are resolved.
3. With the necessary permission, dismiss **only your own resolved** `CHANGES_REQUESTED` review, recording the fixed head and resolved findings in the reason. Otherwise, ask a maintainer to dismiss that exact review with that reason; do not silently treat it as cleared. A maintainer acting on that request must verify the resolution first, not dismiss unrelated reviewers' decisions to make the aggregate state green.
4. Submit a fresh `COMMENT` review on the verified head naming the remaining external gate, not `APPROVE` while required evidence is missing. Re-fetch the reviews to verify the dismissal and the new review. If dismissal is still awaiting a maintainer, say so; the new comment does not supersede it. Another active change request still blocks the PR.

### Synchronize labels without clearing other gates

After verifying an updated head **and** an author re-request for review, a triager may move `pr:author-action` to `pr:review` only if no other author action remains. Keep outstanding hardware/evidence or maintainer holds visible (`needs-evidence`, `pr:maintainer` as applicable). If you cannot change labels, request the transition from a maintainer. A label change is not an approval and must not hide another reviewer's unresolved gate.
