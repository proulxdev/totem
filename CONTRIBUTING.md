# Contributing

All changes to `main` go through pull requests. Direct pushes to `main` are blocked by the `Protect main` repository ruleset, and linear history is required.

## Commit format

Commits follow [Conventional Commits](https://www.conventionalcommits.org/) as configured in `cog.toml`. Keep subject lines imperative, concise (around 50 to 60 characters), and without a trailing period. Put extra context in the commit body, split unrelated work into separate atomic commits, and stage only the files for each commit.

You can check commit messages locally with `cog check`.

## Local checks

Run these checks before pushing:

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets --locked
apm audit --ci --no-policy
git ls-files -z | xargs -0 betterleaks fs --log-level=warn --redact --no-banner --
```

Opt-in local integration tests that invoke Rojo or Roblox Studio are marked `#[ignore]` and run with `cargo test --test integration_tests -- --ignored --test-threads=1`.

## Branch and PR workflow

1. Branch off an up-to-date `main` (for example `fix/...`, `feat/...`, `docs/...`, or `chore/...`).
2. Make atomic commits and verify local checks pass.
3. Push the branch and open a pull request targeting `main`.
4. Wait for the five required CI checks (`Format`, `Clippy`, `Test (ubuntu-latest)`, `Test (macos-latest)`, and `Test (windows-latest)`) to pass.
5. Merge using **Rebase and merge** or **Squash and merge** (merge commits are disabled, and merged branches are deleted automatically).

## Releases

Releases use `cog.toml` and `.github/workflows/release.yml`:

1. From an up-to-date `main`, check the next version with `mise exec -- cog bump --auto --dry-run`.
2. Create `release/vX.Y.Z`, run `mise exec -- cog bump --auto`, delete the temporary local `vX.Y.Z` tag (`git tag -d vX.Y.Z`), and push `release/vX.Y.Z` with `--no-follow-tags`.
3. Open a PR for `release/vX.Y.Z`, wait for all required checks to pass, and rebase-merge it into `main`.
4. Check out `main`, pull with `--ff-only`, tag `git tag -a vX.Y.Z -m "vX.Y.Z"`, and push `git push origin vX.Y.Z` to trigger `.github/workflows/release.yml`.
