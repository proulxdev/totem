# totem

[![CI](https://img.shields.io/github/actions/workflow/status/proulxdev/totem/ci.yml?branch=main&style=flat-square)](https://github.com/proulxdev/totem/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/proulxdev/totem?style=flat-square)](https://github.com/proulxdev/totem/releases)
[![Crates.io](https://img.shields.io/crates/v/totem?style=flat-square)](https://crates.io/crates/totem)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg?style=flat-square)](#license)

Build-time `.rbxm` prefab links for Rojo without Roblox Packages or runtime scripts.

In a [Fully Managed Rojo](https://create.roblox.com/docs/projects/rojo/fully-managed) project, built `.rbxl` places have no `PackageLink` instances. Editing a shared `.rbxm` under `ReplicatedStorage/ManagedContent/Art` or `assets/prefabs/` leaves placed copies inside `Workspace/Areas` or `Workspace/Maps` out of date. The Roblox docs describe two options:

- **Markers swapped at runtime:** Updating the shared asset updates every placement, but builders only see bare placeholder parts in Studio, `ReplicatedStorage` holds every template model at runtime, and a script must clone models into place on startup.
- **Full copies in each map:** Builders see real models in Studio, but updating a shared asset requires replacing copies across every map by hand.

Totem moves that swap to build time. Store one canonical `.rbxm` per reusable model in `assets/prefabs/` and drop `Model` markers with a `PrefabId` attribute into your maps. `totem hydrate` expands every marker into full geometry with aligned pivots and internal `Ref` properties before you open Studio or publish. `totem dehydrate` collapses unchanged placements back into pivot stubs before `rojo syncback` so duplicated models are never committed to map files.

| Approach | Real models in Studio | Updating source updates all maps | No runtime swap script | Works in Git (no Roblox Packages) |
| --- | --- | --- | --- | --- |
| Full copies in maps (`Workspace/Areas`) | Yes | No | Yes | Yes |
| Tagged markers + runtime script | No (bare parts) | Yes | No | Yes |
| Roblox Packages (`PackageLink`) | Yes | Yes | Yes | No |
| **Totem (`totem hydrate` / `dehydrate`)** | **Yes** | **Yes** | **Yes** | **Yes** |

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

   Defaults are `prefab_dir = "assets/prefabs"` and `search_roots = ["Workspace/Maps"]`. If your project already uses `Workspace/Areas` or `ManagedContent/Art`, change those fields in `totem.toml`.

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

For release builds, pass `--release` to `totem hydrate` to omit `ServerStorage/_TotemPalette` and dev tracking attributes while baking each prefab directly into `build/game.rbxl`.

### Rojo `.project.json` setup: `default.project.json` vs `build.project.json` vs `syncback.project.json`

Split your Rojo config across three static `.project.json` files so `rojo serve` never wipes hydrated maps, `rojo build` applies `.rbxm` and `MeshPart` changes, and `rojo syncback` never overwrites `src/`. Add `build/` to your project's `.gitignore` so intermediate `.rbxl` files stay untracked.

| File | Command | Owns | Why it is separate |
| --- | --- | --- | --- |
| `default.project.json` | `rojo serve` | Luau scripts, packages, service `$properties` | Avoids reconciling dehydrated stubs over hydrated Studio maps or wiping `ServerStorage/_TotemPalette` |
| `build.project.json` | `rojo build` | Full place tree including `Workspace/Maps` | Writes the `.rbxl` on disk so `.rbxm`, `MeshPart.MeshId`, and CSG changes take effect |
| `syncback.project.json` | `rojo syncback` | Studio-authored containers (`Workspace/Maps`) | Imports map edits back to disk without touching `src/` or `Terrain` |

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

   Keep shared entries in the same order as `default.project.json` for easy diffs, and keep `assets/prefabs/` outside the project tree so static map prefabs aren't duplicated into `ReplicatedStorage`. If scripts clone Studio-authored assets at runtime (such as models in `ReplicatedStorage/Art`), mount those folders in both `build.project.json` and `syncback.project.json`. Rebuild with `rojo build` whenever `.rbxm` or `MeshPart` assets change, because `rojo serve` runs over the Studio plugin API and cannot update `MeshPart.MeshId`, Terrain, or CSG geometry.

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

In Studio, builders can move, rotate, rename, or edit root `Attributes` and `Tags` on any placed prefab, and `totem dehydrate` preserves those per-placement overrides on the marker stub.

If someone modifies parts or child properties inside a placed prefab (a "dirty child"), `totem dehydrate` stops with exit code `2` and prints what changed. This prevents accidental model drift across shared assets and stops `rojo syncback` from overwriting local edits on the next build:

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
| `totem validate [--input <PATH>] [PATHS...]` | Check `.rbxl` and `.rbxm` files for banned classes, prefab cycles, missing prefabs, and ref integrity. |

### CI validation and keeping scripts out of art

Run `totem validate` in GitHub Actions or local hooks to block scripts and unsupported instances inside builder models and maps:

```bash
totem validate --format json assets/prefabs build/game.rbxl
```

By default, `totem validate` (and `totem hydrate`) rejects `Script`, `LocalScript`, `ModuleScript`, `PackageLink`, `Terrain`, `UnionOperation`, `NegateOperation`, `PartOperation`, `EditableImage`, `EditableMesh`, and `BaseWrap` inside `assets/prefabs/` and configured `search_roots`, while leaving normal scripts under `ServerScriptService`, `ReplicatedStorage`, and `StarterPlayer` unaffected. It also checks prefab cycles, missing `PrefabId` targets, duplicate `UniqueId` values, and dangling internal `Ref` properties.

## Rules and configuration

- Each `.rbxm` under `assets/prefabs/` must have one top-level `Model`. Prefabs can nest other `PrefabId` models (up to 32 levels deep) without cycles. Internal references (`PrimaryPart`, welds, constraints, `ObjectValue`) must stay within each prefab's subtree; a parent prefab may reference a nested prefab's root `Model`, not instances inside it.
- `Script`, `LocalScript`, and `ModuleScript` are banned by default inside prefabs and `search_roots` (normal scripts elsewhere in the place are unaffected). Edit `validation.banned_classes` in `totem.toml` if you need embedded scripts.
- When editing a nested prefab inside a placed parent prefab, run `totem promote` on the innermost modified prefab before promoting its parent. Save composite prefabs with `totem promote` rather than Studio's **Save to File...** so nested prefabs collapse into stubs instead of keeping inherited defaults as sticky overrides.
- Set `PrimaryPart` (or `WorldPivot`) on shared models so placements line up predictably.
- For `.rbxm` files under `assets/prefabs/` and `assets/maps/` in regular Git, use `rbx-merge` (`rbx-merge install --write-gitattributes` once per repo, plus `rbx-merge install` per clone) for text diffs and three-way property merges. Because `totem dehydrate` reduces placements to lightweight stubs, map files stay small and conflict less often. Reserve Git LFS for source art (`.fbx`, `.psd`, textures).
- Edit `totem.toml` (created by `totem init`) to change `prefab_dir`, `attribute_name`, `search_roots`, `palette`, or `validation.banned_classes`.

## FAQ

### How does build-time hydration compare to runtime marker scripts and `StreamingEnabled`?

With runtime marker scripts, `ReplicatedStorage` holds every template model, Studio maps show bare placeholder parts instead of real geometry, and a startup script clones models into `Workspace` while clients rely on `ModelStreamingMode` workarounds. With `totem hydrate`, static models are baked directly into `Workspace` in the `.rbxl` before Studio opens or CI publishes (with `--release` removing `ServerStorage/_TotemPalette` and dev tracking attributes), so `StreamingEnabled` treats placed prefabs like any other prebuilt static geometry with no startup cloning pass.

### Why use Totem instead of a custom Lune marker-swap script?

A small script that clones `.rbxm` files to marker `CFrame`s quickly runs into edge cases once maps are edited in Studio. Totem handles `PrimaryPart` and `WorldPivot` transform math, recursive nested prefabs with cycle detection, internal `Ref` remapping across welds, constraints, and `ObjectValue` instances, `TotemChildHash` drift detection before `rojo syncback`, `totem promote` for saving in-context Studio edits back to `.rbxm`, `ServerStorage/_TotemPalette` palette generation, and `totem validate` checks.

### Can I use Totem with `Workspace/Areas` and `ManagedContent/Art`?

Yes. Totem's defaults use `assets/prefabs/` and `Workspace/Maps` so static map prefabs stay out of `ReplicatedStorage` and are not duplicated into runtime client memory. If an existing project uses `Workspace/Areas` or `src/ReplicatedStorage/ManagedContent/Art`, update `totem.toml`:

```toml
prefab_dir = "src/ReplicatedStorage/ManagedContent/Art"
search_roots = ["Workspace/Areas"]
```

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
