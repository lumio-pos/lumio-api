---
name: open-pr
description: 'Opens a pull request into develop in the uniform format, after the gates pass. Use when the work on a branch is done and someone says "open a PR", "buat PR", "bikin pull request" or asks to send the branch for review.'
argument-hint: '[optional: what the change does, for the title]'
---

# Open a pull request

The format and the gates are in `CONTRIBUTING.md`, "Pull requests" and "Before a pull request". These are the steps.

1. **Check the branch.** `git branch --show-current` is a work branch as `CONTRIBUTING.md`, "Branches" names it, with an issue id `LUM-n`. On `develop`, `main` or a release branch, stop and say so. With no id in the name, stop and ask for it. Never invent an id. `git status --short` is empty, or ask what to commit.
2. **Update.** `git fetch origin`, then `git push --dry-run --force-with-lease --force-if-includes origin HEAD`. When it is rejected, the push would drop commits from GitHub: stop and name them with `git log --format='%h %an: %s' HEAD..origin/$(git branch --show-current)`. Otherwise `git rebase origin/develop`. Resolve conflicts, or stop and report them.
3. **Run the gates**, steps 1 to 5 of "Before a pull request". Its step 4 is the instruction to commit the fixes the gates make. Do not open the pull request while one fails.
4. **Check the commits.** Every subject in `git log --format=%s origin/develop..HEAD` follows `CONTRIBUTING.md`, "Commits", and ends with `LUM-n`, the id in the branch name. The attribution check in `.claude/rules/git-workflow.md` prints nothing. Fix with a rebase of this branch only.
5. **Title.** The commit format, ending with the id in the branch name. One commit: its subject. Several: one subject for the whole change.
6. **Body.** Copy `.github/pull_request_template.md` to a file outside the repository and fill every section. Delete Notes when empty. Tick a checklist item only when it is true.
7. **Push and open.** `git push --force-with-lease --force-if-includes -u origin HEAD`. When it is rejected, go back to step 2. Then `gh pr create --base develop --title '<title>' --body-file <file>`.
8. **Report** the pull request URL. Do not merge it. The owner merges.
