# Git workflow

`CONTRIBUTING.md` sets branches, commits, pull requests and releases, and `CLAUDE.md` imports it. This file adds what an agent does every time.

- Work on a work branch. On `develop` or `main`, create the work branch before the first edit. Only `/release` works on `release/X.Y.Z`.
- A work branch needs its YouTrack issue id (`CONTRIBUTING.md`, "Issues"). When the person gave none, ask for it. Never invent an id.
- Commit, push or open a pull request only when the person asks or a skill step says so.
- Stage files by name. Never commit `.claude/settings.local.json`, `CLAUDE.local.md`, secrets or build output.
- Before each commit, check the subject against `CONTRIBUTING.md`, "Commits". On a work branch, the id in the subject is the one in the branch name.
- Before each push, this attribution check prints nothing: `git log --format=%B origin/develop..HEAD | grep -iE '^co-authored-by:|generated with \[?claude|noreply@anthropic|🤖'`.
- Open pull requests with `/open-pr` and releases with `/release`.
- Never merge a pull request, except a work pull request as `CLAUDE.md`, "Decided on 19 December 2026", allows. Never create, move or delete a tag outside `/release`, pass `--no-verify`, or change the `attribution` setting.
