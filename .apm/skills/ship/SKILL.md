---
name: ship
description: |
  Ship changes through branches and pull requests or cut a versioned release for
  proulxdev/totem. Use when asked to commit and push changes, open or merge a PR,
  check CI status, or bump and tag a release.
---

# Ship

## Ship changes via PR

1. Confirm local checks pass before committing:
   ```sh
   cargo fmt --all --check
   cargo clippy --all-targets -- -D warnings
   cargo test --all-targets --locked
   apm audit --ci --no-policy
   git ls-files -z | xargs -0 betterleaks fs --log-level=warn --redact --no-banner --
   ```
2. Branch off an up-to-date `main` using a descriptive prefix (`fix/...`, `feat/...`, `docs/...`, `chore/...`). If uncommitted edits are already in the working tree, create the branch before pulling or switching.
   ```sh
   git checkout -b fix/short-description
   ```
3. Stage only the files for each logical change and create atomic Conventional Commits (`cog.toml`, ~50–60 character subject lines, no `--no-verify`). Keep tests passing at each commit.
4. Push the branch and open a PR targeting `main`:
   ```sh
   git push -u origin <branch>
   gh pr create --base main --head <branch> --fill
   ```
5. Wait for all 5 required checks (`Format`, `Clippy`, `Test (ubuntu-latest)`, `Test (macos-latest)`, `Test (windows-latest)`):
   ```sh
   gh pr checks --watch
   ```
   If GitHub has not registered the check runs immediately after `gh pr create`, wait a few seconds and retry `gh pr checks --watch`.
6. If any CI check fails, fix the issue on the same branch, verify locally, commit, and push again.
7. Once all checks pass, merge via rebase (or `--squash` if requested) and delete the branch:
   ```sh
   gh pr merge --rebase --delete-branch
   git checkout main
   git pull --ff-only
   ```
   Never use `gh pr merge --admin`.

## Cut a release (`vX.Y.Z`)

1. Start from a clean, up-to-date `main` (`git checkout main && git pull --ff-only`).
2. Preview the resolved version bump:
   ```sh
   mise exec -- cog bump --auto --dry-run
   ```
3. Create the release branch and run `cog bump` (this updates `Cargo.toml`, `Cargo.lock`, `apm.yml`, and `CHANGELOG.md`, and runs `cog.toml` pre-bump hooks):
   ```sh
   git checkout -b release/vX.Y.Z
   mise exec -- cog bump --auto
   ```
4. Delete the temporary local tag on the branch so the tag is only created on `main` after merge, then push the release branch without tags:
   ```sh
   git tag -d vX.Y.Z
   git push --no-follow-tags -u origin release/vX.Y.Z
   ```
5. Open the release PR, wait for checks, and merge into `main`:
   ```sh
   gh pr create --base main --head release/vX.Y.Z --title "chore(version): vX.Y.Z" --body "Release vX.Y.Z"
   gh pr checks --watch
   gh pr merge --rebase --delete-branch
   ```
6. Pull the merged commit on `main`, create the annotated tag, and push it to trigger `.github/workflows/release.yml`:
   ```sh
   git checkout main
   git pull --ff-only
   git tag -a vX.Y.Z -m "vX.Y.Z"
   git push origin vX.Y.Z
   ```
7. Confirm the release workflow run starts cleanly:
   ```sh
   gh run list --workflow release.yml --limit 3
   ```
