---
name: release
description: 'Cuts a release: release branch, version commit, release pull request into main, annotated tag, published GitHub Release, back-merge into develop. Run only when the owner asks for a release.'
argument-hint: '[version, e.g. 1.4.0]'
disable-model-invocation: true
---

# Release

The process, version rule, tag and release name are in `CONTRIBUTING.md`, "Releases". Where the version is set and which files to attach are in `CLAUDE.md`, "Releases". If `CLAUDE.md` says either is not set up yet, stop and say so. Release and back-merge commits and pull request titles carry no issue id.

0. **Find where the release stands.** `git fetch origin --tags`, then `gh pr list --head release/X.Y.Z --base main --state all --json number,state,mergeCommit`. No pull request: step 1. Open: stop, it waits for the owner. Merged and `git tag -l <tag>` empty: step 5. Tag present and `gh release view <tag>` fails: step 6. Release published: step 7.
1. **Agree the version.** Find the last tag with `git describe --tags --abbrev=0 origin/main`. List what is new with `git log --first-parent --format=%s <last-tag>..origin/develop`, or `git log --first-parent --format=%s origin/develop` when there is no tag yet. Leave out the `chore: merge ... back into develop` subjects. Propose the version by the SemVer rule and wait for the owner to confirm it. In the Android repository also confirm the version code `N`.
2. **Cut the branch.** `git switch -c release/X.Y.Z origin/develop`.
3. **Set the version** where `CLAUDE.md` says, run the checks, and commit only that change as `chore: release vX.Y.Z`. When the version is already set, `git commit --allow-empty -m 'chore: release vX.Y.Z'`.
4. **Open the release pull request.** Fill `.github/pull_request_template.md`: Summary `Release vX.Y.Z.`, Changes the list from step 1, Testing the checks. Delete Notes when empty and tick only what is true. `git push -u origin release/X.Y.Z`, then `gh pr create --base main --title 'chore: release vX.Y.Z' --body-file <file>`. Stop here until the owner has merged it with a merge commit.
5. **Tag.** Take the merge commit from `gh pr list --head release/X.Y.Z --base main --state merged --json mergeCommit --jq '.[0].mergeCommit.oid'`. Then `git fetch origin`, `git tag -a <tag> -m '<release name>' <oid>` and `git push origin <tag>`.
6. **Publish.** `gh release create <tag> --verify-tag --title '<release name>' --generate-notes`, plus the files `CLAUDE.md` names. Check it with `gh release view <tag>`.
7. **Back-merge.** If a pull request titled `chore: merge vX.Y.Z back into develop` exists, report it. Otherwise fill the template: Summary `Brings release vX.Y.Z from main back into develop.`, Changes `chore: release vX.Y.Z`, Testing the checks. `gh pr create --base develop --head main --title 'chore: merge vX.Y.Z back into develop' --body-file <file>`. If it shows a conflict, close it, run `git switch -c chore/merge-vX.Y.Z origin/main` and `git merge --no-ff origin/develop -m 'chore: merge vX.Y.Z back into develop'`, resolve, run the checks, push, and open that branch into `develop` with the same title and body. The owner merges it with a merge commit.
8. **Report** the tag, the release URL and the back-merge pull request URL.
