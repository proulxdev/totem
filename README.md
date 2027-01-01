# totem

[![CI](https://img.shields.io/github/actions/workflow/status/proulxdev/totem/ci.yml?branch=main&style=flat-square)](https://github.com/proulxdev/totem/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/proulxdev/totem?style=flat-square)](https://github.com/proulxdev/totem/releases)
[![Crates.io](https://img.shields.io/crates/v/totem?style=flat-square)](https://crates.io/crates/totem)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg?style=flat-square)](#license)

Reusable Roblox Models for Rojo without Cloud Packages.

In a [Fully Managed Rojo](https://create.roblox.com/docs/projects/rojo/fully-managed) project, built places don't have Package links, so changing a shared `.rbxm` leaves placed copies out of date. The Roblox docs give two options:

- **Markers swapped at runtime:** Updating the asset updates every placement, but in Studio you only see bare markers while building a level, and a script has to swap them in when the game runs.
- **Full copies in each level:** You see the real models in Studio, but changing a shared asset means updating copies across every level by hand.

Totem moves that swap to build time. Store one copy of each reusable model in `assets/prefabs/` and drop empty `Model` markers with a `PrefabId` attribute into your maps. Run `totem hydrate` to expand them into the `.rbxl` before opening Studio or publishing, and run `totem dehydrate` before `rojo syncback` so the expanded instances aren't saved into your map files.

## Install

Requires Rojo `7.7.1+`.

- **Cargo:** `cargo install totem --locked`
- **mise:** `mise use github:proulxdev/totem`
- **Rokit:** `rokit add proulxdev/totem`
- **Prebuilt binaries:** download from [GitHub Releases](https://github.com/proulxdev/totem/releases) (`macos-aarch64`, `macos-x86_64`, `windows-x86_64`, `linux-x86_64`, `linux-aarch64`)
- **From source:** `cargo install --path . --locked`

## Usage

1. Create `totem.toml` at your project root:

   ```bash
   totem init
   ```

2. Save reusable models as single-root `.rbxm` files under `assets/prefabs/` (for example, `assets/prefabs/buildings/cabin.rbxm`).

3. Place prefabs in your map (`Workspace/Maps/...`) in one of two ways: add an empty `Model` with a string attribute `PrefabId = "buildings/cabin"`, or run a dev `totem hydrate` and duplicate a hydrated model from `ServerStorage/_TotemPalette` into `Workspace/Maps/...` in Studio. Rename the placed copy if you like; `totem dehydrate` collapses it back into a marker.

4. Build the place, edit in Studio, and sync back:

   ```bash
   rojo build build.project.json -o build/raw.rbxl
   totem hydrate --input build/raw.rbxl --output build/game.rbxl

   # Open build/game.rbxl in Roblox Studio, make edits, and save
   # Optional: live-sync Luau code safely while editing (uses code-only default.project.json)
   rojo serve

   totem dehydrate --input build/game.rbxl --output build/dehydrated.rbxl
   rojo syncback syncback.project.json --input build/dehydrated.rbxl
   ```

For release builds, pass `--release` to `totem hydrate` to skip `ServerStorage/_TotemPalette` and dev tracking attributes while baking each prefab directly into `build/game.rbxl`.

### Recommended Rojo `.project.json` setup

Split your Rojo config across three static `.project.json` files so live syncing never wipes hydrated maps and `rojo syncback` never overwrites `src/`. Add `build/` to your project's `.gitignore` so intermediate `.rbxl` files stay untracked.

1. **`default.project.json` (live code sync with `rojo serve`):**

   In Rojo, `$ignoreUnknownInstances` defaults to `false` on `$path` nodes and does not apply recursively down subtrees. Mounting `Workspace/Maps` here causes `rojo serve` to reconcile dehydrated stubs on disk and delete hydrated prefab children in Studio. For the same reason, do not put a bare `$path` on `ServerStorage` without `"$ignoreUnknownInstances": true` (mount child folders such as `ServerStorage/Art` instead), or `rojo serve` will delete `ServerStorage/_TotemPalette`.

   ```jsonc
   {
     "name": "my-game",
     "tree": {
       "$className": "DataModel",
       // Your code, packages, and service $properties (no Workspace/Maps or assets/prefabs)
       "Workspace": {
         "$className": "Workspace",
         "$properties": { "StreamingEnabled": true }
       }
     }
   }
   ```

2. **`build.project.json` (full place build with `rojo build`):**

   Keep shared entries in the same order as `default.project.json` for easy diffs, and keep `assets/prefabs/` outside the project tree so static map prefabs aren't duplicated into `ReplicatedStorage`. If scripts clone Studio-authored assets at runtime (such as models in `ReplicatedStorage/Art`), mount those folders in both `build.project.json` and `syncback.project.json`.

   ```jsonc
   {
     "name": "my-game",
     "tree": {
       "$className": "DataModel",
       // Same code, packages, and service $properties as default.project.json
       "Workspace": {
         "$className": "Workspace",
         "$properties": { "StreamingEnabled": true },
         "Maps": { "$path": "assets/maps" }
       }
     }
   }
   ```

3. **`syncback.project.json` (Studio snapshot import with `rojo syncback`):**

   Scope strictly to Studio-authored containers such as `Workspace/Maps`. Never include `src/`, packages, or `Terrain` (`Rojo 7.7.1` drops `VoxelGridAssetContentMap`, and Totem bans `Terrain` inside prefabs and `search_roots`). Check `ignoreProperties` against an untouched Studio save with `rojo syncback syncback.project.json --input build/dehydrated.rbxl --dry-run --list` after Studio or Rojo updates.

   ```json
   {
     "name": "my-game",
     "tree": {
       "$className": "DataModel",
       "Workspace": {
         "$className": "Workspace",
         "Maps": { "$path": "assets/maps" }
       }
     },
     "syncbackRules": {
       "syncCurrentCamera": false,
       "syncUnscriptable": true,
       "ignoreTrees": ["ServerStorage/_TotemPalette"],
       "ignoreProperties": {
         "Instance": [
           "SerializedOverrides",
           "ExplorerIconContent",
           "SlimNormalizationData",
           "UniqueId"
         ]
       }
     }
   }
   ```

### Lifecycle

#### Main loop

```mermaid
flowchart TD
    assets["assets/ + src/"] -->|"rojo build build.project.json"| raw["raw.rbxl"]
    raw --> hydrate(["totem hydrate"])
    prefabs["assets/prefabs/**/*.rbxm"] --> hydrate
    hydrate --> game["game.rbxl"]
    game -->|"Edit in Roblox Studio (optional: rojo serve)"| dehydrate(["totem dehydrate"])
    dehydrate -->|"exit code 0"| dehydrated["dehydrated.rbxl"]
    dehydrated -->|"rojo syncback syncback.project.json"| assets
```

#### Exit codes and modified prefabs

```mermaid
flowchart TD
    cmd(["totem dehydrate / promote"]) --> status{"Exit code"}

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

- Each `.rbxm` under `assets/prefabs/` must have one top-level `Model`. Prefabs can nest other `PrefabId` models without cycles. Internal references (`PrimaryPart`, welds, constraints, `ObjectValue`) must stay within each prefab's subtree; a parent prefab may reference a nested prefab's root `Model`, not instances inside it.
- `Script`, `LocalScript`, and `ModuleScript` are banned by default inside prefabs and `search_roots` (normal scripts elsewhere in the place are unaffected). Edit `validation.banned_classes` in `totem.toml` if you need embedded scripts.
- When editing a nested prefab inside a placed parent prefab, run `totem promote` on the innermost modified prefab before promoting its parent. Save composite prefabs with `totem promote` rather than Studio's **Save to File...** so nested prefabs collapse into stubs instead of keeping inherited defaults as sticky overrides.
- Set `PrimaryPart` (or `WorldPivot`) on shared models so placements line up predictably.
- For `.rbxm` files under `assets/prefabs/` and `assets/maps/` in regular Git, use `rbx-merge` (`rbx-merge install --write-gitattributes` once per repo, plus `rbx-merge install` per clone) for text diffs and three-way property merges. Reserve Git LFS for source art (`.fbx`, `.psd`, textures).
- Edit `totem.toml` (created by `totem init`) to change `prefab_dir`, `attribute_name`, `search_roots`, `palette`, or `validation.banned_classes`.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
