# prq

`prq` tells a coding agent whose turn each pull request is and what a pull request changes.

It is made for tools, not for people. Each command answers one question, prints JSON on stdout, and exits. `prq --help` describes every command and every output field, so an agent needs no other instructions.

## What it does

- **Whose turn:** `prq list` and `prq next` read the open pull requests by you and your team and say who must act on each one: you, a reviewer, or the author.
- **What a change does:** `prq describe` reads a diff and reports the areas, symbols and tests it touches.
- **What to look at:** `prq watch` returns only the pull requests that hit a topic you care about, such as schema changes or CI files.
- **How review is going:** `prq stats` reports hours to first review and to approval, review traffic per pull request, and open pull requests behind a change request.
- **What could be approved:** `prq run --once` records a verdict for each open team pull request in a log. It approves nothing.

`prq` reads GitHub through the `gh` CLI and Bitbucket Cloud through the `bb` CLI. Every command is read-only except `prq approve`, which approves one GitHub pull request and only with `--yes`.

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
| `PRQ_WATCH_FILE` | Your watch rules. See below. |
| `PRQ_SHADOW_LOG` | The log that `prq run` appends to. |
| `AWS_BEARER_TOKEN_BEDROCK` | The key for the judge model. Only `run`, `shadow replay` and `judge` use it. |

Each setting also has a flag. Run `prq --help` for the list.

## Use

```sh
prq next                          # the one pull request you should act on, or null
prq list --waiting-on viewer      # everything that waits on you
prq pr owner/repo#123             # one pull request
prq describe owner/repo#123       # what it changes
prq watch                         # open pull requests that hit a watch topic
prq stats --since 2026-01-01      # review numbers for merged pull requests
```

A pull request reference is a URL, `owner/repo#123`, or `repo#123` with `--org`. A Bitbucket reference is a URL or `bb:workspace/repo#123`.

### Turns

Each item has a `turn`, and `waitingOn` says who acts.

| `waitingOn` | `turn` |
|---|---|
| `viewer` | `approve`, `re-review`, `review`, `fix`, `merge` |
| `reviewer` | `wait-approval`, `wait-review` |
| `author` | `wait-author`, `draft` |

On `re-review`, `lastReviewedSha` and `compare` point at the diff since your last review.

## Watch rules

A watch file names topics. A topic hits when a changed path or a changed line matches one of its patterns. `watch.example.toml` holds the built-in defaults: schema, CI, dependencies, API definitions and agent instruction files.

To change them, copy `watch.example.toml` to `watch.local.toml` or to `~/.config/prq/watch.toml`. A file you supply replaces the defaults.

## Shadow approver

`prq run --once` handles each open team pull request whose checks finished on a head that has no final verdict in the log. A scheduler starts it every few minutes. It never writes to GitHub.

For each pull request:

1. Readiness comes from GitHub: draft, conflicts, CI, change requests, open threads.
2. Watch topics come from the diff.
3. One model call is made, and only when nothing else already needs a person. The model answers the yes-or-no questions in the watch file.
4. Plain code gives the verdict: `not-ready`, `needs-human` or `would-approve`. The model never decides, and an answer outside its schema counts as `needs-human`.

`prq shadow replay --since DATE` runs the same steps over merged pull requests. `prq shadow report` compares a log's verdicts with what people did afterwards.

The judge is off until the watch file has a `[judge]` section, and with the judge off no pull request gets `would-approve`. The model and the questions are settings, see `watch.example.toml`.

## Develop

```sh
mise run test
mise x -- cargo clippy --all-targets
mise x -- cargo fmt --check
```

The classifier, the diff reader, the watch rules and the verdict are pure functions with unit tests. Test fixtures are synthetic.
