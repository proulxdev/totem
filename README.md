# totem

[![CI](https://img.shields.io/github/actions/workflow/status/proulxdev/totem/ci.yml?branch=main&style=flat-square)](https://github.com/proulxdev/totem/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/proulxdev/totem?style=flat-square)](https://github.com/proulxdev/totem/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg?style=flat-square)](./LICENSE)

Offline prefab builder for Fully Managed Rojo projects.

In a [Fully Managed Rojo](https://create.roblox.com/docs/projects/rojo/fully-managed) project, built places don't have Package links, so changing a shared `.rbxm` leaves placed copies out of date. The Roblox docs give two options:

- **Markers swapped at runtime:** Updating the asset updates every placement, but in Studio you only see bare markers while building a level, and a script has to swap them in when the game runs.
- **Full copies in each level:** You see the real models in Studio, but changing a shared asset means updating copies across every level by hand.

Totem moves that swap to build time. Keep each reusable model once in `assets/prefabs/` and drop empty `Model` markers with a `PrefabId` attribute into your maps. Run `totem hydrate` to expand them into the `.rbxl` before opening Studio or publishing, and run `totem dehydrate` before `rojo syncback` so the expanded instances aren't saved into your map files.

## Install

Requires Rojo `7.7.1+`.

- **mise:** add `"github:proulxdev/totem" = "0.1.0"` to `mise.toml`
- **Rokit:** `rokit add proulxdev/totem`
- **Prebuilt binaries:** download from [GitHub Releases](https://github.com/proulxdev/totem/releases) (`macos-aarch64`, `macos-x86_64`, `windows-x86_64`, `linux-x86_64`, `linux-aarch64`)
- **From source:** `cargo install --path . --locked`

## Usage

1. Create `totem.toml` at your project root:

   ```bash
   totem init
   ```

2. Save reusable models as single-root `.rbxm` files under `assets/prefabs/` (for example, `assets/prefabs/buildings/cabin.rbxm`).

3. In your map, add an empty `Model` under `Workspace/Maps/...` and give it a string attribute `PrefabId = "buildings/cabin"`.

4. Build the place, edit in Studio, and sync back:

   ```bash
   rojo build -o build/raw.rbxl
   totem hydrate --input build/raw.rbxl --output build/game.rbxl

   # Open build/game.rbxl in Roblox Studio, make edits, and save

   totem dehydrate --input build/game.rbxl --output build/dehydrated.rbxl
   rojo syncback --input build/dehydrated.rbxl
   ```

For release builds, pass `--release` to `totem hydrate`. That skips the `ServerStorage/_TotemPalette` folder and dev tracking attributes.

### Lifecycle

#### Main loop

```mermaid
flowchart TD
    assets["assets/ + src/"] -->|"rojo build"| raw["raw.rbxl"]
    raw --> hydrate(["totem hydrate"])
    prefabs["assets/prefabs/**/*.rbxm"] --> hydrate
    hydrate --> game["game.rbxl"]
    game -->|"Edit in Roblox Studio"| dehydrate(["totem dehydrate"])
    dehydrate -->|"exit code 0"| dehydrated["dehydrated.rbxl"]
    dehydrated -->|"rojo syncback"| assets
```

#### Exit codes and modified prefabs

```mermaid
flowchart TD
    cmd(["totem hydrate / dehydrate / promote"]) --> status{"Exit code"}

    status -->|"0: success"| ok["Proceed to next step (warnings allowed)"]
    status -->|"1: error"| err["Abort: config, validation, prefab cycle, missing prefab, or I/O error"]
    status -->|"2: dirty child"| dirty{"Dirty child: keep or discard?"}

    dirty -->|"Keep & propagate"| promote(["totem promote"])
    promote -->|"exit code 0"| updated[".rbxm updated; re-run dehydrate"]

    dirty -->|"Discard child edits"| force(["totem dehydrate --force"])
    force -->|"exit code 0"| restored["Keeps map edits; next hydrate restores prefab"]

    dirty -->|"Undo in Studio"| undo["Revert edit in game.rbxl and re-save"]
```

In Studio, you can move, rotate, rename, or change root `Attributes` and `Tags` on any placed prefab.

If you change parts or properties inside a placed prefab (a "dirty child"), `totem dehydrate` stops with exit code `2` and prints what changed so `rojo syncback` doesn't lose your work on the next build:

- **Keep the edit for every copy:** Run `totem promote --input build/game.rbxl --instance "Workspace/Maps/Village/Cabin_01"`, then run `dehydrate` again.
- **Keep other map edits and drop the prefab edit:** Check the diff with `totem dehydrate --input build/game.rbxl --output build/dehydrated.rbxl --dry-run`, then re-run with `--force`. The next `hydrate` restores that model from `assets/prefabs/`.
- **Undo in Studio:** Revert the edit in `build/game.rbxl` and re-save.

## Commands

Global flags: `--config <PATH>` (defaults to `./totem.toml`) and `--format text` or `--format json`.

| Command | What it does |
| --- | --- |
| `totem init [--force]` | Write a default `totem.toml`. |
| `totem hydrate --input <RAW_RBXL> --output <GAME_RBXL> [--release] [--dry-run]` | Expand `PrefabId` markers and validate the place. |
| `totem dehydrate --input <GAME_RBXL> --output <DEHYDRATED_RBXL> [--force] [--dry-run]` | Collapse placed prefabs back into markers for `rojo syncback`. |
| `totem promote --input <GAME_RBXL> --instance <PATH> [--id <ID>] [--keep-root-overrides] [--dry-run]` | Save a placed model (or edits inside one) back to `assets/prefabs/<id>.rbxm`. |
| `totem validate [--input <PATH>] [PATHS...]` | Check `.rbxl` and `.rbxm` files for banned classes, prefab cycles, missing prefabs, and broken internal refs. |

## Rules and configuration

- Each `.rbxm` under `assets/prefabs/` must have one top-level `Model`. Prefabs may nest other `PrefabId` models (cycles are rejected), and internal references (`PrimaryPart`, welds, constraints, `ObjectValue`) must stay within each prefab's own subtree (parents may reference a nested prefab `Model` itself, not instances inside it).
- When editing a nested prefab inside a placed parent prefab, `totem promote` the innermost modified prefab first before promoting its parent. Always save composite prefabs with `totem promote` rather than Studio's **Save to File...** so nested prefabs collapse into stubs instead of keeping inherited defaults as sticky overrides.
- Set `PrimaryPart` (or `WorldPivot`) on shared models so placements line up predictably.
- Add `"ServerStorage/_TotemPalette"` to `syncbackRules.ignoreTrees` in your Rojo project config (even though `totem dehydrate` strips `_TotemPalette` automatically) so `rojo syncback` can safely manage `ServerStorage` alongside `Workspace/Maps`, `Lighting`, `SoundService`, and `StarterGui`.
- Edit `totem.toml` (created by `totem init`) to change `prefab_dir`, `search_roots`, `palette`, or `validation.banned_classes`.

## License

Licensed under the [MIT License](LICENSE).
