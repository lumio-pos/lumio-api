# Contributing

This file is identical in every Lumio repository. What only one repository has (its checks, where its version is set, its UI language) is in that repository's `CLAUDE.md`.

## Roles

- **Owner**: decides product questions, merges every pull request, decides when to release.
- **Developer**: the person or Claude Code session that makes a change. The Android developer works in the Android repository and the web developer in the web repository. Claude Code sessions build the API and desktop repositories.
- **Reviewer**: whoever reviews a pull request before the owner merges it, the owner included.

## Issues

- Issues live in YouTrack at https://kerkom.youtrack.cloud, project Lumio. An issue id has the form `LUM-n`.
- Every change has an issue before its work branch is cut.
- The issue field Platform names the repository the work is in: API, Android, Web or Desktop. It stays empty when the work is the same in every repository, such as a change to this file.

## Branches

| Branch | Role | Takes |
|---|---|---|
| `develop` | default branch, integration | pull requests only |
| `main` | released code | release pull requests from `release/X.Y.Z` only |
| `type/LUM-n-short-description` | one change | the developer's commits |
| `release/X.Y.Z` | one release | the version commit only |

- Cut a work branch from `develop`. `type` is a commit type from the table below. `LUM-n` is the issue id. The rest is lowercase kebab-case English, for example `feat/LUM-12-product-photo-grid` or `fix/LUM-31-cart-lost-on-sync-timeout`.
- Never push or force push to `develop` or `main`. GitHub rulesets refuse it.
- Rewrite only your own work branch, and push a rewrite with `--force-with-lease --force-if-includes`. After a fetch, the lease alone lets the push drop commits you have not seen. When the push is rejected, look at those commits first.
- GitHub deletes the head branch when its pull request is merged.
- There is no hotfix branch. A fix goes into `develop` and ships in a patch release.

## Commits

```
type: description LUM-n
```

| Type | Use for |
|---|---|
| `feat` | new behaviour a user or an API client can see |
| `fix` | a bug fix |
| `refactor` | a code change with no behaviour change |
| `perf` | faster or lighter, same behaviour |
| `test` | tests only |
| `docs` | documentation only |
| `build` | build setup, dependencies, versions |
| `ci` | CI configuration |
| `chore` | anything else, releases included |

- No scope in parentheses.
- The issue id is the last thing on the subject line, written without `#`. YouTrack links a commit to the issue its message names. With `#` in front of the id, it reads the rest of the line as a command for that issue.
- Release and back-merge commits carry no issue id: `chore: release vX.Y.Z`, `chore: merge vX.Y.Z back into develop`.
- The description is English, imperative, starts lowercase and has no final period. The whole subject, the id included, fits in 72 characters.
- A body is optional. After a blank line it says why, wrapped at 72 characters.
- One concern per commit, and each commit builds. No `wip`, `fixup!` or `squash!` commit in a pushed branch.

Right: `fix: keep the cart when the sync request times out LUM-31`, `feat: show product photos in the catalogue grid LUM-12`.
Wrong: `fix(sync): retry on timeout` (scope), `Fix: Retry on timeout.` (capital, period), `update stuff` (no type), `fix: keep the cart when the sync request times out` (no issue id).

## Pull requests

- One change per pull request, from a work branch into `develop`.
- The title uses the commit format, issue id included. With one commit the title is its subject. The squash commit on `develop` takes the title, so it carries the id. YouTrack links a pull request through the id in its title or description.
- Release and back-merge pull request titles carry no issue id.
- The body is `.github/pull_request_template.md`. Fill every section and delete Notes when it is empty.
- Plain, short English. Say what changed and why.
- Open it with the `/open-pr` skill, or by hand in the same format.
- The owner merges. Work pull requests are squash merged. Release and back-merge pull requests use a merge commit.
- Every review thread is resolved before the merge.

## Before a pull request

1. The repository's checks pass (`CLAUDE.md`, "Checks").
2. `/simplify` over the whole branch diff against `develop`.
3. `/code-review high` over the same diff. Fix each finding or answer it in Notes.
4. If step 2 or 3 changed code, run the checks again and commit the fixes in the commit format.
5. See the change working: run the app on a device or emulator, or call the endpoint.

The code rules for people and agents are in `.claude/rules/code-quality.md`. Release and back-merge pull requests need step 1 only.

## No AI attribution

No `Co-authored-by` trailer, no "Generated with" line, no robot emoji and no note that a tool wrote the work. This holds for commits, pull request titles and bodies, code, comments, documents and release notes. `.claude/settings.json` turns off the text Claude Code adds by default. Do not turn it back on in `.claude/settings.local.json`. The Claude Code setup itself (`CLAUDE.md`, `.claude/`) belongs in the repository and is not attribution.

## Releases

A release is an annotated tag plus a published GitHub Release. No automation creates them. The `/release` skill runs the steps below.

- Version: SemVer `X.Y.Z`. A breaking change bumps the major, a `feat` the minor, anything else the patch. Before `1.0.0` a breaking change bumps the minor. The owner decides when `1.0.0` is.
- Where the version is set and which files the GitHub Release carries: `CLAUDE.md`, "Releases".

| Repository | Tag | GitHub Release name |
|---|---|---|
| API | `vX.Y.Z` | `vX.Y.Z` |
| Android | `vX.Y.Z-N` | `vX.Y.Z (N)` |
| Web | `vX.Y.Z` | `vX.Y.Z` |
| Desktop | `vX.Y.Z` | `vX.Y.Z` |

`N` is the Android version code.

1. The owner agrees the version.
2. Cut `release/X.Y.Z` from `develop`. Its one commit sets the version: `chore: release vX.Y.Z`. When the version is already set, that commit is empty.
3. Open a pull request from it into `main` with the same title. The owner merges it with a merge commit.
4. Tag that merge commit and push the tag.
5. Publish the GitHub Release from the tag, with notes generated from the merged pull requests.
6. Open a pull request from `main` into `develop` titled `chore: merge vX.Y.Z back into develop`. The owner merges it with a merge commit.

A pushed tag is never moved or deleted. A broken release is fixed by the next patch release.

## Docs

Research and open questions go in `docs/` of the repository whose stack they concern. Every Lumio repository uses this layout.

| Path | Holds |
|---|---|
| `docs/README.md` | index of the folder, one line per file |
| `docs/stack.md` | the stack layer by layer: a table "The stack at a glance", then "Layer notes" with Pick, Version, Maturity, Why, Risk, Alternative and Sources for each layer |
| `docs/open-questions.md` | every point not decided yet, grouped by who decides it, each with options, a recommendation and what waits on it |
| `docs/research/<topic>.md` | research results, one topic per file |

- A repository may add files for its own stack. Its `docs/README.md` lists them.
- Each fact in a research file has its source link and the date it was checked.
- A sentence marked "assessment" is a judgement, not a sourced fact.
- Nobody builds on an open question. Ask the person who decides it.
- When a question is decided, the same pull request removes it from `docs/open-questions.md` and records the decision where it belongs: `CLAUDE.md`, "Fixed", or `docs/stack.md` for a stack pick.

## Claude Code

| Path | Holds |
|---|---|
| `CLAUDE.md` | what this repository is, its decisions, checks and release details |
| `.claude/rules/` | rules every session applies (git workflow, code quality, subagents) and rules that load with matching files |
| `.claude/agents/` | `researcher`, `implementer`, `reviewer`, one per model tier |
| `.claude/skills/` | `/open-pr`, `/release` |
| `.claude/settings.json` | shared settings, attribution off |

Personal settings go in `.claude/settings.local.json` and `CLAUDE.local.md`. Neither is committed.
