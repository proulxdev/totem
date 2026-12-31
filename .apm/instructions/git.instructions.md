---
description: "Git workflow, atomic commit, and release rules."
applyTo: "**"
---

# Git Workflow

- **One logical change per commit:** Split unrelated work into atomic commits and keep each commit passing.
- **Short subject line:** Follow `cog.toml` (Conventional Commits). Keep the first line concise (~50–60 chars) and put extra detail in the body.
- **Stage deliberately:** Stage only the files for that commit—avoid blanket `git add .` or `-A`.
- **Never push directly to `main`:** All changes land via short-lived branches and PRs (`Protect main` enforces this).
- **Respect hooks and rules:** Never use `--no-verify` or `gh pr merge --admin`, and don't push, merge, or tag unless asked.
- **Use the `ship` skill:** When asked to ship changes or cut a release, follow `.apm/skills/ship/SKILL.md`.
