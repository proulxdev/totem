---
description: Run the humanizer skill as a strict copyedit on human-facing documentation prose
applyTo: "**/*.md"
---

When writing or editing human-facing prose (`README.md`, docs, guides, and release notes), apply the `humanizer` skill as a strict copyedit:

- Use only verified facts from this repository (source files, configuration, tests, and observed command output). Never invent examples, benchmarks, flags, or claims.
- Leave code blocks, JSON snippets, CLI flags and command invocations, file paths, Mermaid diagrams, and link targets untouched.
- Keep technical details accurate and concise; remove filler, promotional phrasing, and conversational leftovers.
