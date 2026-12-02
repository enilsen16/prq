# prq

`prq` tells a coding agent whose turn each pull request is and what a pull request changes.

It is made for agents, not for people, and it has no human output mode. Each command answers one question, prints JSON on stdout, and exits. `prq --help` describes every command and every output field, so an agent needs no other instructions. Errors and warnings are JSON too, see Errors.

## What it does

- **Whose turn:** `prq list` and `prq next` read the open pull requests by you and your team and say who must act on each one: you, a reviewer, or the author.
- **What a change does:** `prq describe` reads a diff and reports the areas, symbols and tests it touches, with a `summary` taken from the first real paragraph of the PR body.
- **What to look at:** `prq watch` returns only the pull requests that hit a topic you care about, such as schema changes or CI files.
- **How review is going:** `prq stats` reports hours to first review and to approval, review traffic per pull request, and open pull requests behind a change request.
- **What could be approved:** `prq run --once` records a verdict for each open team pull request in a log. It approves nothing.

`prq` reads GitHub through the `gh` CLI and Bitbucket Cloud through the `bb` CLI. Every command is read-only except `prq approve`, which approves one GitHub pull request and only with `--yes`. In a Claude Code or Codex session, `prq approve` also needs `PRQ_AGENT_APPROVE=1`.

## Install

