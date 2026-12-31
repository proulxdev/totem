---
description: "Guidelines for atomic commits with short subject lines."
applyTo: "**"
---

# Commit Guidelines

- Split unrelated work into atomic commits (one logical change each) and keep tests passing at each commit.
- Follow `cog.toml` (Conventional Commits, imperative mood, no trailing period); keep subjects concise (~50–60 chars) and put extra detail in the body.
- Stage only the files for that commit—avoid blanket `git add .` or `-A`.
- Never use `--no-verify`, and don't push or rewrite history (`--amend`, etc.) unless asked.
