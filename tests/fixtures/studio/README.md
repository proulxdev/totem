# Studio Binary Fixtures

Drop real `.rbxm` files exported from **Roblox Studio** (`Save to File...`) into this directory to test Totem against live Studio binary properties such as:

- `MeshPart` (`MeshContent`, `TextureContent`, `PhysicsData`, `PhysicalConfigData` `SharedString`s)
- `SurfaceAppearance` (`ColorMap`, `MetalnessMap`, `NormalMap`, `RoughnessMap`)
- `WeldConstraint` (`Part0Internal` / `Part1Internal`, `CFrame0`, `CFrame1`)
- `Motor6D`, `Attachment`, `Bone`, `RopeConstraint`, `PointLight`
- `PivotOffset`, `WorldPivotData`, `Attributes`, and `Tags`

The integration test `studio_property_parity_and_studio_fixture_auto_discovery` in `tests/integration_tests.rs` automatically discovers every `.rbxm` file in this directory and verifies:

1. `totem validate` succeeds (or respects configured banned-class rules)
2. `totem hydrate` -> `totem dehydrate` -> `totem hydrate` round-trips cleanly
3. `totem promote` preserves all `SharedString`, `Content`, `OptionalCFrame`, `Ref`, `Attributes`, and `Tags` properties intact

Checked-in fixtures:
- `totem_pole.rbxm`: Studio-serialized `TotemPole` model (`PrimaryPart` + `PivotOffset`, `Part` and `WedgePart` sections, `WeldConstraint`s, `Attachment` + `PointLight`, `ObjectValue`, `Attributes`, and `Tags`).