You need [mise](https://mise.jdx.dev), and `gh` signed in to GitHub.

```sh
mise install
mise run install    # builds and installs prq into ~/.cargo/bin
```

## Configure

Put your settings in `mise.local.toml`. Git ignores this file.

```toml
[env]
PRQ_ORG = "your-org"
PRQ_TEAM = "login1,login2"
```

| Setting | Use |
|---|---|
| `PRQ_ORG` | The GitHub org to search. |
| `PRQ_TEAM` | The logins whose pull requests you review. |
| `PRQ_REPOS` | Repositories to scan when GitHub search cannot list an author across the org. |
| `PRQ_BITBUCKET_REPOS` | Bitbucket repositories, as `workspace/repo`. Without it, Bitbucket is not read. |
| `PRQ_BITBUCKET_TEAM` | Bitbucket account IDs that count as the team. |
| `PRQ_GATED_TEAMS` | Team slugs whose review gates a pull request. See Units. |
| `PRQ_BOT_PATTERN` | A regex. Logins that match it count as bots, next to GitHub Apps. |
| `PRQ_WATCH_FILE` | Your watch rules. See below. |
| `PRQ_SHADOW_LOG` | The log that `prq run` appends to. |
| `AWS_BEARER_TOKEN_BEDROCK` | The key for the judge model. Only `run`, `shadow replay` and `judge` use it. |

Each setting also has a flag. Run `prq --help` for the list.

`prq --version` prints `{version, commit, dirty}`: the git SHA the build came from, and whether tracked files had edits. A caller can compare `commit` with the checkout's HEAD to find a stale install.

## Use

```sh
prq next                          # the one pull request you should act on, or null
prq list --waiting-on viewer      # everything that waits on you
prq pr owner/repo#123             # one pull request
prq describe owner/repo#123       # what it changes
prq watch                         # open pull requests that hit a watch topic
prq stats --since 2026-01-01      # review numbers for merged pull requests
```

`--named a,b` lists the pull requests you name whoever wrote them, next to your team's, so a review you were asked for outside `PRQ_TEAM` shows up with `requested: true`. A named pull request that is closed, merged or missing is a warning, not an error. Bitbucket references are not fetched this way.

A pull request reference is a URL, `owner/repo#123`, or `repo#123` with `--org`. A Bitbucket reference is a URL or `bb:workspace/repo#123`.

### Turns

Each item has a `turn`, and `waitingOn` says who acts.

| `waitingOn` | `turn` |
|---|---|
| `viewer` | `approve`, `re-review`, `review`, `fix`, `merge` |
| `reviewer` | `wait-approval`, `wait-review` |
| `author` | `wait-author`, `draft` |

On `re-review`, `lastReviewedSha` and `compare` point at the diff since your last review.

Open review threads are the author's turn. When open threads are all that holds a pull request and the author wrote the last comment on each one, the turn is `re-review` with `reasonCode: threads-answered`.

A bot that replies after a person does not take the last word: the thread still waits on whoever the person's comment was for. GitHub Apps count as bots, and so do logins that match `PRQ_BOT_PATTERN`.

A head that moved only by a rebase or a merge of the base is not a re-review. When the change against the base is the same as at your last review, the turn is `approve` with `reasonCode: rebased`. `prq` reads two diffs for each re-review to check this. When a diff cannot be read, the turn stays `re-review`. When the change differs, `sinceReview` lists the files that differ, with `newLines`: the runs of head lines you have not seen. Unlike `compare`, it stays correct after a rebase. When the pull request has review threads, `threadsSinceReview` sorts the open threads and the threads resolved in this round. It names the threads that have nothing new near them. A resolved thread there was resolved without a change near it.

When the shadow log has a line for a pull request's head, the item carries it as `shadow: {verdict, reasons}`. A caller can then take the `needs-human` pull requests first.

### Units

`prq list --units` prints your own pull requests as units. A unit is one pull request, or a stack: a pull request whose base is the branch of another of your open pull requests sits on that one. Members are listed bottom first. When two pull requests sit on one, the newer one comes first.

```sh
prq list --units --gated-teams core,infra
```

- `blocker` is the lowest member that is not ready to merge, and the unit's `turn` is that member's turn. A unit whose members are all ready has the turn `merge`.
- `mergeableNow` lists the members that can land now, in order: the ready ones from the bottom up to the blocker.
- `nudgeDue` lists the members with a nudge due. A layer is held back while a layer below it waits on you.
- `gatedTeams` names the teams of `--gated-teams` that were asked for a review or have a member among the reviewers. Team members are read from GitHub on each run, and a team that cannot be read stops the run.

Each item also carries `freshReviewers`, `waitsOnApproval`, `threadsWaitingOnMe` and `gatedTeams`. `threadsWaitingOnMe` counts unresolved review threads whose last comment is by a person other than you. It is a fact only and does not change the turn.

On other people's pull requests, `threadsWaitingOnAuthor` counts the unresolved threads that wait on the author, and `threadsAnsweredByAuthor` counts the ones where the author wrote last.

A merge from the base or from a lower pull request of a stack is not new work: it does not make a reviewer's last review stale, and it does not restart the wait after a nudge.

### Errors

stderr holds only JSON lines. A warning is `{"warning": "..."}`. A failed run prints nothing on stdout, and the last line on stderr is:

```json
{"error": {"code": "auth", "message": "gh api: gh: Bad credentials (HTTP 401)", "hint": "the gh sign-in is missing or lacks access: check `gh auth status`", "retryable": false}}
```

| `code` | Exit | Meaning |
|---|---|---|
| `usage` | 2 | A flag, argument or setting is wrong. Fix the call. |
| `auth` | 3 | `gh`, `bb` or the judge key is missing or lacks access. `hint` names the check. |
| `retry` | 4 | A rate limit, a 5xx or a network error. `retryable` is true. |
| `refused` | 5 | `prq approve` did not approve. A GitHub refusal also prints the approve JSON on stdout. |
| `failed` | 1 | Anything else. |

`prq list` also puts its warnings, such as a named pull request that is closed, in the JSON `warnings` list. A warning never changes the exit status.

## Watch rules

A watch file names topics. A topic hits when a changed path or a changed line matches one of its patterns. `watch.example.toml` holds the built-in defaults: schema, CI, dependencies, API definitions and agent instruction files.

To change them, copy `watch.example.toml` to `watch.local.toml` or to `~/.config/prq/watch.toml`. A file you supply replaces the defaults.

## Shadow approver

`prq run --once` handles each open team pull request whose checks finished on a head that has no final verdict in the log. A scheduler starts it every few minutes. It never writes to GitHub.

For each pull request:

1. Readiness comes from GitHub: draft, conflicts, CI, change requests, open threads.
2. Watch topics come from the diff.
3. One model call is made, and only when no rule already needs a person. The model answers the yes-or-no questions in the watch file.
4. Plain code gives the verdict: `not-ready`, `needs-human` or `would-approve`. The model never decides, and an answer outside its schema counts as `needs-human`.

A `not-ready` pull request is read too. Its log line keeps the blockers as `reasons` and adds `risk`, the `needs-human` codes that wait behind them. `prq list` shows both in `shadow`, so a caller can order blocked pull requests by what they change.

`prq shadow replay --since DATE` runs the same steps over merged pull requests. `prq shadow report` compares a log's verdicts with what people did afterwards. It scores each pull request on its first `would-approve` head, and a head that only a rebase moved does not count as a code change.

The judge is off until the watch file has a `[judge]` section, and with the judge off no pull request gets `would-approve`. The model and the questions are settings, see `watch.example.toml`.

## Develop

```sh
mise run test
mise x -- cargo clippy --all-targets
mise x -- cargo fmt --check
```

The classifier, the diff reader, the watch rules and the verdict are pure functions with unit tests. Test fixtures are synthetic.

## Release

```sh
release-plz update    # bumps the version in Cargo.toml and writes CHANGELOG.md
git commit -am "Release prq vX.Y.Z" && git push
```

On each push to `main`, the `Release-plz` workflow tags a version that has no tag yet as `vX.Y.Z` and opens its GitHub release. A second job then builds prq on macOS and attaches `prq-vX.Y.Z-aarch64-apple-darwin.tar.gz` and its `.sha256` to the release. A commit message that does not follow Conventional Commits counts as a patch bump. For a larger bump, run `release-plz set-version prq@X.Y.Z` instead of `release-plz update`.
