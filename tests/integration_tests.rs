use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use rbx_dom_weak::{InstanceBuilder, WeakDom, ustr};
use rbx_types::{
    Attributes, CFrame, Color3, Content, Matrix3, Ref, SharedString, Tags, UniqueId, Variant,
    Vector3,
};
use serde::Deserialize;
use tempfile::TempDir;

use totem::cframe::{
    approx_eq_cframe, approx_eq_mat3, approx_eq_vec3, determinant, from_euler_angles_xyz,
    from_orientation_yxz, inverse_cframe, mul_cframe, mul_mat, transpose_mat,
};
use totem::config::TotemConfig;
use totem::diagnostics::CommandReport;
use totem::dom::{
    ROJO_ID_ATTR, ROJO_TARGET_PRIMARY_PART_ATTR, TOTEM_CHILD_HASH_ATTR, TOTEM_PIVOT_NAME,
    find_dangling_refs, find_instance_by_path, get_attr_string, get_attributes, get_cframe,
    get_part_size, get_raw_string_attr, get_tags, is_base_part, read_binary_file,
    resolve_model_pivot, set_model_world_pivot, write_binary_file_atomic,
};
use totem::hash::{TOTEM_CHILD_HASH_PREFIX, compute_child_hash};

fn assert_valid_child_hash_format(hash: &str) {
    assert!(
        hash.starts_with(TOTEM_CHILD_HASH_PREFIX),
        "TotemChildHash must use '{TOTEM_CHILD_HASH_PREFIX}' prefix, got '{hash}'"
    );
    assert_eq!(
        hash.len(),
        47,
        "TotemChildHash must be 47 chars (<= 50 Studio Play limit), got {} ('{hash}')",
        hash.len()
    );
    assert!(
        hash.len() <= 50,
        "TotemChildHash exceeds Studio 50-char limit: '{hash}'"
    );
    let is_bare_64_hex = hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
    assert!(
        !is_bare_64_hex,
        "TotemChildHash must not be bare 64-char hex: '{hash}'"
    );
    let payload = &hash[TOTEM_CHILD_HASH_PREFIX.len()..];
    assert_eq!(
        decode_base64(payload).len(),
        32,
        "TotemChildHash base64 payload must decode to 32 bytes: '{hash}'"
    );
}

// ---------------------------------------------------------------------------
// Programmatic Test Fixture Helpers (100% offline, rbx_dom_weak + rbx_binary)
// ---------------------------------------------------------------------------

struct FixtureRepo {
    dir: TempDir,
}

impl FixtureRepo {
    fn new() -> Self {
        let dir = TempDir::new().expect("create tempdir");
        fs::create_dir_all(dir.path().join("assets/prefabs")).unwrap();
        fs::create_dir_all(dir.path().join("build")).unwrap();
        Self { dir }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn write_config(&self, toml_body: &str) -> PathBuf {
        let path = self.path().join("totem.toml");
        fs::write(&path, toml_body).unwrap();
        path
    }

    fn write_prefab(&self, id: &str, dom: &WeakDom) -> PathBuf {
        let mut p = self.path().join("assets/prefabs");
        for seg in id.split('/') {
            p.push(seg);
        }
        p.set_extension("rbxm");
        let root_children = dom.root().children();
        write_binary_file_atomic(&p, dom, root_children, false).unwrap();
        p
    }

    fn write_place(&self, rel: &str, dom: &WeakDom) -> PathBuf {
        let p = self.path().join(rel);
        write_binary_file_atomic(&p, dom, dom.root().children(), false).unwrap();
        p
    }

    fn cmd(&self) -> Command {
        let mut c = assert_cmd::cargo::cargo_bin_cmd!("totem");
        c.current_dir(self.path());
        c
    }
}

fn make_part(name: &str, size: Vector3, cf: CFrame) -> InstanceBuilder {
    InstanceBuilder::new("Part")
        .with_name(name)
        .with_property("Size", size)
        .with_property("CFrame", cf)
        .with_property("Anchored", true)
        .with_property("Color", Color3::new(0.4, 0.5, 0.6))
}

fn make_stub(
    name: &str,
    prefab_id: &str,
    pivot: CFrame,
    extra_attrs: Vec<(&str, Variant)>,
    tags: Vec<&str>,
) -> InstanceBuilder {
    let mut attrs = Attributes::new();
    attrs.insert(
        "PrefabId".to_string(),
        Variant::String(prefab_id.to_string()),
    );
    for (k, v) in extra_attrs {
        attrs.insert(k.to_string(), v);
    }

    let pivot_part = InstanceBuilder::new("Part")
        .with_name(TOTEM_PIVOT_NAME)
        .with_property("Anchored", true)
        .with_property("CanCollide", false)
        .with_property("CanTouch", false)
        .with_property("CanQuery", false)
        .with_property("CastShadow", false)
        .with_property("Transparency", 1.0_f32)
        .with_property("Size", Vector3::new(0.2, 0.2, 0.2))
        .with_property("CFrame", pivot);
    let pivot_ref = pivot_part.referent();

    let mut model = InstanceBuilder::new("Model")
        .with_name(name)
        .with_property("Attributes", attrs)
        .with_property("PrimaryPart", pivot_ref)
        .with_property("WorldPivotData", Variant::OptionalCFrame(Some(pivot)))
        .with_child(pivot_part);

    if !tags.is_empty() {
        model = model.with_property(
            "Tags",
            Tags::from(tags.into_iter().map(str::to_owned).collect::<Vec<_>>()),
        );
    }
    model
}

fn make_base_place_with_map(map_name: &str) -> (WeakDom, Ref) {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let ws = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
    let maps = dom.insert(ws, InstanceBuilder::new("Folder").with_name("Maps"));
    let map = dom.insert(maps, InstanceBuilder::new("Folder").with_name(map_name));
    let _ss = dom.insert(dom.root_ref(), InstanceBuilder::new("ServerStorage"));
    (dom, map)
}

fn build_barricade_prefab(with_unique_ids: bool) -> WeakDom {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let mut attrs = Attributes::new();
    attrs.insert("MaxHealth".to_string(), Variant::Int32(100));
    attrs.insert(
        "Category".to_string(),
        Variant::String("Defense".to_string()),
    );

    let model_ref = dom.insert(
        dom.root_ref(),
        InstanceBuilder::new("Model")
            .with_name("Barricade")
            .with_property("Attributes", attrs)
            .with_property("Tags", Tags::from(vec!["Cover".to_string()])),
    );

    let plank_a = dom.insert(
        model_ref,
        make_part(
            "PlankA",
            Vector3::new(4.0, 1.0, 0.5),
            CFrame::new(Vector3::new(0.0, 0.5, 0.0), Matrix3::identity()),
        )
        .with_property(
            "PivotOffset",
            CFrame::new(Vector3::new(0.0, -0.5, 0.0), Matrix3::identity()),
        ),
    );
    let plank_b = dom.insert(
        model_ref,
        make_part(
            "PlankB",
            Vector3::new(4.0, 1.0, 0.5),
            CFrame::new(
                Vector3::new(0.0, 1.5, 0.5),
                from_euler_angles_xyz(0.2, 0.0, 0.0),
            ),
        ),
    );

    let att0 = dom.insert(
        plank_a,
        InstanceBuilder::new("Attachment")
            .with_name("Att0")
            .with_property(
                "CFrame",
                CFrame::new(Vector3::new(1.0, 0.25, 0.0), Matrix3::identity()),
            ),
    );
    let att1 = dom.insert(
        plank_b,
        InstanceBuilder::new("Attachment")
            .with_name("Att1")
            .with_property(
                "CFrame",
                CFrame::new(Vector3::new(-1.0, 0.0, 0.25), Matrix3::identity()),
            ),
    );
    let _mesh = dom.insert(
        plank_a,
        InstanceBuilder::new("SpecialMesh")
            .with_name("Mesh")
            .with_property("Scale", Vector3::new(1.2, 0.8, 1.0)),
    );

    let _weld = dom.insert(
        plank_a,
        InstanceBuilder::new("WeldConstraint")
            .with_name("Weld")
            .with_property("Part0", plank_a)
            .with_property("Part1", plank_b),
    );
    let _motor = dom.insert(
        plank_a,
        InstanceBuilder::new("Motor6D")
            .with_name("Hinge")
            .with_property("Part0", plank_a)
            .with_property("Part1", plank_b),
    );
    let _rope = dom.insert(
        plank_a,
        InstanceBuilder::new("RopeConstraint")
            .with_name("Rope")
            .with_property("Attachment0", att0)
            .with_property("Attachment1", att1),
    );
    let _obj_val = dom.insert(
        model_ref,
        InstanceBuilder::new("ObjectValue")
            .with_name("MainPlankRef")
            .with_property("Value", plank_b),
    );

    dom.get_by_ref_mut(model_ref)
        .unwrap()
        .properties
        .insert(ustr("PrimaryPart"), Variant::Ref(plank_a));

    if with_unique_ids {
        let refs: Vec<Ref> = dom.descendants().map(|i| i.referent()).collect();
        for r in refs {
            if r != dom.root_ref() {
                let uid = UniqueId::now().unwrap();
                dom.get_by_ref_mut(r)
                    .unwrap()
                    .properties
                    .insert(ustr("UniqueId"), Variant::UniqueId(uid));
            }
        }
    }

    dom
}

fn build_guard_post_prefab() -> WeakDom {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let model_ref = dom.insert(
        dom.root_ref(),
        InstanceBuilder::new("Model")
            .with_name("GuardPost")
            .with_property(
                "WorldPivotData",
                Variant::OptionalCFrame(Some(CFrame::identity())),
            ),
    );

    let _floor = dom.insert(
        model_ref,
        make_part(
            "Floor",
            Vector3::new(6.0, 0.5, 6.0),
            CFrame::new(Vector3::new(0.0, 0.25, 0.0), Matrix3::identity()),
        ),
    );
    let _roof = dom.insert(
        model_ref,
        make_part(
            "Roof",
            Vector3::new(6.0, 0.5, 6.0),
            CFrame::new(Vector3::new(0.0, 4.0, 0.0), Matrix3::identity()),
        ),
    );
    dom
}

fn parse_report(stdout: &[u8]) -> CommandReport {
    serde_json::from_slice(stdout).expect("stdout must be valid CommandReport JSON")
}

// ---------------------------------------------------------------------------
// 1. CFrame & Pivot Math Tests
// ---------------------------------------------------------------------------

#[test]
fn cframe_inverse_and_orthogonality() {
    let rotations = [
        (0.0, 0.0, 0.0),
        (0.3, -1.1, 2.4),
        (
            std::f64::consts::FRAC_PI_2,
            0.0,
            -std::f64::consts::FRAC_PI_4,
        ),
        (-2.2, 1.57, 0.8),
    ];

    for (i, &(rx, ry, rz)) in rotations.iter().enumerate() {
        let rot = from_euler_angles_xyz(rx, ry, rz);
        let rtr = mul_mat(transpose_mat(rot), rot);
        assert!(
            approx_eq_mat3(rtr, Matrix3::identity(), 1e-5),
            "R^T * R != I for case {i}"
        );
        let det = determinant(rot);
        assert!((det - 1.0).abs() < 1e-5, "det(R)={det} != 1 for case {i}");

        let cf = CFrame::new(Vector3::new((i as f32) * 3.5 - 2.0, 12.25, -7.5), rot);
        let inv = inverse_cframe(cf);
        let prod = mul_cframe(cf, inv);
        assert!(
            approx_eq_cframe(prod, CFrame::identity(), 1e-4),
            "cf * cf^-1 != Identity for case {i}: {prod:?}"
        );
    }
}

#[test]
fn pivot_precedence_rules() {
    // 1. PrimaryPart + PivotOffset wins over WorldPivotData
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let model = dom.insert(
        dom.root_ref(),
        InstanceBuilder::new("Model").with_property(
            "WorldPivotData",
            Variant::OptionalCFrame(Some(CFrame::new(
                Vector3::new(99.0, 99.0, 99.0),
                Matrix3::identity(),
            ))),
        ),
    );
    let part_cf = CFrame::new(
        Vector3::new(10.0, 2.0, -4.0),
        from_euler_angles_xyz(0.0, std::f64::consts::FRAC_PI_2, 0.0),
    );
    let pivot_offset = CFrame::new(Vector3::new(0.0, -1.0, 0.0), Matrix3::identity());
    let primary = dom.insert(
        model,
        make_part("Base", Vector3::new(2.0, 2.0, 2.0), part_cf)
            .with_property("PivotOffset", pivot_offset),
    );
    dom.get_by_ref_mut(model)
        .unwrap()
        .properties
        .insert(ustr("PrimaryPart"), Variant::Ref(primary));

    let expected_primary_pivot = mul_cframe(part_cf, pivot_offset);
    assert!(approx_eq_cframe(
        resolve_model_pivot(&dom, model),
        expected_primary_pivot,
        1e-5
    ));

    // 2. Clear PrimaryPart -> falls back to WorldPivotData
    dom.get_by_ref_mut(model)
        .unwrap()
        .properties
        .remove(&ustr("PrimaryPart"));
    let expected_wp = CFrame::new(Vector3::new(99.0, 99.0, 99.0), Matrix3::identity());
    assert!(approx_eq_cframe(
        resolve_model_pivot(&dom, model),
        expected_wp,
        1e-5
    ));

    // 3. Clear WorldPivotData -> falls back to world-aligned AABB center
    dom.get_by_ref_mut(model)
        .unwrap()
        .properties
        .remove(&ustr("WorldPivotData"));
    let _other = dom.insert(
        model,
        make_part(
            "Other",
            Vector3::new(2.0, 2.0, 2.0),
            CFrame::new(Vector3::new(14.0, 6.0, 0.0), Matrix3::identity()),
        ),
    );
    let aabb_pivot = resolve_model_pivot(&dom, model);
    assert!(approx_eq_vec3(
        aabb_pivot.position,
        Vector3::new(12.0, 4.0, -2.0),
        1e-5
    ));
    assert!(approx_eq_mat3(
        aabb_pivot.orientation,
        Matrix3::identity(),
        1e-5
    ));
}

#[test]
fn rigid_body_invariance_under_hydration() {
    let repo = FixtureRepo::new();
    let barricade = build_barricade_prefab(false);
    repo.write_prefab("props/barricade", &barricade);

    let (mut place, map) = make_base_place_with_map("Arena");
    let target_pivot = CFrame::new(
        Vector3::new(-40.0, 15.0, 32.0),
        from_orientation_yxz(0.35, -1.1, 0.72),
    );
    place.insert(
        map,
        make_stub("Stamp", "props/barricade", target_pivot, vec![], vec![]),
    );
    repo.write_place("raw.rbxl", &place);

    repo.cmd()
        .args(["hydrate", "--input", "raw.rbxl", "--output", "game.rbxl"])
        .assert()
        .success();

    let hydrated = read_binary_file(&repo.path().join("game.rbxl")).unwrap();
    let stamp_ref = find_instance_by_path(&hydrated, "Workspace/Maps/Arena/Stamp").unwrap();

    // Canonical pair relative transform
    let can_root = barricade.root().children()[0];
    let can_a = barricade
        .descendants_of(can_root)
        .find(|i| i.name == "PlankA")
        .unwrap();
    let can_b = barricade
        .descendants_of(can_root)
        .find(|i| i.name == "PlankB")
        .unwrap();
    let rel_before = mul_cframe(
        inverse_cframe(get_cframe(can_a).unwrap()),
        get_cframe(can_b).unwrap(),
    );

    let hyd_a = hydrated
        .descendants_of(stamp_ref)
        .find(|i| i.name == "PlankA")
        .unwrap();
    let hyd_b = hydrated
        .descendants_of(stamp_ref)
        .find(|i| i.name == "PlankB")
        .unwrap();
    let rel_after = mul_cframe(
        inverse_cframe(get_cframe(hyd_a).unwrap()),
        get_cframe(hyd_b).unwrap(),
    );

    assert!(
        approx_eq_cframe(rel_before, rel_after, 1e-4),
        "rigid body relative transform drifted: before={rel_before:?}, after={rel_after:?}"
    );
}

// ---------------------------------------------------------------------------
// 2. Cloning & Ref Isolation Tests
// ---------------------------------------------------------------------------

#[test]
fn cloning_ref_and_unique_id_isolation_across_three_stamps() {
    let repo = FixtureRepo::new();
    let barricade = build_barricade_prefab(true);
    repo.write_prefab("props/barricade", &barricade);

    let (mut place, map) = make_base_place_with_map("Warehouse");
    for idx in 0..3 {
        let cf = CFrame::new(
            Vector3::new((idx as f32) * 20.0, 0.0, 0.0),
            from_euler_angles_xyz(0.0, idx as f64 * 0.4, 0.0),
        );
        place.insert(
            map,
            make_stub(&format!("B_{idx}"), "props/barricade", cf, vec![], vec![]),
        );
    }
    repo.write_place("raw.rbxl", &place);

    repo.cmd()
        .args(["hydrate", "--input", "raw.rbxl", "--output", "game.rbxl"])
        .assert()
        .success();

    let hydrated = read_binary_file(&repo.path().join("game.rbxl")).unwrap();
    let mut seen_refs_per_stamp: Vec<HashSet<Ref>> = Vec::new();
    let mut all_unique_ids = HashSet::new();

    for idx in 0..3 {
        let stamp_ref =
            find_instance_by_path(&hydrated, &format!("Workspace/Maps/Warehouse/B_{idx}")).unwrap();
        let stamp_refs: HashSet<Ref> = hydrated
            .descendants_of(stamp_ref)
            .map(|i| i.referent())
            .collect();

        for prev in &seen_refs_per_stamp {
            assert!(
                prev.is_disjoint(&stamp_refs),
                "stamps must not share any Ref"
            );
        }

        for inst in hydrated.descendants_of(stamp_ref) {
            if let Some(Variant::UniqueId(uid)) = inst.properties.get(&ustr("UniqueId"))
                && !uid.is_nil()
            {
                assert!(
                    all_unique_ids.insert(*uid),
                    "colliding UniqueId across stamps: {uid}"
                );
            }
            for (&prop_name, val) in &inst.properties {
                if let Variant::Ref(target) = val
                    && target.is_some()
                {
                    assert!(
                        stamp_refs.contains(target),
                        "stamp {idx} {}.{} points outside own subtree",
                        inst.name,
                        prop_name
                    );
                }
            }
        }
        seen_refs_per_stamp.push(stamp_refs);
    }
}

// ---------------------------------------------------------------------------
// 3. Nested Prefabs, Cycle/Boundary Guards & Whole-Model Transform Invariance
// ---------------------------------------------------------------------------

#[test]
fn nested_prefab_multi_level_hydration_overrides_and_bottom_up_promote() {
    let repo = FixtureRepo::new();

    // Level 0 (leaf): props/sandbag with PrimaryPart, custom attribute, and tag
    let mut sandbag_dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let sb_root = sandbag_dom.insert(
        sandbag_dom.root_ref(),
        InstanceBuilder::new("Model")
            .with_name("Sandbag")
            .with_property("Tags", Variant::Tags(Tags::from(vec!["Sand".to_string()])))
            .with_property(
                "Attributes",
                Variant::Attributes({
                    let mut a = Attributes::new();
                    a.insert("Material".to_string(), Variant::String("Cloth".to_string()));
                    a.insert("MaxHealth".to_string(), Variant::Int32(50));
                    a
                }),
            ),
    );
    let bag_part = sandbag_dom.insert(
        sb_root,
        make_part(
            "Bag",
            Vector3::new(2.0, 1.0, 1.2),
            CFrame::new(Vector3::new(0.0, 0.5, 0.0), Matrix3::identity()),
        )
        .with_property(
            "PivotOffset",
            CFrame::new(Vector3::new(0.0, -0.5, 0.0), Matrix3::identity()),
        ),
    );
    sandbag_dom
        .get_by_ref_mut(sb_root)
        .unwrap()
        .properties
        .insert(ustr("PrimaryPart"), Variant::Ref(bag_part));
    repo.write_prefab("props/sandbag", &sandbag_dom);

    // Level 1: props/barricade containing nested Sandbag_L marker with attribute & tag override
    let mut barricade_dom = build_barricade_prefab(false);
    let bar_root = barricade_dom.root().children()[0];
    let sandbag_rel_cf = CFrame::new(
        Vector3::new(-1.5, 0.0, 1.0),
        from_euler_angles_xyz(0.0, 0.4, 0.0),
    );
    barricade_dom.insert(
        bar_root,
        make_stub(
            "Sandbag_L",
            "props/sandbag",
            sandbag_rel_cf,
            vec![("MaxHealth", Variant::Int32(250))],
            vec!["Left"],
        ),
    );
    repo.write_prefab("props/barricade", &barricade_dom);

    // Level 2: rooms/guard_post containing FrontBarricade + ObjectValue -> FrontBarricade + Sandbag_Corner (diamond DAG)
    let mut gp_dom = build_guard_post_prefab();
    let gp_root = gp_dom.root().children()[0];
    let bar_rel_cf = CFrame::new(
        Vector3::new(2.0, 0.5, 0.0),
        from_euler_angles_xyz(0.0, std::f64::consts::FRAC_PI_2, 0.0),
    );
    let front_bar_ref = gp_dom.insert(
        gp_root,
        make_stub(
            "FrontBarricade",
            "props/barricade",
            bar_rel_cf,
            vec![],
            vec![],
        ),
    );
    gp_dom.insert(
        gp_root,
        InstanceBuilder::new("ObjectValue")
            .with_name("BarricadeRef")
            .with_property("Value", front_bar_ref),
    );
    let corner_cf = CFrame::new(
        Vector3::new(-2.0, 0.5, -2.0),
        from_euler_angles_xyz(0.0, -0.5, 0.0),
    );
    gp_dom.insert(
        gp_root,
        make_stub(
            "Sandbag_Corner",
            "props/sandbag",
            corner_cf,
            vec![
                ("Side", Variant::String("West".to_string())),
                ("MaxHealth", Variant::Int32(75)),
            ],
            vec!["CornerTag"],
        ),
    );
    let right_cf = CFrame::new(
        Vector3::new(2.0, 0.5, -2.0),
        from_euler_angles_xyz(0.0, 0.5, 0.0),
    );
    gp_dom.insert(
        gp_root,
        make_stub(
            "Sandbag_Right",
            "props/sandbag",
            right_cf,
            vec![
                ("Side", Variant::String("East".to_string())),
                ("MaxHealth", Variant::Int32(120)),
            ],
            vec!["RightTag"],
        ),
    );
    repo.write_prefab("rooms/guard_post", &gp_dom);

    // validate passes on nested + diamond DAG catalog
    repo.cmd()
        .args(["validate", "assets/prefabs"])
        .assert()
        .success();

    // Place two GuardPosts at arbitrary rotations/translations
    let (mut place, map) = make_base_place_with_map("Citadel");
    let gp1_cf = CFrame::new(
        Vector3::new(18.0, 4.0, -12.0),
        from_orientation_yxz(0.15, 0.9, -0.1),
    );
    let gp2_cf = CFrame::new(
        Vector3::new(-30.0, 0.0, 22.0),
        from_orientation_yxz(-0.1, -1.2, 0.2),
    );
    place.insert(
        map,
        make_stub(
            "GP_01",
            "rooms/guard_post",
            gp1_cf,
            vec![("Sector", Variant::String("North".to_string()))],
            vec!["VIP"],
        ),
    );
    place.insert(
        map,
        make_stub("GP_02", "rooms/guard_post", gp2_cf, vec![], vec![]),
    );
    repo.write_place("raw.rbxl", &place);

    // Hydrate in dev mode
    let out_hyd = repo
        .cmd()
        .args([
            "--format",
            "json",
            "hydrate",
            "--input",
            "raw.rbxl",
            "--output",
            "game.rbxl",
        ])
        .output()
        .unwrap();
    assert_eq!(out_hyd.status.code(), Some(0));
    let hyd_report = parse_report(&out_hyd.stdout);
    assert_eq!(hyd_report.summary["hydrated"], 10);

    // Check hydrated hierarchy, transforms, ObjectValue ref, overrides, and _TotemPalette
    let game = read_binary_file(&repo.path().join("game.rbxl")).unwrap();
    let gp1_ref = find_instance_by_path(&game, "Workspace/Maps/Citadel/GP_01").unwrap();
    let fb_ref =
        find_instance_by_path(&game, "Workspace/Maps/Citadel/GP_01/FrontBarricade").unwrap();
    let sb_l_ref = find_instance_by_path(
        &game,
        "Workspace/Maps/Citadel/GP_01/FrontBarricade/Sandbag_L",
    )
    .unwrap();
    let sb_l_bag_ref = find_instance_by_path(
        &game,
        "Workspace/Maps/Citadel/GP_01/FrontBarricade/Sandbag_L/Bag",
    )
    .unwrap();
    let sb_c_ref =
        find_instance_by_path(&game, "Workspace/Maps/Citadel/GP_01/Sandbag_Corner").unwrap();
    let sb_r_ref =
        find_instance_by_path(&game, "Workspace/Maps/Citadel/GP_01/Sandbag_Right").unwrap();
    let ref_obj =
        find_instance_by_path(&game, "Workspace/Maps/Citadel/GP_01/BarricadeRef").unwrap();

    // Two sibling placements of the same PrefabId keep distinct overrides without cross-talk
    let sb_c_inst = game.get_by_ref(sb_c_ref).unwrap();
    let sb_r_inst = game.get_by_ref(sb_r_ref).unwrap();
    assert_eq!(get_raw_string_attr(sb_c_inst, "Side"), Some("West"));
    assert_eq!(get_raw_string_attr(sb_r_inst, "Side"), Some("East"));
    assert_eq!(
        get_attributes(sb_c_inst).unwrap().get("MaxHealth"),
        Some(&Variant::Int32(75))
    );
    assert_eq!(
        get_attributes(sb_r_inst).unwrap().get("MaxHealth"),
        Some(&Variant::Int32(120))
    );
    assert_eq!(
        get_tags(sb_c_inst).unwrap().iter().collect::<Vec<&str>>(),
        vec!["CornerTag", "Sand"]
    );
    assert_eq!(
        get_tags(sb_r_inst).unwrap().iter().collect::<Vec<&str>>(),
        vec!["RightTag", "Sand"]
    );

    assert_eq!(
        game.get_by_ref(ref_obj)
            .unwrap()
            .properties
            .get(&ustr("Value")),
        Some(&Variant::Ref(fb_ref))
    );

    // Verify exact composed world CFrame of deeply nested Bag: gp1_cf * bar_rel_cf * sandbag_rel_cf * local_bag_cf
    let local_bag_cf = CFrame::new(Vector3::new(0.0, 0.5, 0.0), Matrix3::identity());
    let expected_bag_cf = mul_cframe(
        gp1_cf,
        mul_cframe(bar_rel_cf, mul_cframe(sandbag_rel_cf, local_bag_cf)),
    );
    let actual_bag_cf = get_cframe(game.get_by_ref(sb_l_bag_ref).unwrap()).unwrap();
    assert!(
        approx_eq_cframe(actual_bag_cf, expected_bag_cf, 1e-3),
        "deeply nested Sandbag Bag transform mismatch: actual={actual_bag_cf:?}, expected={expected_bag_cf:?}"
    );
    assert!(approx_eq_cframe(
        resolve_model_pivot(&game, sb_c_ref),
        mul_cframe(gp1_cf, corner_cf),
        1e-3
    ));

    // Nested overrides + inherited canonical attrs/tags
    let sb_l_inst = game.get_by_ref(sb_l_ref).unwrap();
    assert_eq!(
        get_attributes(sb_l_inst).unwrap().get("MaxHealth"),
        Some(&Variant::Int32(250))
    );
    assert_eq!(get_raw_string_attr(sb_l_inst, "Material"), Some("Cloth"));
    let sb_l_tags: Vec<&str> = get_tags(sb_l_inst).unwrap().iter().collect();
    assert_eq!(sb_l_tags, vec!["Left", "Sand"]);
    let gp1_hash = get_attr_string(
        get_attributes(game.get_by_ref(gp1_ref).unwrap()).unwrap(),
        TOTEM_CHILD_HASH_ATTR,
    )
    .unwrap()
    .expect("GP_01 TotemChildHash");
    assert_valid_child_hash_format(gp1_hash);
    let sb_l_hash = get_attr_string(get_attributes(sb_l_inst).unwrap(), TOTEM_CHILD_HASH_ATTR)
        .unwrap()
        .expect("Sandbag_L TotemChildHash");
    assert_valid_child_hash_format(sb_l_hash);

    // Palette entry for rooms/guard_post also expands nested models
    let pal_ref = find_instance_by_path(&game, "ServerStorage/_TotemPalette").unwrap();
    let pal_gp_ref = game
        .get_by_ref(pal_ref)
        .unwrap()
        .children()
        .iter()
        .copied()
        .find(|&r| game.get_by_ref(r).unwrap().name == "rooms/guard_post")
        .expect("palette entry rooms/guard_post");
    assert!(
        game.descendants_of(pal_gp_ref)
            .any(|i| i.name == "Sandbag_L")
            && game.descendants_of(pal_gp_ref).any(|i| i.name == "Bag")
    );

    // Validate hydrated place passes cleanly
    repo.cmd()
        .args(["validate", "--input", "game.rbxl"])
        .assert()
        .success();

    // Release mode strips TotemChildHash at every nested depth and omits palette
    repo.cmd()
        .args([
            "hydrate",
            "--input",
            "raw.rbxl",
            "--output",
            "release.rbxl",
            "--release",
        ])
        .assert()
        .success();
    let rel_dom = read_binary_file(&repo.path().join("release.rbxl")).unwrap();
    for path in [
        "Workspace/Maps/Citadel/GP_01",
        "Workspace/Maps/Citadel/GP_01/FrontBarricade",
        "Workspace/Maps/Citadel/GP_01/FrontBarricade/Sandbag_L",
    ] {
        let inst = rel_dom
            .get_by_ref(find_instance_by_path(&rel_dom, path).unwrap())
            .unwrap();
        assert!(
            get_attributes(inst)
                .unwrap()
                .get(TOTEM_CHILD_HASH_ATTR)
                .is_none(),
            "release mode leaked TotemChildHash on {path}"
        );
    }

    // Whole-model rigid transform of GP_01 dehydrates cleanly (exit 0) and collapses outermost GP_01
    let mut moved = read_binary_file(&repo.path().join("game.rbxl")).unwrap();
    let moved_gp1 = find_instance_by_path(&moved, "Workspace/Maps/Citadel/GP_01").unwrap();
    let shift = CFrame::new(
        Vector3::new(12.0, 2.0, -5.0),
        from_euler_angles_xyz(0.0, 0.8, 0.0),
    );
    let moved_desc: Vec<Ref> = moved
        .descendants_of(moved_gp1)
        .map(|i| i.referent())
        .collect();
    for r in moved_desc {
        let inst = moved.get_by_ref_mut(r).unwrap();
        if is_base_part(inst.class.as_str())
            && let Some(Variant::CFrame(cf)) = inst.properties.get(&ustr("CFrame")).cloned()
        {
            inst.properties
                .insert(ustr("CFrame"), Variant::CFrame(mul_cframe(shift, cf)));
        } else if inst.class == "Model"
            && let Some(Variant::OptionalCFrame(Some(wp))) =
                inst.properties.get(&ustr("WorldPivotData")).cloned()
        {
            inst.properties.insert(
                ustr("WorldPivotData"),
                Variant::OptionalCFrame(Some(mul_cframe(shift, wp))),
            );
        }
    }
    repo.write_place("moved.rbxl", &moved);
    repo.cmd()
        .args([
            "dehydrate",
            "--input",
            "moved.rbxl",
            "--output",
            "dehydrated_moved.rbxl",
        ])
        .assert()
        .success();

    let dehyd_moved = read_binary_file(&repo.path().join("dehydrated_moved.rbxl")).unwrap();
    let gp1_stub = find_instance_by_path(&dehyd_moved, "Workspace/Maps/Citadel/GP_01").unwrap();
    assert_eq!(
        dehyd_moved.get_by_ref(gp1_stub).unwrap().children().len(),
        1
    );
    assert!(
        find_instance_by_path(&dehyd_moved, "Workspace/Maps/Citadel/GP_01/FrontBarricade").is_err()
    );

    // Edit innermost Sandbag_L/Bag -> dehydrate flags ONLY Sandbag_L with exit 2
    let mut dirty_inner = read_binary_file(&repo.path().join("game.rbxl")).unwrap();
    let dirty_bag = find_instance_by_path(
        &dirty_inner,
        "Workspace/Maps/Citadel/GP_01/FrontBarricade/Sandbag_L/Bag",
    )
    .unwrap();
    dirty_inner
        .get_by_ref_mut(dirty_bag)
        .unwrap()
        .properties
        .insert(ustr("Size"), Variant::Vector3(Vector3::new(3.5, 1.5, 1.5)));
    repo.write_place("dirty_inner.rbxl", &dirty_inner);

    let out_dirty_inner = repo
        .cmd()
        .args([
            "--format",
            "json",
            "dehydrate",
            "--input",
            "dirty_inner.rbxl",
            "--output",
            "should_not_exist.rbxl",
        ])
        .output()
        .unwrap();
    assert_eq!(out_dirty_inner.status.code(), Some(2));
    let dirty_report = parse_report(&out_dirty_inner.stdout);
    assert_eq!(dirty_report.diagnostics.len(), 1);
    assert_eq!(
        dirty_report.diagnostics[0].instance_path,
        "Workspace/Maps/Citadel/GP_01/FrontBarricade/Sandbag_L"
    );

    // Promoting parent FrontBarricade or GP_01 BEFORE promoting Sandbag_L fails with exit 2 (DIRTY_CHILD)
    for parent_path in [
        "Workspace/Maps/Citadel/GP_01/FrontBarricade",
        "Workspace/Maps/Citadel/GP_01",
    ] {
        let out_blocked = repo
            .cmd()
            .args([
                "--format",
                "json",
                "promote",
                "--input",
                "dirty_inner.rbxl",
                "--instance",
                parent_path,
            ])
            .output()
            .unwrap();
        assert_eq!(out_blocked.status.code(), Some(2), "for {parent_path}");
        assert_eq!(
            parse_report(&out_blocked.stdout).diagnostics[0].code,
            "DIRTY_CHILD"
        );
    }

    // Promote innermost Sandbag_L first -> succeeds and clears dehydrate cleanly without re-hydrating!
    repo.cmd()
        .args([
            "promote",
            "--input",
            "dirty_inner.rbxl",
            "--instance",
            "Workspace/Maps/Citadel/GP_01/FrontBarricade/Sandbag_L",
        ])
        .assert()
        .success();
    repo.cmd()
        .args([
            "dehydrate",
            "--input",
            "dirty_inner.rbxl",
            "--output",
            "dehyd_after_inner.rbxl",
        ])
        .assert()
        .success();

    // Edit middle/outer GuardPost (Floor.Size + FrontBarricade attribute override) -> promote GP_01
    let mut dirty_outer = read_binary_file(&repo.path().join("dirty_inner.rbxl")).unwrap();
    let floor_ref =
        find_instance_by_path(&dirty_outer, "Workspace/Maps/Citadel/GP_01/Floor").unwrap();
    dirty_outer
        .get_by_ref_mut(floor_ref)
        .unwrap()
        .properties
        .insert(ustr("Size"), Variant::Vector3(Vector3::new(8.0, 0.5, 8.0)));
    let fb_edit =
        find_instance_by_path(&dirty_outer, "Workspace/Maps/Citadel/GP_01/FrontBarricade").unwrap();
    if let Some(Variant::Attributes(attrs)) = dirty_outer
        .get_by_ref_mut(fb_edit)
        .unwrap()
        .properties
        .get_mut(&ustr("Attributes"))
    {
        attrs.insert("Slot".to_string(), Variant::String("Primary".to_string()));
    }
    let sb_r_edit =
        find_instance_by_path(&dirty_outer, "Workspace/Maps/Citadel/GP_01/Sandbag_Right").unwrap();
    if let Some(Variant::Attributes(attrs)) = dirty_outer
        .get_by_ref_mut(sb_r_edit)
        .unwrap()
        .properties
        .get_mut(&ustr("Attributes"))
    {
        attrs.insert("MaxHealth".to_string(), Variant::Int32(180));
    }
    repo.write_place("dirty_outer.rbxl", &dirty_outer);

    let out_outer_dirty = repo
        .cmd()
        .args([
            "--format",
            "json",
            "dehydrate",
            "--input",
            "dirty_outer.rbxl",
            "--output",
            "should_not_exist_2.rbxl",
        ])
        .output()
        .unwrap();
    assert_eq!(out_outer_dirty.status.code(), Some(2));
    let outer_report = parse_report(&out_outer_dirty.stdout);
    assert_eq!(outer_report.diagnostics.len(), 1);
    assert_eq!(
        outer_report.diagnostics[0].instance_path,
        "Workspace/Maps/Citadel/GP_01"
    );
    assert!(outer_report.diagnostics[0].message.contains("Floor.Size"));
    assert!(
        outer_report.diagnostics[0]
            .message
            .contains("FrontBarricade.Attributes.Slot")
    );
    assert!(
        outer_report.diagnostics[0]
            .message
            .contains("Sandbag_Right.Attributes.MaxHealth"),
        "got: {}",
        outer_report.diagnostics[0].message
    );

    // Promote GP_01 -> collapses nested models in guard_post.rbxm to stubs, keeps overrides, strips canonical defaults
    repo.cmd()
        .args([
            "promote",
            "--input",
            "dirty_outer.rbxl",
            "--instance",
            "Workspace/Maps/Citadel/GP_01",
        ])
        .assert()
        .success();

    let promoted_gp =
        read_binary_file(&repo.path().join("assets/prefabs/rooms/guard_post.rbxm")).unwrap();
    let prom_gp_root = promoted_gp.root().children()[0];
    let prom_fb_ref = find_instance_by_path(&promoted_gp, "GuardPost/FrontBarricade").unwrap();
    let prom_fb = promoted_gp.get_by_ref(prom_fb_ref).unwrap();
    // Collapsed to _TotemPivot stub in guard_post.rbxm
    assert_eq!(prom_fb.children().len(), 1);
    assert_eq!(
        promoted_gp.get_by_ref(prom_fb.children()[0]).unwrap().name,
        TOTEM_PIVOT_NAME
    );
    // Kept custom override Slot="Primary", stripped canonical defaults from props/barricade
    let prom_fb_attrs = get_attributes(prom_fb).unwrap();
    assert_eq!(get_raw_string_attr(prom_fb, "Slot"), Some("Primary"));
    assert!(prom_fb_attrs.get("Category").is_none());
    assert!(prom_fb_attrs.get(TOTEM_CHILD_HASH_ATTR).is_none());
    // Outer placement overrides (Sector="North", tag "VIP") did NOT leak into guard_post.rbxm
    let prom_gp_inst = promoted_gp.get_by_ref(prom_gp_root).unwrap();
    assert_eq!(prom_gp_inst.name, "GuardPost");
    assert!(
        get_attributes(prom_gp_inst)
            .and_then(|a| a.get("Sector"))
            .is_none()
    );

    // Dehydrate & re-hydrate -> both Sandbag Bag.Size and GuardPost Floor.Size + Slot propagate to GP_02
    repo.cmd()
        .args([
            "dehydrate",
            "--input",
            "dirty_outer.rbxl",
            "--output",
            "dehyd_final.rbxl",
        ])
        .assert()
        .success();
    repo.cmd()
        .args([
            "hydrate",
            "--input",
            "dehyd_final.rbxl",
            "--output",
            "rehyd_final.rbxl",
        ])
        .assert()
        .success();

    let rehyd = read_binary_file(&repo.path().join("rehyd_final.rbxl")).unwrap();
    let gp2_floor = find_instance_by_path(&rehyd, "Workspace/Maps/Citadel/GP_02/Floor").unwrap();
    assert!(approx_eq_vec3(
        get_part_size(rehyd.get_by_ref(gp2_floor).unwrap()).unwrap(),
        Vector3::new(8.0, 0.5, 8.0),
        1e-3
    ));
    let gp2_bag = find_instance_by_path(
        &rehyd,
        "Workspace/Maps/Citadel/GP_02/FrontBarricade/Sandbag_L/Bag",
    )
    .unwrap();
    assert!(approx_eq_vec3(
        get_part_size(rehyd.get_by_ref(gp2_bag).unwrap()).unwrap(),
        Vector3::new(3.5, 1.5, 1.5),
        1e-3
    ));
    let gp2_corner_bag =
        find_instance_by_path(&rehyd, "Workspace/Maps/Citadel/GP_02/Sandbag_Corner/Bag").unwrap();
    assert!(approx_eq_vec3(
        get_part_size(rehyd.get_by_ref(gp2_corner_bag).unwrap()).unwrap(),
        Vector3::new(3.5, 1.5, 1.5),
        1e-3
    ));
    let gp2_fb =
        find_instance_by_path(&rehyd, "Workspace/Maps/Citadel/GP_02/FrontBarricade").unwrap();
    assert_eq!(
        get_raw_string_attr(rehyd.get_by_ref(gp2_fb).unwrap(), "Slot"),
        Some("Primary")
    );
    let gp2_corner =
        find_instance_by_path(&rehyd, "Workspace/Maps/Citadel/GP_02/Sandbag_Corner").unwrap();
    let gp2_right =
        find_instance_by_path(&rehyd, "Workspace/Maps/Citadel/GP_02/Sandbag_Right").unwrap();
    assert_eq!(
        get_raw_string_attr(rehyd.get_by_ref(gp2_corner).unwrap(), "Side"),
        Some("West")
    );
    assert_eq!(
        get_attributes(rehyd.get_by_ref(gp2_corner).unwrap())
            .unwrap()
            .get("MaxHealth"),
        Some(&Variant::Int32(75))
    );
    assert_eq!(
        get_raw_string_attr(rehyd.get_by_ref(gp2_right).unwrap(), "Side"),
        Some("East")
    );
    assert_eq!(
        get_attributes(rehyd.get_by_ref(gp2_right).unwrap())
            .unwrap()
            .get("MaxHealth"),
        Some(&Variant::Int32(180))
    );
}

#[test]
fn nested_prefab_safety_limits_and_uncollapsed_warning() {
    // 1. Depth limit (> 32) rejected cleanly with PREFAB_DEPTH_EXCEEDED
    let repo_depth = FixtureRepo::new();
    repo_depth.write_prefab("chain/n33", &build_guard_post_prefab());
    for lvl in (0..=32).rev() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.insert(
            dom.root_ref(),
            InstanceBuilder::new("Model")
                .with_name(format!("N{lvl}"))
                .with_property(
                    "WorldPivotData",
                    Variant::OptionalCFrame(Some(CFrame::identity())),
                ),
        );
        dom.insert(
            root,
            make_stub(
                "Child",
                &format!("chain/n{}", lvl + 1),
                CFrame::identity(),
                vec![],
                vec![],
            ),
        );
        repo_depth.write_prefab(&format!("chain/n{lvl}"), &dom);
    }

    let out_depth_val = repo_depth
        .cmd()
        .args(["--format", "json", "validate", "assets/prefabs"])
        .output()
        .unwrap();
    assert_eq!(out_depth_val.status.code(), Some(1));
    assert!(
        parse_report(&out_depth_val.stdout)
            .diagnostics
            .iter()
            .any(|d| d.code == "PREFAB_DEPTH_EXCEEDED")
    );

    let out_depth_single = repo_depth
        .cmd()
        .args([
            "--format",
            "json",
            "validate",
            repo_depth
                .path()
                .join("assets/prefabs/chain/n0.rbxm")
                .to_str()
                .unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out_depth_single.status.code(), Some(1));
    assert!(
        parse_report(&out_depth_single.stdout)
            .diagnostics
            .iter()
            .any(|d| d.code == "PREFAB_DEPTH_EXCEEDED")
    );

    // 2. Exponential binary diamond DAG (depth 20 -> >2M expanded nodes) fails cleanly without OOM
    let repo_exp = FixtureRepo::new();
    repo_exp.write_prefab("dag/l20", &build_guard_post_prefab());
    for lvl in (0..20).rev() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.insert(
            dom.root_ref(),
            InstanceBuilder::new("Model")
                .with_name(format!("D{lvl}"))
                .with_property(
                    "WorldPivotData",
                    Variant::OptionalCFrame(Some(CFrame::identity())),
                ),
        );
        dom.insert(
            root,
            make_stub(
                "Left",
                &format!("dag/l{}", lvl + 1),
                CFrame::identity(),
                vec![],
                vec![],
            ),
        );
        dom.insert(
            root,
            make_stub(
                "Right",
                &format!("dag/l{}", lvl + 1),
                CFrame::new(Vector3::new(10.0, 0.0, 0.0), Matrix3::identity()),
                vec![],
                vec![],
            ),
        );
        repo_exp.write_prefab(&format!("dag/l{lvl}"), &dom);
    }

    let out_exp = repo_exp
        .cmd()
        .args(["--format", "json", "validate", "assets/prefabs"])
        .output()
        .unwrap();
    assert_eq!(out_exp.status.code(), Some(1));
    assert!(
        parse_report(&out_exp.stdout)
            .diagnostics
            .iter()
            .any(|d| d.code == "PREFAB_EXPANSION_LIMIT")
    );

    // 3. Uncollapsed nested prefab inside canonical .rbxm warns (exit 0)
    let repo_warn = FixtureRepo::new();
    repo_warn.write_prefab("props/barricade", &build_barricade_prefab(false));
    let mut uncollapsed_dom = build_guard_post_prefab();
    let root = uncollapsed_dom.root().children()[0];
    let bar = uncollapsed_dom.insert(
        root,
        make_stub(
            "Barricade",
            "props/barricade",
            CFrame::identity(),
            vec![],
            vec![],
        ),
    );
    uncollapsed_dom.insert(
        bar,
        make_part(
            "ExtraPlank",
            Vector3::new(2.0, 1.0, 1.0),
            CFrame::identity(),
        ),
    );
    let warn_path = repo_warn.write_prefab("rooms/manual_save", &uncollapsed_dom);

    let out_warn = repo_warn
        .cmd()
        .args(["--format", "json", "validate", warn_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out_warn.status.code(), Some(0));
    let warn_report = parse_report(&out_warn.stdout);
    assert_eq!(warn_report.summary["errors"], 0);
    assert_eq!(warn_report.summary["warnings"], 1);
    assert!(
        warn_report
            .diagnostics
            .iter()
            .any(|d| d.code == "UNCOLLAPSED_NESTED_PREFAB")
    );
}

#[test]
fn nested_prefab_cycles_missing_targets_and_cross_boundary_refs() {
    // 1. Cycle detection: A -> B -> A and self-cycle C -> C
    let repo = FixtureRepo::new();
    let mut a_dom = build_guard_post_prefab();
    let a_root = a_dom.root().children()[0];
    a_dom.insert(
        a_root,
        make_stub("NeedB", "rooms/b", CFrame::identity(), vec![], vec![]),
    );
    repo.write_prefab("rooms/a", &a_dom);

    let mut b_dom = build_guard_post_prefab();
    let b_root = b_dom.root().children()[0];
    b_dom.insert(
        b_root,
        make_stub("NeedA", "rooms/a", CFrame::identity(), vec![], vec![]),
    );
    repo.write_prefab("rooms/b", &b_dom);

    let mut c_dom = build_guard_post_prefab();
    let c_root = c_dom.root().children()[0];
    c_dom.insert(
        c_root,
        make_stub("NeedSelf", "rooms/c", CFrame::identity(), vec![], vec![]),
    );
    repo.write_prefab("rooms/c", &c_dom);
    repo.write_prefab("props/barricade", &build_barricade_prefab(false));

    // Whole catalog validate catches PREFAB_CYCLE
    let out_val = repo
        .cmd()
        .args(["--format", "json", "validate", "assets/prefabs"])
        .output()
        .unwrap();
    assert_eq!(out_val.status.code(), Some(1));
    assert!(
        parse_report(&out_val.stdout)
            .diagnostics
            .iter()
            .any(|d| d.code == "PREFAB_CYCLE")
    );

    // Single-file validate on rooms/a.rbxm catches cycle; clean props/barricade.rbxm still passes!
    let out_a = repo
        .cmd()
        .args([
            "--format",
            "json",
            "validate",
            repo.path()
                .join("assets/prefabs/rooms/a.rbxm")
                .to_str()
                .unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out_a.status.code(), Some(1));
    assert!(
        parse_report(&out_a.stdout)
            .diagnostics
            .iter()
            .any(|d| d.code == "PREFAB_CYCLE")
    );
    repo.cmd()
        .args([
            "validate",
            repo.path()
                .join("assets/prefabs/props/barricade.rbxm")
                .to_str()
                .unwrap(),
        ])
        .assert()
        .success();

    // Hydrate rejects cycle
    let (mut place, map) = make_base_place_with_map("Arena");
    place.insert(
        map,
        make_stub("A1", "rooms/a", CFrame::identity(), vec![], vec![]),
    );
    repo.write_place("raw.rbxl", &place);
    let out_hyd = repo
        .cmd()
        .args([
            "--format",
            "json",
            "hydrate",
            "--input",
            "raw.rbxl",
            "--output",
            "game.rbxl",
        ])
        .output()
        .unwrap();
    assert_eq!(out_hyd.status.code(), Some(1));
    assert!(
        parse_report(&out_hyd.stdout)
            .diagnostics
            .iter()
            .any(|d| d.code == "PREFAB_CYCLE")
    );

    // Promote that would introduce a cycle is rejected with PREFAB_CYCLE
    let (mut cycle_place, cmap) = make_base_place_with_map("Arena");
    let prom_root = cycle_place.insert(
        cmap,
        make_stub("NewB", "rooms/b", CFrame::identity(), vec![], vec![]),
    );
    cycle_place.insert(
        prom_root,
        make_stub("NeedA", "rooms/a", CFrame::identity(), vec![], vec![]),
    );
    repo.write_place("cycle_prom.rbxl", &cycle_place);
    let out_prom_cycle = repo
        .cmd()
        .args([
            "--format",
            "json",
            "promote",
            "--input",
            "cycle_prom.rbxl",
            "--instance",
            "Workspace/Maps/Arena/NewB",
        ])
        .output()
        .unwrap();
    assert_eq!(out_prom_cycle.status.code(), Some(1));
    assert!(
        parse_report(&out_prom_cycle.stdout)
            .diagnostics
            .iter()
            .any(|d| d.code == "PREFAB_CYCLE")
    );

    // 2. Missing nested prefab target rejected in validate, hydrate, and promote
    let repo2 = FixtureRepo::new();
    let mut miss_dom = build_guard_post_prefab();
    let miss_root = miss_dom.root().children()[0];
    miss_dom.insert(
        miss_root,
        make_stub(
            "Ghost",
            "props/does_not_exist",
            CFrame::identity(),
            vec![],
            vec![],
        ),
    );
    let miss_path = repo2.write_prefab("rooms/broken", &miss_dom);
    let out_miss = repo2
        .cmd()
        .args(["--format", "json", "validate", miss_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out_miss.status.code(), Some(1));
    assert!(
        parse_report(&out_miss.stdout)
            .diagnostics
            .iter()
            .any(|d| d.code == "MISSING_PREFAB")
    );

    // 3. Cross-boundary Ref errors:
    // (a) outer Floor/Weld pointing strictly inside nested Barricade/PlankA
    // (b) nested Barricade/BadWeld pointing outside to Floor
    let repo3 = FixtureRepo::new();
    repo3.write_prefab("props/barricade", &build_barricade_prefab(false));

    let mut cross_outer_dom = build_guard_post_prefab();
    let cross_root = cross_outer_dom.root().children()[0];
    let floor_ref = find_instance_by_path(&cross_outer_dom, "GuardPost/Floor").unwrap();
    let nested_bar = cross_outer_dom.insert(
        cross_root,
        make_stub(
            "Barricade",
            "props/barricade",
            CFrame::identity(),
            vec![],
            vec![],
        ),
    );
    let inner_part = cross_outer_dom.insert(
        nested_bar,
        make_part("InnerPart", Vector3::new(1.0, 1.0, 1.0), CFrame::identity()),
    );
    cross_outer_dom.insert(
        floor_ref,
        InstanceBuilder::new("WeldConstraint")
            .with_name("CrossOuterWeld")
            .with_property("Part0", floor_ref)
            .with_property("Part1", inner_part),
    );
    let cross_outer_path = repo3.write_prefab("rooms/cross_outer", &cross_outer_dom);
    let out_co = repo3
        .cmd()
        .args([
            "--format",
            "json",
            "validate",
            cross_outer_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out_co.status.code(), Some(1));
    assert!(
        parse_report(&out_co.stdout)
            .diagnostics
            .iter()
            .any(|d| d.code == "DANGLING_REF")
    );

    // Also test promote rejecting cross-boundary refs on a hydrated-like place
    let (mut cross_place, cmap2) = make_base_place_with_map("Arena");
    let cp_root = cross_place.insert(
        cmap2,
        make_stub("GP", "rooms/good_gp", CFrame::identity(), vec![], vec![]),
    );
    let cp_floor = cross_place.insert(
        cp_root,
        make_part("Floor", Vector3::new(4.0, 1.0, 4.0), CFrame::identity()),
    );
    let cp_bar = cross_place.insert(
        cp_root,
        make_stub("Bar", "props/barricade", CFrame::identity(), vec![], vec![]),
    );
    cross_place.insert(
        cp_bar,
        InstanceBuilder::new("ObjectValue")
            .with_name("LeakToOuter")
            .with_property("Value", cp_floor),
    );
    repo3.write_place("cross_place.rbxl", &cross_place);
    let out_cp = repo3
        .cmd()
        .args([
            "--format",
            "json",
            "promote",
            "--input",
            "cross_place.rbxl",
            "--instance",
            "Workspace/Maps/Arena/GP",
        ])
        .output()
        .unwrap();
    assert_eq!(out_cp.status.code(), Some(1));
    assert!(
        parse_report(&out_cp.stdout)
            .diagnostics
            .iter()
            .any(|d| d.code == "EXTERNAL_REF_ERROR")
    );
}

#[test]
fn whole_model_transform_invariance_and_dirty_child_detection() {
    let repo = FixtureRepo::new();
    repo.write_prefab("props/barricade", &build_barricade_prefab(false));

    let (mut place, map) = make_base_place_with_map("Sector");
    place.insert(
        map,
        make_stub(
            "Barricade_01",
            "props/barricade",
            CFrame::identity(),
            vec![],
            vec![],
        ),
    );
    repo.write_place("raw.rbxl", &place);

    repo.cmd()
        .args(["hydrate", "--input", "raw.rbxl", "--output", "game.rbxl"])
        .assert()
        .success();

    // 1. Moving/rotating the entire Barricade_01 rigidly must NEVER trigger a false dirty-child error
    let mut moved_dom = read_binary_file(&repo.path().join("game.rbxl")).unwrap();
    let bar_ref = find_instance_by_path(&moved_dom, "Workspace/Maps/Sector/Barricade_01").unwrap();
    let shift = CFrame::new(
        Vector3::new(25.0, -3.0, 18.0),
        from_euler_angles_xyz(0.1, 0.7, -0.2),
    );
    let bar_desc: Vec<Ref> = moved_dom
        .descendants_of(bar_ref)
        .map(|i| i.referent())
        .collect();
    for r in bar_desc {
        let inst = moved_dom.get_by_ref_mut(r).unwrap();
        if is_base_part(inst.class.as_str())
            && let Some(Variant::CFrame(cf)) = inst.properties.get(&ustr("CFrame")).cloned()
        {
            inst.properties
                .insert(ustr("CFrame"), Variant::CFrame(mul_cframe(shift, cf)));
        }
        if inst.class == "Model"
            && let Some(Variant::OptionalCFrame(Some(wp))) =
                inst.properties.get(&ustr("WorldPivotData")).cloned()
        {
            inst.properties.insert(
                ustr("WorldPivotData"),
                Variant::OptionalCFrame(Some(mul_cframe(shift, wp))),
            );
        }
    }
    repo.write_place("moved.rbxl", &moved_dom);
    repo.cmd()
        .args([
            "dehydrate",
            "--input",
            "moved.rbxl",
            "--output",
            "dehydrated_ok.rbxl",
        ])
        .assert()
        .success();

    // 2. Edit a plank inside Barricade_01 -> flags Barricade_01 with exit 2 and writes nothing
    let mut dirty = read_binary_file(&repo.path().join("game.rbxl")).unwrap();
    let plank_b =
        find_instance_by_path(&dirty, "Workspace/Maps/Sector/Barricade_01/PlankB").unwrap();
    dirty
        .get_by_ref_mut(plank_b)
        .unwrap()
        .properties
        .insert(ustr("Size"), Variant::Vector3(Vector3::new(99.0, 2.0, 2.0)));
    repo.write_place("dirty.rbxl", &dirty);

    let out_dirty = repo
        .cmd()
        .args([
            "--format",
            "json",
            "dehydrate",
            "--input",
            "dirty.rbxl",
            "--output",
            "should_not_exist.rbxl",
        ])
        .output()
        .unwrap();
    assert_eq!(out_dirty.status.code(), Some(2));
    assert!(!repo.path().join("should_not_exist.rbxl").exists());
    let report = parse_report(&out_dirty.stdout);
    assert_eq!(report.diagnostics.len(), 1);
    assert_eq!(
        report.diagnostics[0].instance_path,
        "Workspace/Maps/Sector/Barricade_01"
    );
}

// ---------------------------------------------------------------------------
// 4. Override, LevelOfDetail, Palette & Release Tests
// ---------------------------------------------------------------------------

#[test]
fn overrides_lod_palette_release_and_determinism() {
    let repo = FixtureRepo::new();
    let mut barricade_dom = build_barricade_prefab(false);
    let bar_root = barricade_dom.root().children()[0];
    barricade_dom
        .get_by_ref_mut(bar_root)
        .unwrap()
        .properties
        .insert(
            ustr("LevelOfDetail"),
            Variant::Enum(rbx_types::Enum::from_u32(3)),
        );
    repo.write_prefab("props/barricade", &barricade_dom);
    repo.write_prefab("rooms/guard_post", &build_guard_post_prefab());

    let (mut place, map) = make_base_place_with_map("Dock");
    place.insert(
        map,
        make_stub(
            "Barricade_Override",
            "props/barricade",
            CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity()),
            vec![("MaxHealth", Variant::Int32(500))],
            vec!["ZoneA"],
        ),
    );
    place.insert(
        map,
        make_stub(
            "Barricade_Default",
            "props/barricade",
            CFrame::new(Vector3::new(15.0, 0.0, 0.0), Matrix3::identity()),
            vec![],
            vec![],
        ),
    );
    repo.write_place("raw.rbxl", &place);

    // Dev hydrate twice -> byte-identical output
    repo.cmd()
        .args(["hydrate", "--input", "raw.rbxl", "--output", "dev1.rbxl"])
        .assert()
        .success();
    repo.cmd()
        .args(["hydrate", "--input", "raw.rbxl", "--output", "dev2.rbxl"])
        .assert()
        .success();
    assert_eq!(
        fs::read(repo.path().join("dev1.rbxl")).unwrap(),
        fs::read(repo.path().join("dev2.rbxl")).unwrap(),
        "repeated hydrate runs must produce byte-identical output"
    );

    let dev = read_binary_file(&repo.path().join("dev1.rbxl")).unwrap();
    let overridden = dev
        .get_by_ref(find_instance_by_path(&dev, "Workspace/Maps/Dock/Barricade_Override").unwrap())
        .unwrap();
    let default_stamp = dev
        .get_by_ref(find_instance_by_path(&dev, "Workspace/Maps/Dock/Barricade_Default").unwrap())
        .unwrap();

    // Override precedence: placed wins, canonical untouched on sibling stamp
    assert_eq!(
        get_attributes(overridden).unwrap().get("MaxHealth"),
        Some(&Variant::Int32(500))
    );
    assert_eq!(get_raw_string_attr(overridden, "Category"), Some("Defense"));
    let overridden_hash =
        get_attr_string(get_attributes(overridden).unwrap(), TOTEM_CHILD_HASH_ATTR)
            .unwrap()
            .expect("overridden TotemChildHash");
    assert_valid_child_hash_format(overridden_hash);
    assert_eq!(
        get_attributes(default_stamp).unwrap().get("MaxHealth"),
        Some(&Variant::Int32(100))
    );

    // Canonical LevelOfDetail preserved from .rbxm
    assert_eq!(
        overridden.properties.get(&ustr("LevelOfDetail")),
        Some(&Variant::Enum(rbx_types::Enum::from_u32(3)))
    );

    // Palette exists in alphabetical order with TotemChildHash
    let palette_ref = find_instance_by_path(&dev, "ServerStorage/_TotemPalette").unwrap();
    let palette_names: Vec<String> = dev
        .get_by_ref(palette_ref)
        .unwrap()
        .children()
        .iter()
        .map(|&r| dev.get_by_ref(r).unwrap().name.clone())
        .collect();
    assert_eq!(palette_names, vec!["props/barricade", "rooms/guard_post"]);
    let pal_gp_ref = dev.get_by_ref(palette_ref).unwrap().children()[1];
    let pal_gp_hash = get_attr_string(
        get_attributes(dev.get_by_ref(pal_gp_ref).unwrap()).unwrap(),
        TOTEM_CHILD_HASH_ATTR,
    )
    .unwrap()
    .expect("palette TotemChildHash");
    assert_valid_child_hash_format(pal_gp_hash);

    // Release mode omits TotemChildHash and _TotemPalette
    repo.cmd()
        .args([
            "hydrate",
            "--input",
            "raw.rbxl",
            "--output",
            "release.rbxl",
            "--release",
        ])
        .assert()
        .success();
    let rel = read_binary_file(&repo.path().join("release.rbxl")).unwrap();
    assert!(find_instance_by_path(&rel, "ServerStorage/_TotemPalette").is_err());
    let rel_overridden = rel
        .get_by_ref(find_instance_by_path(&rel, "Workspace/Maps/Dock/Barricade_Override").unwrap())
        .unwrap();
    assert!(
        get_attributes(rel_overridden)
            .unwrap()
            .get(TOTEM_CHILD_HASH_ATTR)
            .is_none()
    );
}

// ---------------------------------------------------------------------------
// 5. Promote & Round-Trip Tests
// ---------------------------------------------------------------------------

#[test]
fn promote_rotated_with_overrides_propagates_and_dehydrates_cleanly() {
    let repo = FixtureRepo::new();
    repo.write_prefab("props/barricade", &build_barricade_prefab(false));

    let (mut place, map) = make_base_place_with_map("Arena");
    let pivot_a = CFrame::new(
        Vector3::new(30.0, 5.0, -10.0),
        from_euler_angles_xyz(0.0, 0.7, 0.0),
    );
    let pivot_b = CFrame::new(
        Vector3::new(-15.0, 2.0, 20.0),
        from_euler_angles_xyz(0.0, -0.4, 0.0),
    );
    place.insert(
        map,
        make_stub(
            "Barricade_West",
            "props/barricade",
            pivot_a,
            vec![("MaxHealth", Variant::Int32(999))],
            vec!["ZoneA"],
        ),
    );
    place.insert(
        map,
        make_stub("Barricade_East", "props/barricade", pivot_b, vec![], vec![]),
    );
    repo.write_place("raw.rbxl", &place);

    repo.cmd()
        .args(["hydrate", "--input", "raw.rbxl", "--output", "game.rbxl"])
        .assert()
        .success();

    // Edit PlankB inside rotated Barricade_West: change Size to 6x1x0.5
    let mut game = read_binary_file(&repo.path().join("game.rbxl")).unwrap();
    let plank_b_ref =
        find_instance_by_path(&game, "Workspace/Maps/Arena/Barricade_West/PlankB").unwrap();
    game.get_by_ref_mut(plank_b_ref)
        .unwrap()
        .properties
        .insert(ustr("Size"), Variant::Vector3(Vector3::new(6.0, 1.0, 0.5)));
    repo.write_place("game.rbxl", &game);

    // Promote Barricade_West back to props/barricade
    repo.cmd()
        .args([
            "promote",
            "--input",
            "game.rbxl",
            "--instance",
            "Workspace/Maps/Arena/Barricade_West",
        ])
        .assert()
        .success();

    // (a) Normalized back to origin
    let promoted_dom =
        read_binary_file(&repo.path().join("assets/prefabs/props/barricade.rbxm")).unwrap();
    let prom_root = promoted_dom.root().children()[0];
    assert!(approx_eq_cframe(
        resolve_model_pivot(&promoted_dom, prom_root),
        CFrame::identity(),
        1e-4
    ));
    let prom_plank_b = promoted_dom
        .descendants_of(prom_root)
        .find(|i| i.name == "PlankB")
        .unwrap();
    assert!(approx_eq_vec3(
        get_part_size(prom_plank_b).unwrap(),
        Vector3::new(6.0, 1.0, 0.5),
        1e-4
    ));

    // (b) Placement root overrides (Barricade_West, MaxHealth=999, ZoneA) did NOT overwrite canonical defaults
    let prom_inst = promoted_dom.get_by_ref(prom_root).unwrap();
    assert_eq!(prom_inst.name, "Barricade");
    assert_eq!(
        get_attributes(prom_inst).unwrap().get("MaxHealth"),
        Some(&Variant::Int32(100))
    );
    assert!(get_attributes(prom_inst).unwrap().get("PrefabId").is_none());
    assert!(
        get_attributes(prom_inst)
            .unwrap()
            .get(TOTEM_CHILD_HASH_ATTR)
            .is_none()
    );
    let prom_tags: Vec<&str> = get_tags(prom_inst).unwrap().iter().collect();
    assert_eq!(prom_tags, vec!["Cover"]);

    // (c) Subsequent dehydrate on the SAME game.rbxl exits 0 without --force
    repo.cmd()
        .args([
            "dehydrate",
            "--input",
            "game.rbxl",
            "--output",
            "dehydrated.rbxl",
        ])
        .assert()
        .success();

    // (d) Subsequent hydrate propagates change to Barricade_East
    repo.cmd()
        .args([
            "hydrate",
            "--input",
            "dehydrated.rbxl",
            "--output",
            "rehydrated.rbxl",
        ])
        .assert()
        .success();
    let rehydrated = read_binary_file(&repo.path().join("rehydrated.rbxl")).unwrap();
    let east_b = rehydrated
        .get_by_ref(
            find_instance_by_path(&rehydrated, "Workspace/Maps/Arena/Barricade_East/PlankB")
                .unwrap(),
        )
        .unwrap();
    assert!(approx_eq_vec3(
        get_part_size(east_b).unwrap(),
        Vector3::new(6.0, 1.0, 0.5),
        1e-4
    ));

    // Also test --keep-root-overrides + --id creating a brand-new prefab
    repo.cmd()
        .args([
            "promote",
            "--input",
            "game.rbxl",
            "--instance",
            "Workspace/Maps/Arena/Barricade_West",
            "--id",
            "props/barricade_v2",
            "--keep-root-overrides",
        ])
        .assert()
        .success();
    let v2 = read_binary_file(&repo.path().join("assets/prefabs/props/barricade_v2.rbxm")).unwrap();
    let v2_inst = v2.get_by_ref(v2.root().children()[0]).unwrap();
    assert_eq!(v2_inst.name, "Barricade_West");
    assert_eq!(
        get_attributes(v2_inst).unwrap().get("MaxHealth"),
        Some(&Variant::Int32(999))
    );
    assert!(v2_inst.properties.contains_key(&ustr("Tags")));
}

#[test]
fn round_trip_hydrate_dehydrate_hydrate_preserves_geometry() {
    let repo = FixtureRepo::new();
    repo.write_prefab("props/barricade", &build_barricade_prefab(false));

    let (mut place, map) = make_base_place_with_map("Fort");
    place.insert(
        map,
        make_stub(
            "Barricade_01",
            "props/barricade",
            CFrame::new(
                Vector3::new(-20.0, 4.0, 12.0),
                from_orientation_yxz(0.2, 1.1, -0.3),
            ),
            vec![],
            vec![],
        ),
    );
    repo.write_place("raw.rbxl", &place);

    repo.cmd()
        .args(["hydrate", "--input", "raw.rbxl", "--output", "hyd1.rbxl"])
        .assert()
        .success();
    repo.cmd()
        .args([
            "dehydrate",
            "--input",
            "hyd1.rbxl",
            "--output",
            "dehyd.rbxl",
        ])
        .assert()
        .success();
    repo.cmd()
        .args(["hydrate", "--input", "dehyd.rbxl", "--output", "hyd2.rbxl"])
        .assert()
        .success();

    let dehyd = read_binary_file(&repo.path().join("dehyd.rbxl")).unwrap();
    assert!(find_instance_by_path(&dehyd, "ServerStorage/_TotemPalette").is_err());
    let stub_ref = find_instance_by_path(&dehyd, "Workspace/Maps/Fort/Barricade_01").unwrap();
    let stub = dehyd.get_by_ref(stub_ref).unwrap();
    assert_eq!(stub.children().len(), 1);
    assert_eq!(
        dehyd.get_by_ref(stub.children()[0]).unwrap().name,
        TOTEM_PIVOT_NAME
    );
    assert!(
        get_attributes(stub)
            .unwrap()
            .get(TOTEM_CHILD_HASH_ATTR)
            .is_none()
    );

    let hyd1 = read_binary_file(&repo.path().join("hyd1.rbxl")).unwrap();
    let hyd2 = read_binary_file(&repo.path().join("hyd2.rbxl")).unwrap();

    for path in [
        "Workspace/Maps/Fort/Barricade_01/PlankA",
        "Workspace/Maps/Fort/Barricade_01/PlankB",
    ] {
        let cf1 = get_cframe(
            hyd1.get_by_ref(find_instance_by_path(&hyd1, path).unwrap())
                .unwrap(),
        )
        .unwrap();
        let cf2 = get_cframe(
            hyd2.get_by_ref(find_instance_by_path(&hyd2, path).unwrap())
                .unwrap(),
        )
        .unwrap();
        assert!(
            approx_eq_cframe(cf1, cf2, 1e-4),
            "round-trip drift on {path}: {cf1:?} vs {cf2:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 6. CLI Integration Tests: validate, JSON & exit codes
// ---------------------------------------------------------------------------

#[test]
fn validate_banned_classes_positional_args_and_duplicate_unique_id() {
    let repo = FixtureRepo::new();
    repo.write_config(
        r#"
[validation]
banned_classes = ["Terrain", "UnionOperation", "PackageLink"]
allow_surface_appearance = false
"#,
    );

    // Clean prefab
    repo.write_prefab("props/barricade", &build_barricade_prefab(false));

    // Dirty prefab with UnionOperation + SurfaceAppearance + dangling Ref
    let mut bad_dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let m = bad_dom.insert(
        bad_dom.root_ref(),
        InstanceBuilder::new("Model").with_name("Bad"),
    );
    let union_part = bad_dom.insert(
        m,
        InstanceBuilder::new("UnionOperation").with_name("BadUnion"),
    );
    let _sa = bad_dom.insert(
        union_part,
        InstanceBuilder::new("SurfaceAppearance").with_name("SA"),
    );
    let external_part = bad_dom.insert(
        bad_dom.root_ref(),
        make_part(
            "ExternalSibling",
            Vector3::new(1.0, 1.0, 1.0),
            CFrame::identity(),
        ),
    );
    bad_dom.insert(
        m,
        InstanceBuilder::new("ObjectValue")
            .with_name("Dangling")
            .with_property("Value", external_part),
    );
    let bad_path = repo.write_prefab("props/bad", &bad_dom);

    // Positional validate on clean file only -> exit 0
    let clean_path = repo.path().join("assets/prefabs/props/barricade.rbxm");
    repo.cmd()
        .args(["validate", clean_path.to_str().unwrap()])
        .assert()
        .success();

    // Positional validate on bad file -> exit 1 with all 3 errors reported
    let out_bad = repo
        .cmd()
        .args(["--format", "json", "validate", bad_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out_bad.status.code(), Some(1));
    let report = parse_report(&out_bad.stdout);
    let codes: Vec<&str> = report.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert!(codes.contains(&"BANNED_CLASS"));
    assert!(codes.contains(&"DANGLING_REF"));
    assert!(
        report
            .diagnostics
            .iter()
            .filter(|d| d.code == "BANNED_CLASS")
            .count()
            >= 2
    );

    // Duplicate UniqueId in a .rbxl written via get_by_ref_mut
    let (mut dup_place, map) = make_base_place_with_map("DupMap");
    let uid = UniqueId::new(1, 100, 42);
    let p1 = dup_place.insert(
        map,
        make_part("P1", Vector3::new(1.0, 1.0, 1.0), CFrame::identity())
            .with_property("UniqueId", uid),
    );
    let p2 = dup_place.insert(
        map,
        make_part("P2", Vector3::new(1.0, 1.0, 1.0), CFrame::identity()),
    );
    let _ = p1;
    dup_place
        .get_by_ref_mut(p2)
        .unwrap()
        .properties
        .insert(ustr("UniqueId"), Variant::UniqueId(uid));
    let dup_rbxl = repo.write_place("dup.rbxl", &dup_place);

    let out_dup = repo
        .cmd()
        .args([
            "--format",
            "json",
            "validate",
            "--input",
            dup_rbxl.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out_dup.status.code(), Some(1));
    let dup_report = parse_report(&out_dup.stdout);
    assert!(
        dup_report
            .diagnostics
            .iter()
            .any(|d| d.code == "DUPLICATE_UNIQUE_ID"),
        "expected DUPLICATE_UNIQUE_ID in {dup_report:?}"
    );
}

#[test]
fn default_script_ban_enforced_in_prefabs_and_search_roots_but_allows_game_scripts() {
    let repo = FixtureRepo::new();
    let base_prefab = build_barricade_prefab(false);
    repo.write_prefab("props/barricade", &base_prefab);

    // 1. Canonical .rbxm prefabs containing Script, LocalScript, or ModuleScript are rejected
    //    by `validate` and `hydrate` (including `--release` when unplaced in Workspace/Maps).
    for (id, class_name) in [
        ("props/with_script", "Script"),
        ("props/with_local", "LocalScript"),
        ("props/with_module", "ModuleScript"),
    ] {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.insert(
            dom.root_ref(),
            InstanceBuilder::new("Model")
                .with_name("BadModel")
                .with_property(
                    "WorldPivotData",
                    Variant::OptionalCFrame(Some(CFrame::identity())),
                ),
        );
        dom.insert(
            root,
            make_part("Body", Vector3::new(2.0, 2.0, 2.0), CFrame::identity()),
        );
        dom.insert(
            root,
            InstanceBuilder::new(class_name).with_name(format!("Embedded{class_name}")),
        );
        let path = repo.write_prefab(id, &dom);

        let val_out = repo
            .cmd()
            .args(["--format", "json", "validate", path.to_str().unwrap()])
            .output()
            .unwrap();
        assert_eq!(
            val_out.status.code(),
            Some(1),
            "validate must reject {class_name}"
        );
        assert!(
            parse_report(&val_out.stdout)
                .diagnostics
                .iter()
                .any(|d| d.code == "BANNED_CLASS" && d.message.contains(class_name))
        );
    }

    let (clean_place, _map) = make_base_place_with_map("Arena");
    let clean_raw = repo.write_place("build/clean_raw.rbxl", &clean_place);
    let blocked_hyd = repo
        .cmd()
        .args([
            "--format",
            "json",
            "hydrate",
            "--release",
            "--input",
            clean_raw.to_str().unwrap(),
            "--output",
            "build/should_not_exist_rel.rbxl",
        ])
        .output()
        .unwrap();
    assert_eq!(blocked_hyd.status.code(), Some(1));
    assert!(!repo.path().join("build/should_not_exist_rel.rbxl").exists());
    let hyd_diags = parse_report(&blocked_hyd.stdout).diagnostics;
    assert_eq!(
        hyd_diags
            .iter()
            .filter(|d| d.code == "BANNED_CLASS")
            .count(),
        3,
        "expected all 3 unplaced banned script prefabs reported: {hyd_diags:?}"
    );

    // Clean out the bad prefabs so remaining checks isolate `.rbxl` behavior.
    for id in ["with_script", "with_local", "with_module"] {
        fs::remove_file(repo.path().join(format!("assets/prefabs/props/{id}.rbxm"))).unwrap();
    }

    // 2. Normal Rojo scripts + Workspace/Terrain outside `search_roots` pass `validate` and `hydrate`.
    let (mut place, arena_map) = make_base_place_with_map("Arena");
    place.insert(
        arena_map,
        make_stub(
            "Barricade_01",
            "props/barricade",
            CFrame::identity(),
            vec![],
            vec![],
        ),
    );
    let ws = find_instance_by_path(&place, "Workspace").unwrap();
    place.insert(ws, InstanceBuilder::new("Terrain").with_name("Terrain"));
    let sss = place.insert(
        place.root_ref(),
        InstanceBuilder::new("ServerScriptService"),
    );
    place.insert(sss, InstanceBuilder::new("Script").with_name("GameLoop"));
    let rs = place.insert(place.root_ref(), InstanceBuilder::new("ReplicatedStorage"));
    let shared = place.insert(rs, InstanceBuilder::new("Folder").with_name("Shared"));
    place.insert(
        shared,
        InstanceBuilder::new("ModuleScript").with_name("Config"),
    );
    let rf = place.insert(place.root_ref(), InstanceBuilder::new("ReplicatedFirst"));
    place.insert(rf, InstanceBuilder::new("LocalScript").with_name("Boot"));
    let sp = place.insert(place.root_ref(), InstanceBuilder::new("StarterPlayer"));
    let sps = place.insert(sp, InstanceBuilder::new("StarterPlayerScripts"));
    place.insert(sps, InstanceBuilder::new("LocalScript").with_name("Client"));
    let ok_raw = repo.write_place("build/with_game_scripts.rbxl", &place);

    repo.cmd()
        .args(["validate", "--input", ok_raw.to_str().unwrap()])
        .assert()
        .success();
    repo.cmd()
        .args([
            "hydrate",
            "--input",
            ok_raw.to_str().unwrap(),
            "--output",
            "build/with_game_scripts_dev.rbxl",
        ])
        .assert()
        .success();
    repo.cmd()
        .args([
            "hydrate",
            "--release",
            "--input",
            ok_raw.to_str().unwrap(),
            "--output",
            "build/with_game_scripts_rel.rbxl",
        ])
        .assert()
        .success();

    // 3. Duplicate UniqueId outside `search_roots` still fails place validation.
    let dup_uid = UniqueId::new(2, 200, 77);
    let mut dup_outside = read_binary_file(&ok_raw).unwrap();
    let rs_dup = find_instance_by_path(&dup_outside, "ReplicatedStorage").unwrap();
    let m1 = dup_outside.insert(
        rs_dup,
        InstanceBuilder::new("ModuleScript")
            .with_name("DupA")
            .with_property("UniqueId", dup_uid),
    );
    let m2 = dup_outside.insert(
        rs_dup,
        InstanceBuilder::new("ModuleScript").with_name("DupB"),
    );
    let _ = m1;
    dup_outside
        .get_by_ref_mut(m2)
        .unwrap()
        .properties
        .insert(ustr("UniqueId"), Variant::UniqueId(dup_uid));
    let dup_outside_path = repo.write_place("build/dup_outside.rbxl", &dup_outside);
    let out_dup_outside = repo
        .cmd()
        .args([
            "--format",
            "json",
            "validate",
            "--input",
            dup_outside_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out_dup_outside.status.code(), Some(1));
    assert!(
        parse_report(&out_dup_outside.stdout)
            .diagnostics
            .iter()
            .any(|d| d.code == "DUPLICATE_UNIQUE_ID")
    );

    // 4. Scripts inside `search_roots` in `.rbxl` are rejected by both `validate --input` and `hydrate`
    //    (even with overlapping search_roots, without duplicate diagnostics).
    repo.write_config(
        r#"
search_roots = ["Workspace/Maps", "Workspace/Maps/Arena"]
"#,
    );
    let mut bad_map_place = place;
    let map_ref = find_instance_by_path(&bad_map_place, "Workspace/Maps/Arena").unwrap();
    bad_map_place.insert(
        map_ref,
        InstanceBuilder::new("Script").with_name("MapScript"),
    );
    bad_map_place.insert(
        map_ref,
        InstanceBuilder::new("LocalScript").with_name("MapLocal"),
    );
    bad_map_place.insert(
        map_ref,
        InstanceBuilder::new("ModuleScript").with_name("MapModule"),
    );
    let bad_map_path = repo.write_place("build/bad_map.rbxl", &bad_map_place);

    let out_val_bad_map = repo
        .cmd()
        .args([
            "--format",
            "json",
            "validate",
            "--input",
            bad_map_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out_val_bad_map.status.code(), Some(1));
    assert_eq!(
        parse_report(&out_val_bad_map.stdout)
            .diagnostics
            .iter()
            .filter(|d| d.code == "BANNED_CLASS")
            .count(),
        3
    );

    let out_hyd_bad_map = repo
        .cmd()
        .args([
            "--format",
            "json",
            "hydrate",
            "--input",
            bad_map_path.to_str().unwrap(),
            "--output",
            "build/bad_map_out.rbxl",
        ])
        .output()
        .unwrap();
    assert_eq!(out_hyd_bad_map.status.code(), Some(1));
    assert!(!repo.path().join("build/bad_map_out.rbxl").exists());
    assert_eq!(
        parse_report(&out_hyd_bad_map.stdout)
            .diagnostics
            .iter()
            .filter(|d| d.code == "BANNED_CLASS")
            .count(),
        3
    );
}

#[test]
fn existing_banned_prefab_does_not_block_dehydrate_force_or_clean_promote_and_can_be_overridden() {
    let repo = FixtureRepo::new();

    // Canonical prefab initially embeds a Script.
    let mut dirty_prefab = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dirty_prefab.insert(
        dirty_prefab.root_ref(),
        InstanceBuilder::new("Model")
            .with_name("Lamp")
            .with_property(
                "WorldPivotData",
                Variant::OptionalCFrame(Some(CFrame::identity())),
            ),
    );
    dirty_prefab.insert(
        root,
        make_part("Post", Vector3::new(1.0, 4.0, 1.0), CFrame::identity()),
    );
    dirty_prefab.insert(root, InstanceBuilder::new("Script").with_name("Flicker"));
    repo.write_prefab("props/lamp", &dirty_prefab);

    // 1. Place file with expanded `Lamp_01` still having the Script (simulates pre-upgrade save):
    //    `dehydrate --force` still succeeds (not locked out by PrefabCatalog::load).
    let (mut place_with_script, map1) = make_base_place_with_map("Plaza");
    let mut attrs = Attributes::new();
    attrs.insert(
        "PrefabId".to_string(),
        Variant::String("props/lamp".to_string()),
    );
    attrs.insert(
        TOTEM_CHILD_HASH_ATTR.to_string(),
        Variant::String("stale-hash".to_string()),
    );
    let placed1 = place_with_script.insert(
        map1,
        InstanceBuilder::new("Model")
            .with_name("Lamp_01")
            .with_property("Attributes", attrs)
            .with_property(
                "WorldPivotData",
                Variant::OptionalCFrame(Some(CFrame::identity())),
            ),
    );
    place_with_script.insert(
        placed1,
        make_part("Post", Vector3::new(1.0, 4.0, 1.0), CFrame::identity()),
    );
    let script_ref =
        place_with_script.insert(placed1, InstanceBuilder::new("Script").with_name("Flicker"));
    let unfixed_path = repo.write_place("build/unfixed.rbxl", &place_with_script);

    repo.cmd()
        .args([
            "dehydrate",
            "--force",
            "--input",
            unfixed_path.to_str().unwrap(),
            "--output",
            "build/forced.rbxl",
        ])
        .assert()
        .success();

    // Promoting while the Script is still inside the promoted model must fail cleanly.
    let prom_bad = repo
        .cmd()
        .args([
            "--format",
            "json",
            "promote",
            "--input",
            unfixed_path.to_str().unwrap(),
            "--instance",
            "Workspace/Maps/Plaza/Lamp_01",
        ])
        .output()
        .unwrap();
    assert_eq!(prom_bad.status.code(), Some(1));
    assert!(
        parse_report(&prom_bad.stdout)
            .diagnostics
            .iter()
            .any(|d| d.code == "BANNED_CLASS")
    );

    // 2. Deleting the Script in Studio and promoting repairs the prefab cleanly!
    place_with_script.destroy(script_ref);
    let fixed_path = repo.write_place("build/fixed.rbxl", &place_with_script);
    repo.cmd()
        .args([
            "promote",
            "--input",
            fixed_path.to_str().unwrap(),
            "--instance",
            "Workspace/Maps/Plaza/Lamp_01",
        ])
        .assert()
        .success();
    repo.cmd()
        .args([
            "hydrate",
            "--input",
            "build/forced.rbxl",
            "--output",
            "build/repaired.rbxl",
        ])
        .assert()
        .success();

    // 3. Overriding validation.banned_classes to omit scripts allows embedded scripts end-to-end.
    repo.write_config(
        r#"
[validation]
banned_classes = ["Terrain", "PackageLink"]
"#,
    );
    let mut script_prefab = WeakDom::new(InstanceBuilder::new("DataModel"));
    let sroot = script_prefab.insert(
        script_prefab.root_ref(),
        InstanceBuilder::new("Model")
            .with_name("ScriptedDoor")
            .with_property(
                "WorldPivotData",
                Variant::OptionalCFrame(Some(CFrame::identity())),
            ),
    );
    script_prefab.insert(
        sroot,
        make_part("Frame", Vector3::new(3.0, 6.0, 1.0), CFrame::identity()),
    );
    script_prefab.insert(
        sroot,
        InstanceBuilder::new("Script").with_name("DoorServer"),
    );
    script_prefab.insert(
        sroot,
        InstanceBuilder::new("LocalScript").with_name("DoorPrompt"),
    );
    script_prefab.insert(
        sroot,
        InstanceBuilder::new("ModuleScript").with_name("DoorData"),
    );
    repo.write_prefab("props/scripted_door", &script_prefab);

    let (mut custom_place, custom_map) = make_base_place_with_map("Plaza");
    custom_place.insert(
        custom_map,
        make_stub(
            "Door_01",
            "props/scripted_door",
            CFrame::identity(),
            vec![],
            vec![],
        ),
    );
    custom_place.insert(
        custom_map,
        InstanceBuilder::new("ModuleScript").with_name("MapConfig"),
    );
    let custom_raw = repo.write_place("build/custom_raw.rbxl", &custom_place);

    repo.cmd()
        .args(["validate", "assets/prefabs"])
        .assert()
        .success();
    repo.cmd()
        .args(["validate", "--input", custom_raw.to_str().unwrap()])
        .assert()
        .success();
    repo.cmd()
        .args([
            "hydrate",
            "--input",
            custom_raw.to_str().unwrap(),
            "--output",
            "build/custom_hyd.rbxl",
        ])
        .assert()
        .success();
    repo.cmd()
        .args([
            "promote",
            "--input",
            "build/custom_hyd.rbxl",
            "--instance",
            "Workspace/Maps/Plaza/Door_01",
        ])
        .assert()
        .success();
    repo.cmd()
        .args([
            "dehydrate",
            "--input",
            "build/custom_hyd.rbxl",
            "--output",
            "build/custom_dehyd.rbxl",
        ])
        .assert()
        .success();
}

// ---------------------------------------------------------------------------
// 7. Roblox Studio Golden Oracle Validation
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct OracleFile {
    schema_version: u32,
    cases: Vec<OracleCase>,
}

#[derive(Debug, Deserialize)]
struct OracleCase {
    name: String,
    target_pivot: OracleCFrame,
    resolved_pivot: OracleCFrame,
    parts: BTreeMap<String, OracleCFrame>,
}

#[derive(Debug, Deserialize)]
struct OracleCFrame {
    position: [f32; 3],
    orientation: [[f32; 3]; 3],
}

impl OracleCFrame {
    fn to_cframe(&self) -> CFrame {
        CFrame::new(
            Vector3::new(self.position[0], self.position[1], self.position[2]),
            Matrix3::new(
                Vector3::new(
                    self.orientation[0][0],
                    self.orientation[0][1],
                    self.orientation[0][2],
                ),
                Vector3::new(
                    self.orientation[1][0],
                    self.orientation[1][1],
                    self.orientation[1][2],
                ),
                Vector3::new(
                    self.orientation[2][0],
                    self.orientation[2][1],
                    self.orientation[2][2],
                ),
            ),
        )
    }
}

#[test]
fn studio_golden_oracle_matches_hydrate_and_pivot_math() {
    let oracle_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/studio_oracle.json");
    if !oracle_path.exists() {
        return;
    }

    let raw = fs::read_to_string(&oracle_path).unwrap();
    let oracle: OracleFile = serde_json::from_str(&raw).unwrap();
    assert_hydrate_matches_oracle(&oracle);
}

fn assert_hydrate_matches_oracle(oracle: &OracleFile) {
    assert_eq!(oracle.schema_version, 1);
    assert_eq!(oracle.cases.len(), 2);

    let repo = FixtureRepo::new();

    // Case 1 canonical model matching scripts/studio_oracle.luau
    let mut dom1 = WeakDom::new(InstanceBuilder::new("DataModel"));
    let m1 = dom1.insert(
        dom1.root_ref(),
        InstanceBuilder::new("Model").with_name("OraclePrimaryOffset"),
    );
    let base_cf = CFrame::new(
        Vector3::new(1.0, 2.0, 3.0),
        from_orientation_yxz(
            10.0_f64.to_radians(),
            25.0_f64.to_radians(),
            (-5.0_f64).to_radians(),
        ),
    );
    let base_po = CFrame::new(
        Vector3::new(0.0, -1.0, 0.5),
        from_orientation_yxz(0.0, 15.0_f64.to_radians(), 0.0),
    );
    let base = dom1.insert(
        m1,
        make_part("Base", Vector3::new(4.0, 2.0, 2.0), base_cf)
            .with_property("PivotOffset", base_po),
    );
    let turret_cf = CFrame::new(
        Vector3::new(2.5, 3.5, 1.5),
        from_orientation_yxz(
            (-20.0_f64).to_radians(),
            40.0_f64.to_radians(),
            15.0_f64.to_radians(),
        ),
    );
    dom1.insert(
        m1,
        make_part("Turret", Vector3::new(1.0, 1.0, 3.0), turret_cf),
    );
    dom1.get_by_ref_mut(m1)
        .unwrap()
        .properties
        .insert(ustr("PrimaryPart"), Variant::Ref(base));
    repo.write_prefab("oracle/primary", &dom1);

    // Case 2 canonical model matching scripts/studio_oracle.luau
    let mut dom2 = WeakDom::new(InstanceBuilder::new("DataModel"));
    let wp2 = CFrame::new(
        Vector3::new(0.0, 1.0, 0.0),
        from_orientation_yxz(0.0, 30.0_f64.to_radians(), 0.0),
    );
    let m2 = dom2.insert(
        dom2.root_ref(),
        InstanceBuilder::new("Model")
            .with_name("OracleWorldPivot")
            .with_property("WorldPivotData", Variant::OptionalCFrame(Some(wp2))),
    );
    let body_cf = CFrame::new(
        Vector3::new(1.5, 2.0, -0.5),
        from_orientation_yxz(
            5.0_f64.to_radians(),
            60.0_f64.to_radians(),
            10.0_f64.to_radians(),
        ),
    );
    dom2.insert(m2, make_part("Body", Vector3::new(3.0, 2.0, 1.0), body_cf));
    repo.write_prefab("oracle/world_pivot", &dom2);

    let (mut place, map) = make_base_place_with_map("OracleMap");
    place.insert(
        map,
        make_stub(
            "Case1",
            "oracle/primary",
            oracle.cases[0].target_pivot.to_cframe(),
            vec![],
            vec![],
        ),
    );
    place.insert(
        map,
        make_stub(
            "Case2",
            "oracle/world_pivot",
            oracle.cases[1].target_pivot.to_cframe(),
            vec![],
            vec![],
        ),
    );
    repo.write_place("raw.rbxl", &place);

    repo.cmd()
        .args(["hydrate", "--input", "raw.rbxl", "--output", "game.rbxl"])
        .assert()
        .success();

    let hydrated = read_binary_file(&repo.path().join("game.rbxl")).unwrap();

    for (idx, case) in oracle.cases.iter().enumerate() {
        let model_path = format!("Workspace/Maps/OracleMap/Case{}", idx + 1);
        let model_ref = find_instance_by_path(&hydrated, &model_path).unwrap();
        let got_pivot = resolve_model_pivot(&hydrated, model_ref);
        let expected_pivot = case.resolved_pivot.to_cframe();
        assert!(
            approx_eq_cframe(got_pivot, expected_pivot, 1e-4),
            "oracle case {} pivot mismatch: got={got_pivot:?}, expected={expected_pivot:?}",
            case.name
        );

        for (part_name, expected_part_cf) in &case.parts {
            let part_ref =
                find_instance_by_path(&hydrated, &format!("{model_path}/{part_name}")).unwrap();
            let got_part_cf = get_cframe(hydrated.get_by_ref(part_ref).unwrap()).unwrap();
            assert!(
                approx_eq_cframe(got_part_cf, expected_part_cf.to_cframe(), 1e-4),
                "oracle case {} part {part_name} CFrame mismatch",
                case.name
            );
        }
    }

    // Also verify compute_child_hash directly works cleanly on hydrated oracle models
    let case1_ref = find_instance_by_path(&hydrated, "Workspace/Maps/OracleMap/Case1").unwrap();
    assert!(compute_child_hash(&hydrated, case1_ref).is_ok());
}

// ---------------------------------------------------------------------------
// 8. Edge-Case Guards: --force, external Ref, missing --config
// ---------------------------------------------------------------------------

#[test]
fn force_flags_external_ref_and_missing_config() {
    let repo = FixtureRepo::new();
    repo.write_prefab("props/barricade", &build_barricade_prefab(false));

    let (mut place, map) = make_base_place_with_map("Arena");
    place.insert(
        map,
        make_stub(
            "Barricade_01",
            "props/barricade",
            CFrame::identity(),
            vec![],
            vec![],
        ),
    );
    let outside_part = place.insert(
        map,
        make_part(
            "OutsidePart",
            Vector3::new(2.0, 2.0, 2.0),
            CFrame::identity(),
        ),
    );
    repo.write_place("raw.rbxl", &place);

    repo.cmd()
        .args(["hydrate", "--input", "raw.rbxl", "--output", "game.rbxl"])
        .assert()
        .success();

    // 1. Dirty placed prefab -> dehydrate --force succeeds (exit 0)
    let mut dirty = read_binary_file(&repo.path().join("game.rbxl")).unwrap();
    let plank_a =
        find_instance_by_path(&dirty, "Workspace/Maps/Arena/Barricade_01/PlankA").unwrap();
    dirty
        .get_by_ref_mut(plank_a)
        .unwrap()
        .properties
        .insert(ustr("Size"), Variant::Vector3(Vector3::new(9.0, 1.0, 1.0)));
    repo.write_place("dirty.rbxl", &dirty);

    repo.cmd()
        .args([
            "dehydrate",
            "--input",
            "dirty.rbxl",
            "--output",
            "forced_dehyd.rbxl",
            "--force",
        ])
        .assert()
        .success();

    // 2. promote rejects external Variant::Ref pointing outside target subtree
    let mut ext_dom = read_binary_file(&repo.path().join("game.rbxl")).unwrap();
    let ext_target = find_instance_by_path(&ext_dom, "Workspace/Maps/Arena/OutsidePart").unwrap();
    let bar_for_ext = find_instance_by_path(&ext_dom, "Workspace/Maps/Arena/Barricade_01").unwrap();
    ext_dom.insert(
        bar_for_ext,
        InstanceBuilder::new("ObjectValue")
            .with_name("BadExternalLink")
            .with_property("Value", ext_target),
    );
    repo.write_place("ext_ref.rbxl", &ext_dom);
    let _ = outside_part;

    let out_ext = repo
        .cmd()
        .args([
            "--format",
            "json",
            "promote",
            "--input",
            "ext_ref.rbxl",
            "--instance",
            "Workspace/Maps/Arena/Barricade_01",
        ])
        .output()
        .unwrap();
    assert_eq!(out_ext.status.code(), Some(1));
    assert_eq!(
        parse_report(&out_ext.stdout).diagnostics[0].code,
        "EXTERNAL_REF_ERROR"
    );

    // 3. Explicit missing --config returns exit 1 with CONFIG_ERROR JSON
    let out_cfg = repo
        .cmd()
        .args([
            "--config",
            "does_not_exist.toml",
            "--format",
            "json",
            "validate",
            "assets/prefabs",
        ])
        .output()
        .unwrap();
    assert_eq!(out_cfg.status.code(), Some(1));
    assert_eq!(
        parse_report(&out_cfg.stdout).diagnostics[0].code,
        "CONFIG_ERROR"
    );
}

// ---------------------------------------------------------------------------
// 9. Zero-Panic Malformed-Input Safety Tests
// ---------------------------------------------------------------------------

#[test]
fn malformed_corrupted_truncated_and_wrong_ext_never_panic() {
    let repo = FixtureRepo::new();
    repo.write_prefab("props/barricade", &build_barricade_prefab(false));

    // Empty 0-byte .rbxl
    fs::write(repo.path().join("empty.rbxl"), b"").unwrap();
    // Garbage magic header
    fs::write(
        repo.path().join("garbage.rbxl"),
        b"not a roblox binary file at all",
    )
    .unwrap();
    // Truncated header + valid magic
    let mut trunc = Vec::new();
    trunc.extend_from_slice(b"<roblox!\x89\xff\r\n\x1a\n\x00\x00");
    trunc.extend_from_slice(&[0u8; 16]);
    fs::write(repo.path().join("truncated.rbxl"), &trunc).unwrap();
    // Non-zero chunk reserved field (would panic rbx_binary without preflight)
    let mut bad_reserved = Vec::new();
    bad_reserved.extend_from_slice(b"<roblox!\x89\xff\r\n\x1a\n\x00\x00");
    bad_reserved.extend_from_slice(&0u32.to_le_bytes());
    bad_reserved.extend_from_slice(&0u32.to_le_bytes());
    bad_reserved.extend_from_slice(&[0u8; 8]);
    bad_reserved.extend_from_slice(b"END\0");
    bad_reserved.extend_from_slice(&0u32.to_le_bytes());
    bad_reserved.extend_from_slice(&9u32.to_le_bytes());
    bad_reserved.extend_from_slice(&42u32.to_le_bytes()); // non-zero reserved!
    bad_reserved.extend_from_slice(b"</roblox>");
    fs::write(repo.path().join("bad_reserved.rbxl"), &bad_reserved).unwrap();
    // Huge uncompressed_len OOM trap
    let mut huge_len = Vec::new();
    huge_len.extend_from_slice(b"<roblox!\x89\xff\r\n\x1a\n\x00\x00");
    huge_len.extend_from_slice(&[0u8; 16]);
    huge_len.extend_from_slice(b"INST");
    huge_len.extend_from_slice(&0u32.to_le_bytes());
    huge_len.extend_from_slice(&u32::MAX.to_le_bytes());
    huge_len.extend_from_slice(&0u32.to_le_bytes());
    fs::write(repo.path().join("huge.rbxl"), &huge_len).unwrap();
    // Wrong extension
    fs::write(repo.path().join("wrong.txt"), b"hello").unwrap();

    for bad in [
        "empty.rbxl",
        "garbage.rbxl",
        "truncated.rbxl",
        "bad_reserved.rbxl",
        "huge.rbxl",
        "wrong.txt",
    ] {
        for subcmd in ["hydrate", "dehydrate", "validate"] {
            let out = match subcmd {
                "hydrate" => repo
                    .cmd()
                    .args([
                        "--format", "json", "hydrate", "--input", bad, "--output", "out.rbxl",
                    ])
                    .output()
                    .unwrap(),
                "dehydrate" => repo
                    .cmd()
                    .args([
                        "--format",
                        "json",
                        "dehydrate",
                        "--input",
                        bad,
                        "--output",
                        "out.rbxl",
                    ])
                    .output()
                    .unwrap(),
                _ => repo
                    .cmd()
                    .args(["--format", "json", "validate", bad])
                    .output()
                    .unwrap(),
            };
            assert_eq!(out.status.code(), Some(1), "{subcmd} on {bad} must exit 1");
            let report = parse_report(&out.stdout);
            assert!(!report.ok);
            assert!(!report.diagnostics.is_empty());
        }
    }
}

// ---------------------------------------------------------------------------
// 10. Real Studio Property Parity & Studio Fixture Directory Harness
// ---------------------------------------------------------------------------

#[test]
fn studio_property_parity_and_studio_fixture_auto_discovery() {
    let repo = FixtureRepo::new();

    // Synthetic Studio-grade prefab with MeshPart (SharedString + Content), SurfaceAppearance,
    // WeldConstraint (Part0Internal/Part1Internal), Motor6D, PivotOffset, Attributes, Tags
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let mut root_attrs = Attributes::new();
    root_attrs.insert("AssetTier".to_string(), Variant::String("Hero".to_string()));
    let model = dom.insert(
        dom.root_ref(),
        InstanceBuilder::new("Model")
            .with_name("HeroTurret")
            .with_property("Attributes", root_attrs)
            .with_property("Tags", Tags::from(vec!["Interactive".to_string()]))
            .with_property(
                "WorldPivotData",
                Variant::OptionalCFrame(Some(CFrame::identity())),
            ),
    );
    let phys_blob = SharedString::new(vec![1, 2, 3, 4, 5, 6, 7, 8]);
    let mesh_base = dom.insert(
        model,
        InstanceBuilder::new("MeshPart")
            .with_name("Chassis")
            .with_property("Size", Vector3::new(4.0, 2.0, 4.0))
            .with_property(
                "CFrame",
                CFrame::new(Vector3::new(0.0, 1.0, 0.0), Matrix3::identity()),
            )
            .with_property(
                "PivotOffset",
                CFrame::new(Vector3::new(0.0, -1.0, 0.0), Matrix3::identity()),
            )
            .with_property("MeshContent", Content::from_uri("rbxassetid://123456"))
            .with_property("TextureContent", Content::from_uri("rbxassetid://555555"))
            .with_property("PhysicalConfigData", phys_blob.clone())
            .with_property("Anchored", true),
    );
    let head_part = dom.insert(
        model,
        make_part(
            "Head",
            Vector3::new(2.0, 1.0, 2.0),
            CFrame::new(Vector3::new(0.0, 2.5, 0.0), Matrix3::identity()),
        ),
    );
    dom.insert(
        mesh_base,
        InstanceBuilder::new("SurfaceAppearance")
            .with_name("Paint")
            .with_property("ColorMapContent", Content::from_uri("rbxassetid://999")),
    );
    dom.insert(
        mesh_base,
        InstanceBuilder::new("WeldConstraint")
            .with_name("StudioWeld")
            .with_property("Part0Internal", mesh_base)
            .with_property("Part1Internal", head_part),
    );
    dom.insert(
        mesh_base,
        InstanceBuilder::new("Motor6D")
            .with_name("YawJoint")
            .with_property("Part0", mesh_base)
            .with_property("Part1", head_part)
            .with_property(
                "C0",
                CFrame::new(Vector3::new(0.0, 1.0, 0.0), Matrix3::identity()),
            )
            .with_property(
                "C1",
                CFrame::new(Vector3::new(0.0, -0.5, 0.0), Matrix3::identity()),
            ),
    );
    dom.insert(
        model,
        InstanceBuilder::new("ObjectValue")
            .with_name("TargetObj")
            .with_property("Value", head_part),
    );
    dom.get_by_ref_mut(model)
        .unwrap()
        .properties
        .insert(ustr("PrimaryPart"), Variant::Ref(mesh_base));
    repo.write_prefab("props/hero_turret", &dom);

    let (mut place, map) = make_base_place_with_map("Arena");
    place.insert(
        map,
        make_stub(
            "Turret_01",
            "props/hero_turret",
            CFrame::new(Vector3::new(10.0, 0.0, -5.0), Matrix3::identity()),
            vec![],
            vec![],
        ),
    );
    repo.write_place("raw.rbxl", &place);

    repo.cmd()
        .args(["hydrate", "--input", "raw.rbxl", "--output", "game.rbxl"])
        .assert()
        .success();

    let hyd = read_binary_file(&repo.path().join("game.rbxl")).unwrap();
    let turret_ref = find_instance_by_path(&hyd, "Workspace/Maps/Arena/Turret_01").unwrap();
    let turret_refs: HashSet<Ref> = hyd
        .descendants_of(turret_ref)
        .map(|i| i.referent())
        .collect();
    let chassis = hyd
        .get_by_ref(find_instance_by_path(&hyd, "Workspace/Maps/Arena/Turret_01/Chassis").unwrap())
        .unwrap();
    assert_eq!(
        chassis.properties.get(&ustr("PhysicalConfigData")),
        Some(&Variant::SharedString(phys_blob))
    );
    assert_eq!(
        chassis.properties.get(&ustr("MeshContent")),
        Some(&Variant::Content(Content::from_uri("rbxassetid://123456")))
    );
    let weld = hyd
        .get_by_ref(
            find_instance_by_path(&hyd, "Workspace/Maps/Arena/Turret_01/Chassis/StudioWeld")
                .unwrap(),
        )
        .unwrap();
    let Variant::Ref(p0) = weld
        .properties
        .get(&ustr("Part0"))
        .or_else(|| weld.properties.get(&ustr("Part0Internal")))
        .expect("expected Part0 or Part0Internal Ref")
    else {
        panic!("expected Ref variant");
    };
    assert!(turret_refs.contains(p0));

    // Promote and verify dehydrate still passes cleanly
    repo.cmd()
        .args([
            "promote",
            "--input",
            "game.rbxl",
            "--instance",
            "Workspace/Maps/Arena/Turret_01",
        ])
        .assert()
        .success();
    repo.cmd()
        .args([
            "dehydrate",
            "--input",
            "game.rbxl",
            "--output",
            "dehyd.rbxl",
        ])
        .assert()
        .success();

    // Auto-discover any real Studio-saved .rbxm fixtures in tests/fixtures/studio/
    let studio_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/studio");
    let mut discovered_fixtures = 0usize;
    if studio_dir.exists() {
        let mut fixture_paths: Vec<PathBuf> = fs::read_dir(&studio_dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("rbxm"))
            .collect();
        fixture_paths.sort();

        for p in fixture_paths {
            discovered_fixtures += 1;
            let stem = p.file_stem().unwrap().to_string_lossy().to_string();
            let r = FixtureRepo::new();
            let dest_prefab = r.path().join("assets/prefabs").join(format!("{stem}.rbxm"));
            fs::create_dir_all(dest_prefab.parent().unwrap()).unwrap();
            fs::copy(&p, &dest_prefab).expect("copy raw studio fixture");

            let loaded = read_binary_file(&dest_prefab).expect("studio fixture must deserialize");
            let canon_root_ref = loaded.root().children()[0];
            let canon_root = loaded.get_by_ref(canon_root_ref).unwrap();
            let expected_attr_count = get_attributes(canon_root).map_or(0, |a| a.len());
            let expected_tags: Vec<String> = get_tags(canon_root)
                .map(|t| t.iter().map(str::to_owned).collect())
                .unwrap_or_default();

            let (mut pl, mp) = make_base_place_with_map("StudioMap");
            let stamp_cf = CFrame::new(
                Vector3::new(12.5, 3.0, -7.25),
                from_orientation_yxz(0.15, 0.85, -0.1),
            );
            pl.insert(mp, make_stub("Stamp", &stem, stamp_cf, vec![], vec![]));
            r.write_place("raw.rbxl", &pl);

            // 1. Validate raw Studio binary directly and via prefab_dir
            r.cmd()
                .args(["validate", "assets/prefabs"])
                .assert()
                .success();

            // 2. Hydrate -> dehydrate -> hydrate round-trip at non-trivial CFrame
            r.cmd()
                .args(["hydrate", "--input", "raw.rbxl", "--output", "game.rbxl"])
                .assert()
                .success();
            let hyd = read_binary_file(&r.path().join("game.rbxl")).unwrap();
            let stamp_ref = find_instance_by_path(&hyd, "Workspace/Maps/StudioMap/Stamp").unwrap();
            assert!(approx_eq_cframe(
                resolve_model_pivot(&hyd, stamp_ref),
                stamp_cf,
                1e-4
            ));
            let stamp_inst = hyd.get_by_ref(stamp_ref).unwrap();
            assert!(
                get_attributes(stamp_inst).map_or(0, |a| a.len()) >= expected_attr_count,
                "Studio fixture attributes lost on hydrate"
            );
            for tag in &expected_tags {
                assert!(
                    get_tags(stamp_inst).is_some_and(|t| t.iter().any(|x| x == tag)),
                    "Studio fixture tag '{tag}' lost on hydrate"
                );
            }

            r.cmd()
                .args([
                    "dehydrate",
                    "--input",
                    "game.rbxl",
                    "--output",
                    "dehyd.rbxl",
                ])
                .assert()
                .success();
            r.cmd()
                .args(["hydrate", "--input", "dehyd.rbxl", "--output", "game2.rbxl"])
                .assert()
                .success();

            // 3. Promote back to canonical .rbxm, verify property/ref parity, re-validate, and round-trip again
            r.cmd()
                .args([
                    "promote",
                    "--input",
                    "game2.rbxl",
                    "--instance",
                    "Workspace/Maps/StudioMap/Stamp",
                ])
                .assert()
                .success();

            let promoted = read_binary_file(&dest_prefab).unwrap();
            let promoted_root_ref = promoted.root().children()[0];
            assert!(approx_eq_cframe(
                resolve_model_pivot(&promoted, promoted_root_ref),
                CFrame::identity(),
                1e-4
            ));
            assert!(
                find_dangling_refs(&promoted, promoted_root_ref).is_empty(),
                "promoted Studio fixture '{stem}' has dangling Refs"
            );
            let promoted_root = promoted.get_by_ref(promoted_root_ref).unwrap();
            assert_eq!(
                get_attributes(promoted_root).map_or(0, |a| a.len()),
                expected_attr_count,
                "Studio fixture '{stem}' attribute count changed after promote"
            );
            for tag in &expected_tags {
                assert!(
                    get_tags(promoted_root).is_some_and(|t| t.iter().any(|x| x == tag)),
                    "Studio fixture '{stem}' lost tag '{tag}' after promote"
                );
            }

            r.cmd()
                .args(["validate", "assets/prefabs"])
                .assert()
                .success();
            r.cmd()
                .args([
                    "dehydrate",
                    "--input",
                    "game2.rbxl",
                    "--output",
                    "dehyd2.rbxl",
                ])
                .assert()
                .success();
            r.cmd()
                .args([
                    "hydrate",
                    "--input",
                    "dehyd2.rbxl",
                    "--output",
                    "game3.rbxl",
                ])
                .assert()
                .success();

            if stem == "totem_pole" {
                let g3 = read_binary_file(&r.path().join("game3.rbxl")).unwrap();
                let s3 = find_instance_by_path(&g3, "Workspace/Maps/StudioMap/Stamp").unwrap();
                let s3_refs: HashSet<Ref> =
                    g3.descendants_of(s3).map(|inst| inst.referent()).collect();
                let crown_ref =
                    find_instance_by_path(&g3, "Workspace/Maps/StudioMap/Stamp/CrownRef").unwrap();
                assert!(matches!(
                    g3.get_by_ref(crown_ref).unwrap().properties.get(&ustr("Value")),
                    Some(Variant::Ref(r)) if s3_refs.contains(r)
                ));
                let weld_base =
                    find_instance_by_path(&g3, "Workspace/Maps/StudioMap/Stamp/Column/WeldBase")
                        .unwrap();
                let weld_inst = g3.get_by_ref(weld_base).unwrap();
                let has_internal_p0 = matches!(
                    weld_inst
                        .properties
                        .get(&ustr("Part0"))
                        .or_else(|| weld_inst.properties.get(&ustr("Part0Internal"))),
                    Some(Variant::Ref(r)) if s3_refs.contains(r)
                );
                assert!(has_internal_p0, "totem_pole WeldBase Part0 ref missing");
                assert!(
                    find_instance_by_path(
                        &g3,
                        "Workspace/Maps/StudioMap/Stamp/Column/LanternMount/CarvingGlow",
                    )
                    .is_ok()
                );
            }
        }
    }
    assert!(
        discovered_fixtures >= 1,
        "expected at least one .rbxm fixture in {}",
        studio_dir.display()
    );
}

// ---------------------------------------------------------------------------
// 11. Actionable Exit-Code-2 Diffs, --dry-run & Idempotency
// ---------------------------------------------------------------------------

#[test]
fn actionable_dirty_diffs_dry_run_and_idempotency() {
    let repo = FixtureRepo::new();
    repo.write_prefab("props/barricade", &build_barricade_prefab(false));
    repo.write_prefab("rooms/guard_post", &build_guard_post_prefab());

    let (mut place, map) = make_base_place_with_map("Yard");
    place.insert(
        map,
        make_stub(
            "Barricade_01",
            "props/barricade",
            CFrame::identity(),
            vec![],
            vec![],
        ),
    );
    repo.write_place("raw.rbxl", &place);

    // --dry-run hydrate does not write output
    let out_hyd_dry = repo
        .cmd()
        .args([
            "--format",
            "json",
            "hydrate",
            "--input",
            "raw.rbxl",
            "--output",
            "dry_game.rbxl",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert_eq!(out_hyd_dry.status.code(), Some(0));
    assert!(!repo.path().join("dry_game.rbxl").exists());
    let hyd_dry_report = parse_report(&out_hyd_dry.stdout);
    assert_eq!(hyd_dry_report.summary["dry_run"], true);

    // Real hydrate
    repo.cmd()
        .args(["hydrate", "--input", "raw.rbxl", "--output", "game.rbxl"])
        .assert()
        .success();

    // Edit PlankB size AND add a child -> dehydrate exit 2 reports exact deltas + recovery hint
    let mut dirty = read_binary_file(&repo.path().join("game.rbxl")).unwrap();
    let b_ref = find_instance_by_path(&dirty, "Workspace/Maps/Yard/Barricade_01").unwrap();
    let plank_b = find_instance_by_path(&dirty, "Workspace/Maps/Yard/Barricade_01/PlankB").unwrap();
    dirty
        .get_by_ref_mut(plank_b)
        .unwrap()
        .properties
        .insert(ustr("Size"), Variant::Vector3(Vector3::new(10.0, 1.0, 0.5)));
    dirty.insert(
        b_ref,
        make_part(
            "ExtraSandbag",
            Vector3::new(1.0, 1.0, 1.0),
            CFrame::identity(),
        ),
    );
    repo.write_place("dirty.rbxl", &dirty);

    let out_diff = repo
        .cmd()
        .args([
            "--format",
            "json",
            "dehydrate",
            "--input",
            "dirty.rbxl",
            "--output",
            "should_not_exist.rbxl",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert_eq!(out_diff.status.code(), Some(2));
    assert!(!repo.path().join("should_not_exist.rbxl").exists());
    let diff_msg = &parse_report(&out_diff.stdout).diagnostics[0].message;
    assert!(diff_msg.contains("PlankB.Size"), "got: {diff_msg}");
    assert!(
        diff_msg.contains("added Part 'ExtraSandbag'"),
        "got: {diff_msg}"
    );
    assert!(diff_msg.contains("totem promote"), "got: {diff_msg}");

    // promote --dry-run does not modify canonical .rbxm
    let before_bytes = fs::read(repo.path().join("assets/prefabs/props/barricade.rbxm")).unwrap();
    let out_prom_dry = repo
        .cmd()
        .args([
            "--format",
            "json",
            "promote",
            "--input",
            "dirty.rbxl",
            "--instance",
            "Workspace/Maps/Yard/Barricade_01",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert_eq!(out_prom_dry.status.code(), Some(0));
    assert_eq!(
        before_bytes,
        fs::read(repo.path().join("assets/prefabs/props/barricade.rbxm")).unwrap()
    );

    // Real promote + idempotent second promote (reports unchanged: true)
    repo.cmd()
        .args([
            "promote",
            "--input",
            "dirty.rbxl",
            "--instance",
            "Workspace/Maps/Yard/Barricade_01",
        ])
        .assert()
        .success();
    let out_prom_2 = repo
        .cmd()
        .args([
            "--format",
            "json",
            "promote",
            "--input",
            "dirty.rbxl",
            "--instance",
            "Workspace/Maps/Yard/Barricade_01",
        ])
        .output()
        .unwrap();
    assert_eq!(out_prom_2.status.code(), Some(0));
    assert_eq!(parse_report(&out_prom_2.stdout).summary["unchanged"], true);

    // totem init (creates totem.toml matching defaults, refuses without --force, overwrites with --force)
    let default_cfg = TotemConfig::default();
    for cls in ["Script", "LocalScript", "ModuleScript"] {
        assert!(
            default_cfg
                .validation
                .banned_classes
                .contains(&cls.to_string()),
            "default banned_classes should contain {cls}"
        );
    }
    repo.cmd().args(["init"]).assert().success();
    let cfg_path = repo.path().join("totem.toml");
    assert!(cfg_path.exists());
    let loaded_cfg = TotemConfig::load(Some(&cfg_path)).expect("load generated totem.toml");
    assert_eq!(loaded_cfg.prefab_dir, default_cfg.prefab_dir);
    assert_eq!(loaded_cfg.attribute_name, default_cfg.attribute_name);
    assert_eq!(loaded_cfg.search_roots, default_cfg.search_roots);
    assert_eq!(loaded_cfg.palette, default_cfg.palette);
    assert_eq!(loaded_cfg.validation, default_cfg.validation);
    assert_eq!(
        repo.cmd().args(["init"]).output().unwrap().status.code(),
        Some(1)
    );
    repo.cmd().args(["init", "--force"]).assert().success();

    // Unknown key in totem.toml rejected cleanly with CONFIG_ERROR
    let bad_cfg = repo.path().join("bad_totem.toml");
    fs::write(&bad_cfg, "prefab_directory = \"assets/prefabs\"\n").unwrap();
    let out_bad_cfg = repo
        .cmd()
        .args([
            "--config",
            bad_cfg.to_str().unwrap(),
            "--format",
            "json",
            "validate",
            "assets/prefabs",
        ])
        .output()
        .unwrap();
    assert_eq!(out_bad_cfg.status.code(), Some(1));
    assert_eq!(
        parse_report(&out_bad_cfg.stdout).diagnostics[0].code,
        "CONFIG_ERROR"
    );
}

#[test]
fn studio_valid_child_hash_attr_and_missing_hash_dirty_check() {
    assert_eq!(TOTEM_CHILD_HASH_ATTR, "TotemChildHash");
    assert!(!TOTEM_CHILD_HASH_ATTR.starts_with('_'));
    assert!(
        !TOTEM_CHILD_HASH_ATTR
            .to_ascii_lowercase()
            .starts_with("rbx")
    );

    let repo = FixtureRepo::new();
    repo.write_prefab("props/barricade", &build_barricade_prefab(false));

    let (mut place, map) = make_base_place_with_map("Arena");
    place.insert(
        map,
        make_stub(
            "Barricade_01",
            "props/barricade",
            CFrame::new(Vector3::new(10.0, 0.0, 0.0), Matrix3::identity()),
            vec![],
            vec![],
        ),
    );
    repo.write_place("raw.rbxl", &place);

    // Dev hydrate writes `TotemChildHash` in Play-safe `v1:<base64>` format (47 chars <= 50)
    repo.cmd()
        .args(["hydrate", "--input", "raw.rbxl", "--output", "game.rbxl"])
        .assert()
        .success();
    let hyd = read_binary_file(&repo.path().join("game.rbxl")).unwrap();
    let bar_ref = find_instance_by_path(&hyd, "Workspace/Maps/Arena/Barricade_01").unwrap();
    let bar_attrs = get_attributes(hyd.get_by_ref(bar_ref).unwrap()).unwrap();
    let bar_hash = get_attr_string(bar_attrs, TOTEM_CHILD_HASH_ATTR)
        .unwrap()
        .expect("TotemChildHash attribute on hydrated model");
    assert_valid_child_hash_format(bar_hash);

    // Release hydrate omits `TotemChildHash`
    repo.cmd()
        .args([
            "hydrate",
            "--release",
            "--input",
            "raw.rbxl",
            "--output",
            "release.rbxl",
        ])
        .assert()
        .success();
    let rel = read_binary_file(&repo.path().join("release.rbxl")).unwrap();
    let rel_ref = find_instance_by_path(&rel, "Workspace/Maps/Arena/Barricade_01").unwrap();
    let rel_attrs = get_attributes(rel.get_by_ref(rel_ref).unwrap()).unwrap();
    assert!(rel_attrs.get(TOTEM_CHILD_HASH_ATTR).is_none());

    // Unedited release placement (no TotemChildHash) still dehydrates cleanly
    repo.cmd()
        .args([
            "dehydrate",
            "--input",
            "release.rbxl",
            "--output",
            "dehyd_release_clean.rbxl",
        ])
        .assert()
        .success();

    // Edited placement without `TotemChildHash` (e.g. edited release build)
    // still triggers DIRTY_CHILD exit 2 instead of silently losing child edits!
    let mut no_hash_dirty = rel;
    let rel_plank =
        find_instance_by_path(&no_hash_dirty, "Workspace/Maps/Arena/Barricade_01/PlankA").unwrap();
    no_hash_dirty
        .get_by_ref_mut(rel_plank)
        .unwrap()
        .properties
        .insert(ustr("Size"), Variant::Vector3(Vector3::new(9.0, 1.0, 1.0)));
    repo.write_place("no_hash_dirty.rbxl", &no_hash_dirty);
    let out_no_hash_dirty = repo
        .cmd()
        .args([
            "--format",
            "json",
            "dehydrate",
            "--input",
            "no_hash_dirty.rbxl",
            "--output",
            "should_not_exist.rbxl",
        ])
        .output()
        .unwrap();
    assert_eq!(out_no_hash_dirty.status.code(), Some(2));
    assert_eq!(
        parse_report(&out_no_hash_dirty.stdout).diagnostics[0].code,
        "DIRTY_CHILD"
    );
}

#[test]
fn dehydrate_strips_inherited_canonical_defaults_and_preserves_overrides() {
    let repo = FixtureRepo::new();
    repo.write_config(
        r#"
search_roots = ["Workspace/Maps", "Workspace/Maps/Lane"]
"#,
    );

    let mut bar_dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let mut bar_attrs = Attributes::new();
    bar_attrs.insert(
        "ChudBarricadeMaxHealth".to_string(),
        Variant::Float64(150.0),
    );
    bar_attrs.insert("ChudBarricadeStages".to_string(), Variant::Float64(3.0));
    bar_attrs.insert(
        "ChudBarricadeDamageTeam".to_string(),
        Variant::String("Survivors".to_string()),
    );
    let bar_root = bar_dom.insert(
        bar_dom.root_ref(),
        InstanceBuilder::new("Model")
            .with_name("Barricade")
            .with_property("Attributes", bar_attrs)
            .with_property("Tags", Tags::from(vec!["Barricade".to_string()]))
            .with_property("LevelOfDetail", Variant::Enum(rbx_types::Enum::from_u32(3))),
    );
    let base = bar_dom.insert(
        bar_root,
        make_part("Base", Vector3::new(5.0, 0.4, 16.0), CFrame::identity()),
    );
    bar_dom
        .get_by_ref_mut(bar_root)
        .unwrap()
        .properties
        .insert(ustr("PrimaryPart"), Variant::Ref(base));
    repo.write_prefab("barricade", &bar_dom);

    let (mut place, lane) = make_base_place_with_map("Lane");
    place.insert(
        lane,
        make_stub(
            "Barricade_01",
            "barricade",
            CFrame::new(Vector3::new(80.0, 0.7, 0.0), Matrix3::identity()),
            vec![],
            vec![],
        ),
    );
    place.insert(
        lane,
        make_stub(
            "Barricade_02",
            "barricade",
            CFrame::new(Vector3::new(110.0, 0.7, 0.0), Matrix3::identity()),
            vec![
                ("ChudBarricadeMaxHealth", Variant::Float64(300.0)),
                ("Zone", Variant::String("North".to_string())),
            ],
            vec!["Boss"],
        ),
    );
    repo.write_place("raw.rbxl", &place);

    repo.cmd()
        .args(["hydrate", "--input", "raw.rbxl", "--output", "game.rbxl"])
        .assert()
        .success();

    let dehyd_out = repo
        .cmd()
        .args([
            "--format",
            "json",
            "dehydrate",
            "--input",
            "game.rbxl",
            "--output",
            "dehydrated.rbxl",
        ])
        .output()
        .unwrap();
    assert_eq!(dehyd_out.status.code(), Some(0));
    // Overlapping search_roots must not double-count dehydrated placements
    assert_eq!(parse_report(&dehyd_out.stdout).summary["dehydrated"], 2);

    let dehyd = read_binary_file(&repo.path().join("dehydrated.rbxl")).unwrap();
    let b1 = dehyd
        .get_by_ref(find_instance_by_path(&dehyd, "Workspace/Maps/Lane/Barricade_01").unwrap())
        .unwrap();
    let b1_attrs = get_attributes(b1).unwrap();
    assert_eq!(b1_attrs.len(), 1);
    assert_eq!(get_raw_string_attr(b1, "PrefabId"), Some("barricade"));
    assert!(
        get_tags(b1).is_none_or(|t| t.is_empty()),
        "canonical tag leaked onto Barricade_01: {:?}",
        b1.properties.get(&ustr("Tags"))
    );
    assert!(!b1.properties.contains_key(&ustr("LevelOfDetail")));

    let b2 = dehyd
        .get_by_ref(find_instance_by_path(&dehyd, "Workspace/Maps/Lane/Barricade_02").unwrap())
        .unwrap();
    let b2_attrs = get_attributes(b2).unwrap();
    assert_eq!(b2_attrs.len(), 3);
    assert_eq!(get_raw_string_attr(b2, "PrefabId"), Some("barricade"));
    assert_eq!(
        b2_attrs.get("ChudBarricadeMaxHealth"),
        Some(&Variant::Float64(300.0))
    );
    assert_eq!(get_raw_string_attr(b2, "Zone"), Some("North"));
    assert!(b2_attrs.get("ChudBarricadeStages").is_none());
    assert!(b2_attrs.get("ChudBarricadeDamageTeam").is_none());
    assert_eq!(
        get_tags(b2).unwrap().iter().collect::<Vec<&str>>(),
        vec!["Boss"]
    );
    assert!(!b2.properties.contains_key(&ustr("LevelOfDetail")));

    // Update canonical prefab defaults (stages 3 -> 4, tag Barricade -> Destructible) and re-hydrate:
    // neither Barricade_01 nor Barricade_02 kept sticky canonical defaults!
    let mut updated_attrs = Attributes::new();
    updated_attrs.insert(
        "ChudBarricadeMaxHealth".to_string(),
        Variant::Float64(150.0),
    );
    updated_attrs.insert("ChudBarricadeStages".to_string(), Variant::Float64(4.0));
    updated_attrs.insert(
        "ChudBarricadeDamageTeam".to_string(),
        Variant::String("Survivors".to_string()),
    );
    let bar_root_mut = bar_dom.get_by_ref_mut(bar_root).unwrap();
    bar_root_mut
        .properties
        .insert(ustr("Attributes"), Variant::Attributes(updated_attrs));
    bar_root_mut.properties.insert(
        ustr("Tags"),
        Variant::Tags(Tags::from(vec!["Destructible".to_string()])),
    );
    repo.write_prefab("barricade", &bar_dom);

    repo.cmd()
        .args([
            "hydrate",
            "--input",
            "dehydrated.rbxl",
            "--output",
            "rehydrated.rbxl",
        ])
        .assert()
        .success();

    let rehyd = read_binary_file(&repo.path().join("rehydrated.rbxl")).unwrap();
    let r1 = rehyd
        .get_by_ref(find_instance_by_path(&rehyd, "Workspace/Maps/Lane/Barricade_01").unwrap())
        .unwrap();
    assert_eq!(
        get_attributes(r1).unwrap().get("ChudBarricadeStages"),
        Some(&Variant::Float64(4.0))
    );
    assert_eq!(
        get_tags(r1).unwrap().iter().collect::<Vec<&str>>(),
        vec!["Destructible"]
    );

    let r2 = rehyd
        .get_by_ref(find_instance_by_path(&rehyd, "Workspace/Maps/Lane/Barricade_02").unwrap())
        .unwrap();
    assert_eq!(
        get_attributes(r2).unwrap().get("ChudBarricadeMaxHealth"),
        Some(&Variant::Float64(300.0))
    );
    assert_eq!(
        get_attributes(r2).unwrap().get("ChudBarricadeStages"),
        Some(&Variant::Float64(4.0))
    );
    assert_eq!(
        get_tags(r2).unwrap().iter().collect::<Vec<&str>>(),
        vec!["Boss", "Destructible"]
    );
}

#[test]
fn dehydrate_preserves_rojo_primary_id_without_collisions_and_promote_strips_rojo_attrs() {
    let repo = FixtureRepo::new();
    repo.write_prefab("props/barricade", &build_barricade_prefab(false));

    let (mut place, map) = make_base_place_with_map("CorridorMap");
    let corridor = place.insert(map, InstanceBuilder::new("Model").with_name("Corridor"));
    place.insert(
        corridor,
        make_stub(
            "Barricade_01",
            "props/barricade",
            CFrame::new(Vector3::new(10.0, 0.0, 0.0), Matrix3::identity()),
            vec![(
                ROJO_TARGET_PRIMARY_PART_ATTR,
                Variant::String("rojo-id-01".into()),
            )],
            vec![],
        ),
    );
    // Simulate duplicate in Studio sharing the same Rojo_Target_PrimaryPart
    place.insert(
        corridor,
        make_stub(
            "Barricade_02",
            "props/barricade",
            CFrame::new(Vector3::new(20.0, 0.0, 0.0), Matrix3::identity()),
            vec![(
                ROJO_TARGET_PRIMARY_PART_ATTR,
                Variant::String("rojo-id-01".into()),
            )],
            vec![],
        ),
    );
    repo.write_place("raw.rbxl", &place);

    // Release hydrate strips Rojo_Target_PrimaryPart
    repo.cmd()
        .args([
            "hydrate",
            "--release",
            "--input",
            "raw.rbxl",
            "--output",
            "release.rbxl",
        ])
        .assert()
        .success();
    let rel = read_binary_file(&repo.path().join("release.rbxl")).unwrap();
    let rel_b1 = rel
        .get_by_ref(
            find_instance_by_path(&rel, "Workspace/Maps/CorridorMap/Corridor/Barricade_01")
                .unwrap(),
        )
        .unwrap();
    assert!(get_raw_string_attr(rel_b1, ROJO_TARGET_PRIMARY_PART_ATTR).is_none());

    // Dev hydrate keeps Rojo_Target_PrimaryPart so dehydrate can restore _TotemPivot's Rojo_Id
    repo.cmd()
        .args(["hydrate", "--input", "raw.rbxl", "--output", "game.rbxl"])
        .assert()
        .success();
    repo.cmd()
        .args([
            "dehydrate",
            "--input",
            "game.rbxl",
            "--output",
            "dehyd1.rbxl",
        ])
        .assert()
        .success();
    // Second dehydrate is idempotent (keeps restored Rojo_Id without false collision)
    repo.cmd()
        .args([
            "dehydrate",
            "--input",
            "dehyd1.rbxl",
            "--output",
            "dehyd2.rbxl",
        ])
        .assert()
        .success();

    let dehyd = read_binary_file(&repo.path().join("dehyd2.rbxl")).unwrap();
    let b1_piv = dehyd
        .get_by_ref(
            find_instance_by_path(
                &dehyd,
                "Workspace/Maps/CorridorMap/Corridor/Barricade_01/_TotemPivot",
            )
            .unwrap(),
        )
        .unwrap();
    assert_eq!(
        get_raw_string_attr(b1_piv, ROJO_ID_ATTR),
        Some("rojo-id-01")
    );
    let b1_stub = dehyd
        .get_by_ref(
            find_instance_by_path(&dehyd, "Workspace/Maps/CorridorMap/Corridor/Barricade_01")
                .unwrap(),
        )
        .unwrap();
    assert_eq!(
        get_raw_string_attr(b1_stub, ROJO_TARGET_PRIMARY_PART_ATTR),
        Some("rojo-id-01")
    );

    // Duplicate Barricade_02 did not get a colliding Rojo_Id and had stale Rojo_Target_PrimaryPart removed
    let b2_piv = dehyd
        .get_by_ref(
            find_instance_by_path(
                &dehyd,
                "Workspace/Maps/CorridorMap/Corridor/Barricade_02/_TotemPivot",
            )
            .unwrap(),
        )
        .unwrap();
    assert!(get_raw_string_attr(b2_piv, ROJO_ID_ATTR).is_none());
    let b2_stub = dehyd
        .get_by_ref(
            find_instance_by_path(&dehyd, "Workspace/Maps/CorridorMap/Corridor/Barricade_02")
                .unwrap(),
        )
        .unwrap();
    assert!(get_raw_string_attr(b2_stub, ROJO_TARGET_PRIMARY_PART_ATTR).is_none());

    // Promote on a Rojo-synced model strips Rojo_Id and Rojo_Target_* from canonical .rbxm
    let mut prom_place = read_binary_file(&repo.path().join("game.rbxl")).unwrap();
    let plank_a = find_instance_by_path(
        &prom_place,
        "Workspace/Maps/CorridorMap/Corridor/Barricade_01/PlankA",
    )
    .unwrap();
    let mut p_attrs = Attributes::new();
    p_attrs.insert(ROJO_ID_ATTR.to_string(), Variant::String("part-id".into()));
    prom_place
        .get_by_ref_mut(plank_a)
        .unwrap()
        .properties
        .insert(ustr("Attributes"), Variant::Attributes(p_attrs));
    repo.write_place("prom_rojo.rbxl", &prom_place);
    repo.cmd()
        .args([
            "promote",
            "--input",
            "prom_rojo.rbxl",
            "--instance",
            "Workspace/Maps/CorridorMap/Corridor/Barricade_01",
            "--id",
            "props/from_rojo",
            "--keep-root-overrides",
        ])
        .assert()
        .success();

    let promoted =
        read_binary_file(&repo.path().join("assets/prefabs/props/from_rojo.rbxm")).unwrap();
    for inst in promoted.descendants() {
        if let Some(attrs) = get_attributes(inst) {
            for (k, _) in attrs {
                assert!(k != ROJO_ID_ATTR && !k.starts_with("Rojo_Target_"));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 12. Local Roblox Studio Tests (opt-in via `cargo test -- --ignored`)
// ---------------------------------------------------------------------------

fn find_roblox_studio_binary() -> PathBuf {
    if let Some(custom) = std::env::var_os("TOTEM_STUDIO_BIN") {
        let path = PathBuf::from(custom);
        assert!(
            path.is_file(),
            "TOTEM_STUDIO_BIN does not point to an executable file: {}",
            path.display()
        );
        return path;
    }

    #[cfg(target_os = "macos")]
    {
        let path = PathBuf::from("/Applications/RobloxStudio.app/Contents/MacOS/RobloxStudio");
        if path.is_file() {
            return path;
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            let versions_dir = PathBuf::from(local_app_data)
                .join("Roblox")
                .join("Versions");
            if let Ok(entries) = fs::read_dir(&versions_dir) {
                for entry in entries.flatten() {
                    let candidate = entry.path().join("RobloxStudioBeta.exe");
                    if candidate.is_file() {
                        return candidate;
                    }
                }
            }
        }
    }

    panic!(
        "Roblox Studio binary not found. Install Roblox Studio or set TOTEM_STUDIO_BIN to its executable path."
    );
}

fn run_studio_luau(local_place: Option<&Path>, script_path: &Path) -> String {
    use std::process::{Command as StdCommand, Stdio};
    use std::time::{Duration, Instant};

    let studio_bin = find_roblox_studio_binary();
    let logs_dir = TempDir::new().expect("create studio log tempdir");
    let logs_root = fs::canonicalize(logs_dir.path()).expect("canonicalize tempdir");
    let out_file = logs_root.join("studio_output.log");
    let stdout_path = logs_root.join("studio_stdout.log");
    let stderr_path = logs_root.join("studio_stderr.log");

    let abs_script = fs::canonicalize(script_path).expect("canonicalize Luau script path");

    let stdout_file = fs::File::create(&stdout_path).expect("create stdout log");
    let stderr_file = fs::File::create(&stderr_path).expect("create stderr log");

    let mut cmd = StdCommand::new(&studio_bin);
    #[cfg(target_os = "macos")]
    cmd.arg("--background");
    cmd.args(["--task", "RunScript"]);
    if let Some(place) = local_place {
        let abs_place = fs::canonicalize(place).expect("canonicalize local .rbxl path");
        cmd.arg("--localPlaceFile").arg(abs_place);
    }
    cmd.arg("--runScriptFile")
        .arg(&abs_script)
        .arg("--outputFile")
        .arg(&out_file)
        .arg("--quitAfterExecution")
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));

    struct StudioProcessGuard(Option<std::process::Child>);
    impl Drop for StudioProcessGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    let mut guard = StudioProcessGuard(Some(cmd.spawn().expect("spawn Roblox Studio CLI")));
    let deadline = Instant::now() + Duration::from_secs(90);
    let status = loop {
        let child = guard.0.as_mut().expect("studio child handle");
        match child.try_wait().expect("poll Roblox Studio process") {
            Some(status) => {
                guard.0.take();
                break status;
            }
            None if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(200));
            }
            None => {
                drop(guard);
                let stdout_txt = fs::read_to_string(&stdout_path).unwrap_or_default();
                let stderr_txt = fs::read_to_string(&stderr_path).unwrap_or_default();
                panic!(
                    "Roblox Studio timed out after 90s.\nstdout:\n{stdout_txt}\nstderr:\n{stderr_txt}"
                );
            }
        }
    };

    let stdout_txt = fs::read_to_string(&stdout_path).unwrap_or_default();
    let stderr_txt = fs::read_to_string(&stderr_path).unwrap_or_default();
    assert!(
        status.success(),
        "Roblox Studio failed ({status}).\nstdout:\n{stdout_txt}\nstderr:\n{stderr_txt}"
    );

    fs::read_to_string(&out_file).unwrap_or_else(|e| {
        panic!(
            "failed to read Studio --outputFile {}: {e}\nstdout:\n{stdout_txt}\nstderr:\n{stderr_txt}",
            out_file.display()
        )
    })
}

fn cframe_to_luau_constructor(cf: CFrame) -> String {
    let p = cf.position;
    let m = cf.orientation;
    format!(
        "CFrame.new({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})",
        p.x, p.y, p.z, m.x.x, m.x.y, m.x.z, m.y.x, m.y.y, m.y.z, m.z.x, m.z.y, m.z.z
    )
}

#[test]
#[ignore = "requires a local Roblox Studio installation; run with `cargo test -- --ignored`"]
fn local_studio_runs_oracle_script_and_matches_fixture_and_hydrate() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script_path = manifest_dir.join("scripts/studio_oracle.luau");
    let oracle_path = manifest_dir.join("tests/fixtures/studio_oracle.json");

    let output = run_studio_luau(None, &script_path);
    let live_oracle: OracleFile = output
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with('{') {
                serde_json::from_str::<OracleFile>(trimmed).ok()
            } else {
                None
            }
        })
        .next()
        .unwrap_or_else(|| {
            panic!("could not find OracleFile JSON line in Studio output:\n{output}")
        });

    let committed_raw =
        fs::read_to_string(&oracle_path).expect("read committed studio_oracle.json");
    let committed: OracleFile =
        serde_json::from_str(&committed_raw).expect("parse committed studio_oracle.json");

    assert_eq!(live_oracle.schema_version, committed.schema_version);
    assert_eq!(live_oracle.cases.len(), committed.cases.len());
    for (live, expected) in live_oracle.cases.iter().zip(committed.cases.iter()) {
        assert_eq!(live.name, expected.name);
        assert!(
            approx_eq_cframe(
                live.target_pivot.to_cframe(),
                expected.target_pivot.to_cframe(),
                1e-5
            ),
            "target_pivot drifted for {}",
            live.name
        );
        assert!(
            approx_eq_cframe(
                live.resolved_pivot.to_cframe(),
                expected.resolved_pivot.to_cframe(),
                1e-5
            ),
            "resolved_pivot drifted for {}",
            live.name
        );
        assert_eq!(live.parts.len(), expected.parts.len());
        for (part_name, live_part) in &live.parts {
            let expected_part = expected
                .parts
                .get(part_name)
                .unwrap_or_else(|| panic!("missing part {part_name} in committed oracle"));
            assert!(
                approx_eq_cframe(live_part.to_cframe(), expected_part.to_cframe(), 1e-5),
                "part {part_name} CFrame drifted in {} compared to studio_oracle.json",
                live.name
            );
        }
    }

    assert_hydrate_matches_oracle(&live_oracle);
}

#[test]
#[ignore = "requires a local Roblox Studio installation; run with `cargo test -- --ignored`"]
fn local_studio_opens_hydrated_place_and_verifies_prefabs() {
    #[derive(Debug, Deserialize)]
    struct VerifyReport {
        ok: bool,
        checks: Vec<String>,
        error: Option<String>,
    }

    let repo = FixtureRepo::new();

    // Build a realistic prefab using serialized Studio property names (`Part0Internal`/`Part1Internal`
    // for WeldConstraint, `Motor6D`, `RopeConstraint`, `ObjectValue`, `PivotOffset`, `Attributes`,
    // `Tags`, and `UniqueId`s).
    let mut turret_dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let mut root_attrs = Attributes::new();
    root_attrs.insert(
        "Category".to_string(),
        Variant::String("Defense".to_string()),
    );
    root_attrs.insert("MaxHealth".to_string(), Variant::Float64(100.0));
    let turret_ref = turret_dom.insert(
        turret_dom.root_ref(),
        InstanceBuilder::new("Model")
            .with_name("Turret")
            .with_property("Attributes", root_attrs)
            .with_property("Tags", Tags::from(vec!["Interactive".to_string()])),
    );
    let chassis = turret_dom.insert(
        turret_ref,
        make_part(
            "Chassis",
            Vector3::new(4.0, 2.0, 4.0),
            CFrame::new(Vector3::new(0.0, 1.0, 0.0), Matrix3::identity()),
        )
        .with_property(
            "PivotOffset",
            CFrame::new(Vector3::new(0.0, -1.0, 0.0), Matrix3::identity()),
        ),
    );
    let head = turret_dom.insert(
        turret_ref,
        make_part(
            "Head",
            Vector3::new(2.0, 1.0, 2.0),
            CFrame::new(
                Vector3::new(0.0, 2.5, 0.25),
                from_orientation_yxz(0.15, 0.3, 0.0),
            ),
        ),
    );
    let att0 = turret_dom.insert(
        chassis,
        InstanceBuilder::new("Attachment")
            .with_name("Att0")
            .with_property(
                "CFrame",
                CFrame::new(Vector3::new(0.0, 1.0, 0.0), Matrix3::identity()),
            ),
    );
    let att1 = turret_dom.insert(
        head,
        InstanceBuilder::new("Attachment")
            .with_name("Att1")
            .with_property(
                "CFrame",
                CFrame::new(Vector3::new(0.0, -0.5, 0.0), Matrix3::identity()),
            ),
    );
    turret_dom.insert(
        chassis,
        InstanceBuilder::new("WeldConstraint")
            .with_name("StudioWeld")
            .with_property("Part0Internal", chassis)
            .with_property("Part1Internal", head),
    );
    turret_dom.insert(
        chassis,
        InstanceBuilder::new("Motor6D")
            .with_name("YawJoint")
            .with_property("Part0", chassis)
            .with_property("Part1", head),
    );
    turret_dom.insert(
        chassis,
        InstanceBuilder::new("RopeConstraint")
            .with_name("Cable")
            .with_property("Attachment0", att0)
            .with_property("Attachment1", att1),
    );
    turret_dom.insert(
        turret_ref,
        InstanceBuilder::new("ObjectValue")
            .with_name("HeadRef")
            .with_property("Value", head),
    );
    turret_dom
        .get_by_ref_mut(turret_ref)
        .unwrap()
        .properties
        .insert(ustr("PrimaryPart"), Variant::Ref(chassis));
    for r in turret_dom
        .descendants()
        .map(|i| i.referent())
        .collect::<Vec<_>>()
    {
        if r != turret_dom.root_ref() {
            turret_dom.get_by_ref_mut(r).unwrap().properties.insert(
                ustr("UniqueId"),
                Variant::UniqueId(UniqueId::now().unwrap()),
            );
        }
    }
    repo.write_prefab("props/turret", &turret_dom);
    repo.write_prefab("rooms/guard_post", &build_guard_post_prefab());

    let cf_t1 = CFrame::new(
        Vector3::new(15.0, 2.0, -8.0),
        from_orientation_yxz(0.1, 0.75, -0.05),
    );
    let cf_t2 = CFrame::new(
        Vector3::new(-12.0, 4.0, 10.0),
        from_orientation_yxz(-0.2, 1.4, 0.15),
    );
    let cf_gp = CFrame::new(
        Vector3::new(30.0, 0.0, 12.0),
        from_orientation_yxz(0.0, -0.5, 0.0),
    );

    let (mut place, map) = make_base_place_with_map("Arena");
    place.insert(
        map,
        make_stub(
            "Turret_01",
            "props/turret",
            cf_t1,
            vec![("MaxHealth", Variant::Float64(250.0))],
            vec!["Boss"],
        ),
    );
    place.insert(
        map,
        make_stub("Turret_02", "props/turret", cf_t2, vec![], vec![]),
    );
    place.insert(
        map,
        make_stub("GuardPost_01", "rooms/guard_post", cf_gp, vec![], vec![]),
    );
    repo.write_place("raw.rbxl", &place);

    repo.cmd()
        .args(["hydrate", "--input", "raw.rbxl", "--output", "game.rbxl"])
        .assert()
        .success();

    let luau_script = format!(
        r#"--!strict
local CollectionService = game:GetService("CollectionService")
local HttpService = game:GetService("HttpService")
local ServerStorage = game:GetService("ServerStorage")

local checks: {{ string }} = {{}}

local function closeCFrame(a: CFrame, b: CFrame, eps: number): boolean
	if (a.Position - b.Position).Magnitude > eps then
		return false
	end
	local delta = a * b:Inverse()
	local _, angle = delta:ToAxisAngle()
	return math.abs(angle) <= eps
end

local ok, err = pcall(function()
	local maps = workspace:WaitForChild("Maps", 5) :: Folder
	local arena = maps:WaitForChild("Arena", 5) :: Folder
	local t1 = arena:WaitForChild("Turret_01", 5) :: Model
	local t2 = arena:WaitForChild("Turret_02", 5) :: Model
	local gp = arena:WaitForChild("GuardPost_01", 5) :: Model

	local expT1 = {cf_t1}
	local expT2 = {cf_t2}
	local expGp = {cf_gp}

	assert(closeCFrame(t1:GetPivot(), expT1, 1e-3), "Turret_01 pivot mismatch: " .. tostring(t1:GetPivot()))
	assert(closeCFrame(t2:GetPivot(), expT2, 1e-3), "Turret_02 pivot mismatch: " .. tostring(t2:GetPivot()))
	assert(closeCFrame(gp:GetPivot(), expGp, 1e-3), "GuardPost_01 pivot mismatch: " .. tostring(gp:GetPivot()))
	table.insert(checks, "pivots")

	local function verifyTurretRefs(turret: Model, expectedHealth: number, expectBoss: boolean)
		local chassis = turret:FindFirstChild("Chassis") :: BasePart
		local head = turret:FindFirstChild("Head") :: BasePart
		assert(chassis and head, "missing parts on " .. turret.Name)
		assert(turret.PrimaryPart == chassis, "PrimaryPart mismatch on " .. turret.Name)

		local weld = chassis:FindFirstChild("StudioWeld") :: WeldConstraint
		assert(weld and weld.Part0 == chassis and weld.Part1 == head, "WeldConstraint mismatch on " .. turret.Name)

		local motor = chassis:FindFirstChild("YawJoint") :: Motor6D
		assert(motor and motor.Part0 == chassis and motor.Part1 == head, "Motor6D mismatch on " .. turret.Name)

		local rope = chassis:FindFirstChild("Cable") :: RopeConstraint
		local att0 = chassis:FindFirstChild("Att0") :: Attachment
		local att1 = head:FindFirstChild("Att1") :: Attachment
		assert(rope and rope.Attachment0 == att0 and rope.Attachment1 == att1, "RopeConstraint mismatch on " .. turret.Name)

		local headRef = turret:FindFirstChild("HeadRef") :: ObjectValue
		assert(headRef and headRef.Value == head, "ObjectValue mismatch on " .. turret.Name)

		assert(turret:GetAttribute("PrefabId") == "props/turret", "PrefabId mismatch")
		assert(turret:GetAttribute("Category") == "Defense", "Category mismatch")
		assert(turret:GetAttribute("MaxHealth") == expectedHealth, "MaxHealth mismatch on " .. turret.Name)
		local childHash = turret:GetAttribute("TotemChildHash")
		assert(type(childHash) == "string" and string.sub(childHash, 1, 3) == "v1:" and #childHash == 47, "invalid TotemChildHash: " .. tostring(childHash))
		assert(CollectionService:HasTag(turret, "Interactive"), "missing Interactive tag")
		assert(CollectionService:HasTag(turret, "Boss") == expectBoss, "Boss tag mismatch on " .. turret.Name)
	end

	verifyTurretRefs(t1, 250, true)
	verifyTurretRefs(t2, 100, false)
	table.insert(checks, "refs_attrs_tags_across_stamps")

	-- Pivot inside live Studio and verify rigid-body invariance
	local c1 = t1:FindFirstChild("Chassis") :: BasePart
	local h1 = t1:FindFirstChild("Head") :: BasePart
	local relBefore = c1.CFrame:ToObjectSpace(h1.CFrame)
	t1:PivotTo(CFrame.new(50, 12, -20) * CFrame.Angles(0.2, 1.1, -0.1))
	local relAfter = c1.CFrame:ToObjectSpace(h1.CFrame)
	assert(closeCFrame(relBefore, relAfter, 1e-4), "PivotTo broke rigid relative transform")
	table.insert(checks, "live_pivot_rigid")

	local palette = ServerStorage:FindFirstChild("_TotemPalette")
	assert(palette ~= nil, "missing ServerStorage._TotemPalette")
	assert(palette:FindFirstChild("props/turret") ~= nil, "missing props/turret in palette")
	assert(palette:FindFirstChild("rooms/guard_post") ~= nil, "missing rooms/guard_post in palette")
	table.insert(checks, "palette")
end)

print("TOTEM_VERIFY_JSON:" .. HttpService:JSONEncode({{
	ok = ok,
	checks = checks,
	error = if ok then nil else tostring(err),
}}))
"#,
        cf_t1 = cframe_to_luau_constructor(cf_t1),
        cf_t2 = cframe_to_luau_constructor(cf_t2),
        cf_gp = cframe_to_luau_constructor(cf_gp),
    );

    let script_path = repo.path().join("verify_hydrated.luau");
    fs::write(&script_path, luau_script).unwrap();

    let output = run_studio_luau(Some(&repo.path().join("game.rbxl")), &script_path);
    let report: VerifyReport = output
        .lines()
        .filter_map(|line| line.trim().strip_prefix("TOTEM_VERIFY_JSON:"))
        .filter_map(|json_str| serde_json::from_str::<VerifyReport>(json_str).ok())
        .next()
        .unwrap_or_else(|| {
            panic!("could not find TOTEM_VERIFY_JSON line in Studio output:\n{output}")
        });

    assert!(
        report.ok,
        "Studio verification script failed: {:?}\nfull output:\n{output}",
        report.error
    );
    assert_eq!(
        report.checks,
        vec![
            "pivots",
            "refs_attrs_tags_across_stamps",
            "live_pivot_rigid",
            "palette",
        ]
    );
}

#[test]
#[ignore = "requires a local Roblox Studio installation; run with `cargo test -- --ignored`"]
fn local_studio_play_mode_preserves_child_hash() {
    #[derive(Debug, Deserialize)]
    struct PlayReport {
        ok: bool,
        authority_server_enabled: bool,
        server_hashes: BTreeMap<String, Option<String>>,
        client_hashes: BTreeMap<String, Option<String>>,
        palette_hash: Option<String>,
        removed_attribute_logs: Vec<String>,
        error: Option<String>,
    }

    let repo = FixtureRepo::new();
    repo.write_prefab("props/barricade", &build_barricade_prefab(false));
    repo.write_prefab("props/turret", &build_barricade_prefab(true));
    let mut gp_dom = build_guard_post_prefab();
    let gp_root = gp_dom.root().children()[0];
    gp_dom.insert(
        gp_root,
        make_stub(
            "FrontBarricade",
            "props/barricade",
            CFrame::new(Vector3::new(2.0, 0.5, 0.0), Matrix3::identity()),
            vec![],
            vec![],
        ),
    );
    repo.write_prefab("rooms/guard_post", &gp_dom);

    let (mut place, map) = make_base_place_with_map("Arena");
    let starter_player = place.insert(place.root_ref(), InstanceBuilder::new("StarterPlayer"));
    place.insert(starter_player, InstanceBuilder::new("StarterPlayerScripts"));
    place.insert(place.root_ref(), InstanceBuilder::new("ReplicatedStorage"));
    place.insert(
        place.root_ref(),
        InstanceBuilder::new("ServerScriptService"),
    );
    place.insert(
        map,
        make_stub(
            "Barricade_01",
            "props/barricade",
            CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity()),
            vec![],
            vec![],
        ),
    );
    place.insert(
        map,
        make_stub(
            "Barricade_02",
            "props/barricade",
            CFrame::new(Vector3::new(10.0, 0.0, 0.0), Matrix3::identity()),
            vec![],
            vec![],
        ),
    );
    place.insert(
        map,
        make_stub(
            "Turret_01",
            "props/turret",
            CFrame::new(Vector3::new(-10.0, 0.0, 0.0), Matrix3::identity()),
            vec![],
            vec![],
        ),
    );
    place.insert(
        map,
        make_stub(
            "GuardPost_01",
            "rooms/guard_post",
            CFrame::new(Vector3::new(25.0, 0.0, 12.0), Matrix3::identity()),
            vec![],
            vec![],
        ),
    );
    repo.write_place("raw.rbxl", &place);

    repo.cmd()
        .args(["hydrate", "--input", "raw.rbxl", "--output", "game.rbxl"])
        .assert()
        .success();

    let hyd = read_binary_file(&repo.path().join("game.rbxl")).unwrap();
    let expected_hash = |path: &str| -> String {
        let r = find_instance_by_path(&hyd, path).unwrap();
        let attrs = get_attributes(hyd.get_by_ref(r).unwrap()).unwrap();
        let h = get_attr_string(attrs, TOTEM_CHILD_HASH_ATTR)
            .unwrap()
            .unwrap_or_else(|| panic!("missing TotemChildHash at {path}"))
            .to_string();
        assert_valid_child_hash_format(&h);
        h
    };

    let exp_bar1 = expected_hash("Workspace/Maps/Arena/Barricade_01");
    let exp_bar2 = expected_hash("Workspace/Maps/Arena/Barricade_02");
    let exp_tur1 = expected_hash("Workspace/Maps/Arena/Turret_01");
    let exp_gp1 = expected_hash("Workspace/Maps/Arena/GuardPost_01");
    let exp_nested = expected_hash("Workspace/Maps/Arena/GuardPost_01/FrontBarricade");
    let pal_folder = find_instance_by_path(&hyd, "ServerStorage/_TotemPalette").unwrap();
    let pal_bar_ref = hyd
        .get_by_ref(pal_folder)
        .unwrap()
        .children()
        .iter()
        .copied()
        .find(|&r| hyd.get_by_ref(r).unwrap().name == "props/barricade")
        .expect("palette props/barricade");
    let exp_palette = {
        let attrs = get_attributes(hyd.get_by_ref(pal_bar_ref).unwrap()).unwrap();
        let h = get_attr_string(attrs, TOTEM_CHILD_HASH_ATTR)
            .unwrap()
            .expect("missing TotemChildHash on palette props/barricade")
            .to_string();
        assert_valid_child_hash_format(&h);
        h
    };

    let luau_script = r#"--!strict
local HttpService = game:GetService("HttpService")
local LogService = game:GetService("LogService")
local ReplicatedStorage = game:GetService("ReplicatedStorage")
local ServerScriptService = game:GetService("ServerScriptService")
local StarterPlayer = game:GetService("StarterPlayer")
local StudioTestService = game:GetService("StudioTestService")

local okOuter, errOuter = xpcall(function()
	local authorityEnabled = false
	pcall(function()
		local ws: any = workspace
		for _, item in ipairs((Enum :: any).AuthorityMode:GetEnumItems()) do
			if item.Name == "Server" then
				ws.AuthorityMode = item
				authorityEnabled = true
			end
		end
	end)

	local re = Instance.new("RemoteEvent")
	re.Name = "TotemPlayHashReport"
	re.Parent = ReplicatedStorage

	local clientScript = Instance.new("LocalScript")
	clientScript.Name = "TotemPlayHashClient"
	clientScript.Source = [[
local LogService = game:GetService("LogService")
local ReplicatedStorage = game:GetService("ReplicatedStorage")

task.wait(0.8)
local arena = workspace:WaitForChild("Maps", 5):WaitForChild("Arena", 5)
local bar1 = arena:WaitForChild("Barricade_01", 5)
local bar2 = arena:WaitForChild("Barricade_02", 5)
local tur1 = arena:WaitForChild("Turret_01", 5)
local gp1 = arena:WaitForChild("GuardPost_01", 5)
local nested = gp1:WaitForChild("FrontBarricade", 5)

local hashes = {
	Barricade_01 = bar1:GetAttribute("TotemChildHash"),
	Barricade_02 = bar2:GetAttribute("TotemChildHash"),
	Turret_01 = tur1:GetAttribute("TotemChildHash"),
	GuardPost_01 = gp1:GetAttribute("TotemChildHash"),
	FrontBarricade = nested:GetAttribute("TotemChildHash"),
}

local removedLogs = {}
local targetPattern = "Removed invalid " .. "attribute"
for _, entry in ipairs(LogService:GetLogHistory()) do
	if string.find(entry.message, targetPattern, 1, true) then
		table.insert(removedLogs, entry.message)
	end
end

local remote = ReplicatedStorage:WaitForChild("TotemPlayHashReport", 5) :: RemoteEvent
remote:FireServer({ hashes = hashes, removedLogs = removedLogs })
]]
	local sps = StarterPlayer:FindFirstChildOfClass("StarterPlayerScripts")
	assert(sps ~= nil, "missing StarterPlayerScripts")
	clientScript.Parent = sps

	local serverScript = Instance.new("Script")
	serverScript.Name = "TotemPlayHashServer"
	serverScript.Source = [[
local LogService = game:GetService("LogService")
local Players = game:GetService("Players")
local ReplicatedStorage = game:GetService("ReplicatedStorage")
local ServerStorage = game:GetService("ServerStorage")
local StudioTestService = game:GetService("StudioTestService")

local clientPayload: any = nil
local remote = ReplicatedStorage:WaitForChild("TotemPlayHashReport", 5) :: RemoteEvent
remote.OnServerEvent:Connect(function(_, payload)
	clientPayload = payload
end)

if #Players:GetPlayers() == 0 then
	Players.PlayerAdded:Wait()
end
local deadline = os.clock() + 10
while clientPayload == nil and os.clock() < deadline do
	task.wait(0.1)
end
task.wait(0.3)

local arena = workspace:WaitForChild("Maps", 5):WaitForChild("Arena", 5)
local bar1 = arena:WaitForChild("Barricade_01", 5)
local bar2 = arena:WaitForChild("Barricade_02", 5)
local tur1 = arena:WaitForChild("Turret_01", 5)
local gp1 = arena:WaitForChild("GuardPost_01", 5)
local nested = gp1:WaitForChild("FrontBarricade", 5)

local serverHashes = {
	Barricade_01 = bar1:GetAttribute("TotemChildHash"),
	Barricade_02 = bar2:GetAttribute("TotemChildHash"),
	Turret_01 = tur1:GetAttribute("TotemChildHash"),
	GuardPost_01 = gp1:GetAttribute("TotemChildHash"),
	FrontBarricade = nested:GetAttribute("TotemChildHash"),
}

local paletteHash = nil
local palette = ServerStorage:FindFirstChild("_TotemPalette")
if palette then
	local palBar = palette:FindFirstChild("props/barricade")
	if palBar then
		paletteHash = palBar:GetAttribute("TotemChildHash")
	end
end

local removedLogs = {}
local targetPattern = "Removed invalid " .. "attribute"
for _, entry in ipairs(LogService:GetLogHistory()) do
	if string.find(entry.message, targetPattern, 1, true) then
		table.insert(removedLogs, entry.message)
	end
end
if clientPayload and clientPayload.removedLogs then
	for _, msg in ipairs(clientPayload.removedLogs) do
		table.insert(removedLogs, msg)
	end
end

StudioTestService:EndTest({
	ok = clientPayload ~= nil,
	server_hashes = serverHashes,
	client_hashes = if clientPayload then clientPayload.hashes else {},
	palette_hash = paletteHash,
	removed_attribute_logs = removedLogs,
})
]]
	serverScript.Parent = ServerScriptService

	task.wait(3)
	local ok, testRes = pcall(function()
		return StudioTestService:ExecutePlayModeAsync({ play_hash_check = true })
	end)

	local outerRemoved = {}
	local targetPattern = "Removed invalid " .. "attribute"
	for _, entry in ipairs(LogService:GetLogHistory()) do
		if string.find(entry.message, targetPattern, 1, true) then
			table.insert(outerRemoved, entry.message)
		end
	end

	local combinedLogs = {}
	if ok and type(testRes) == "table" and type(testRes.removed_attribute_logs) == "table" then
		for _, msg in ipairs(testRes.removed_attribute_logs) do
			table.insert(combinedLogs, msg)
		end
	end
	for _, msg in ipairs(outerRemoved) do
		table.insert(combinedLogs, msg)
	end

	print("TOTEM_PLAY_HASH_JSON:" .. HttpService:JSONEncode({
		ok = ok and type(testRes) == "table" and testRes.ok == true,
		authority_server_enabled = authorityEnabled,
		server_hashes = if ok and type(testRes) == "table" then testRes.server_hashes else {},
		client_hashes = if ok and type(testRes) == "table" then testRes.client_hashes else {},
		palette_hash = if ok and type(testRes) == "table" then testRes.palette_hash else nil,
		removed_attribute_logs = combinedLogs,
		error = if not ok then tostring(testRes) elseif type(testRes) ~= "table" or not testRes.ok then "client report missing" else nil,
	}))
end, debug.traceback)
if not okOuter then
	print("TOTEM_PLAY_HASH_JSON:" .. HttpService:JSONEncode({
		ok = false,
		authority_server_enabled = false,
		server_hashes = {},
		client_hashes = {},
		palette_hash = nil,
		removed_attribute_logs = {},
		error = tostring(errOuter),
	}))
end
"#;

    let script_path = repo.path().join("verify_play_hash.luau");
    fs::write(&script_path, luau_script).unwrap();

    let output = run_studio_luau(Some(&repo.path().join("game.rbxl")), &script_path);
    assert!(
        !output.contains("Removed invalid attribute"),
        "Studio output contained invalid-attribute warning:\n{output}"
    );
    let report: PlayReport = output
        .lines()
        .filter_map(|line| line.trim().strip_prefix("TOTEM_PLAY_HASH_JSON:"))
        .filter_map(|json_str| serde_json::from_str::<PlayReport>(json_str).ok())
        .next()
        .unwrap_or_else(|| {
            panic!("could not find TOTEM_PLAY_HASH_JSON line in Studio output:\n{output}")
        });

    assert!(
        report.ok,
        "Studio Play-mode hash test failed: {:?}\nfull output:\n{output}",
        report.error
    );
    assert!(
        report.authority_server_enabled,
        "expected Enum.AuthorityMode.Server to exercise Studio Play-mode attribute validation"
    );
    assert!(
        report.removed_attribute_logs.is_empty(),
        "unexpected Removed invalid attribute warnings: {:?}",
        report.removed_attribute_logs
    );

    let expected = [
        ("Barricade_01", exp_bar1),
        ("Barricade_02", exp_bar2),
        ("Turret_01", exp_tur1),
        ("GuardPost_01", exp_gp1),
        ("FrontBarricade", exp_nested),
    ];
    for (name, exp) in expected {
        assert_eq!(
            report.server_hashes.get(name).and_then(|v| v.as_deref()),
            Some(exp.as_str()),
            "server TotemChildHash mismatch during Play for {name}"
        );
        assert_eq!(
            report.client_hashes.get(name).and_then(|v| v.as_deref()),
            Some(exp.as_str()),
            "client TotemChildHash mismatch during Play for {name}"
        );
    }
    assert_eq!(
        report.palette_hash.as_deref(),
        Some(exp_palette.as_str()),
        "ServerStorage._TotemPalette TotemChildHash mismatch during Play"
    );
}

fn decode_base64(input: &str) -> Vec<u8> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    assert_eq!(bytes.len() % 4, 0, "invalid base64 length");

    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let (chunks, _) = bytes.as_chunks::<4>();
    for chunk in chunks {
        let a = val(chunk[0]).expect("valid base64 char");
        let b = val(chunk[1]).expect("valid base64 char");
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2]).expect("valid base64 char");
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3]).expect("valid base64 char");
                out.push((c << 6) | d);
            }
        }
    }
    out
}

fn splice_studio_maps_into_place(base_place_path: &Path, maps_rbxm_bytes: &[u8], out_path: &Path) {
    let mut place_dom = read_binary_file(base_place_path).expect("read base place");
    let mut maps_dom =
        rbx_binary::from_reader(std::io::Cursor::new(maps_rbxm_bytes)).expect("decode Studio Maps");

    let old_maps = find_instance_by_path(&place_dom, "Workspace/Maps").unwrap();
    place_dom.destroy(old_maps);

    let ws_ref = find_instance_by_path(&place_dom, "Workspace").unwrap();
    let new_maps_ref = maps_dom.root().children()[0];
    assert_eq!(maps_dom.get_by_ref(new_maps_ref).unwrap().name, "Maps");
    maps_dom.transfer(new_maps_ref, &mut place_dom, ws_ref);

    write_binary_file_atomic(out_path, &place_dom, place_dom.root().children(), false)
        .expect("write spliced place");
}

#[test]
#[ignore = "requires a local Roblox Studio installation; run with `cargo test -- --ignored`"]
fn local_studio_saves_edited_place_through_dehydrate_and_promote() {
    #[derive(Debug, Deserialize)]
    struct EditReport {
        ok: bool,
        clean_maps_b64: Option<String>,
        dirty_maps_b64: Option<String>,
        error: Option<String>,
    }

    let repo = FixtureRepo::new();
    let studio_pole =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/studio/totem_pole.rbxm");
    let dest_pole = repo.path().join("assets/prefabs/props/totem_pole.rbxm");
    fs::create_dir_all(dest_pole.parent().unwrap()).unwrap();
    fs::copy(&studio_pole, &dest_pole).expect("copy Studio totem_pole.rbxm");

    repo.write_prefab("props/turret", &build_barricade_prefab(true));
    repo.write_prefab("rooms/guard_post", &build_guard_post_prefab());

    let cf_pole_1 = CFrame::new(
        Vector3::new(10.0, 0.0, -5.0),
        from_orientation_yxz(0.0, 0.6, 0.0),
    );
    let cf_pole_2 = CFrame::new(
        Vector3::new(-14.0, 2.0, 8.0),
        from_orientation_yxz(0.0, -1.1, 0.0),
    );
    let cf_t1 = CFrame::new(
        Vector3::new(22.0, 1.0, 6.0),
        from_orientation_yxz(0.05, -0.4, 0.0),
    );
    let cf_gp = CFrame::new(
        Vector3::new(-28.0, 0.0, -12.0),
        from_orientation_yxz(0.0, 0.9, 0.0),
    );

    let new_pole_1_cf = CFrame::new(
        Vector3::new(18.0, 1.5, -9.0),
        from_orientation_yxz(0.08, 1.25, -0.04),
    );
    let new_gp_cf = CFrame::new(
        Vector3::new(-32.0, 3.0, -16.0),
        from_orientation_yxz(0.0, -0.75, 0.0),
    );
    let promoted_pole_cf = CFrame::new(
        Vector3::new(24.0, 2.5, -11.0),
        from_orientation_yxz(-0.05, 1.9, 0.06),
    );

    let (mut place, map) = make_base_place_with_map("Arena");
    place.insert(
        map,
        make_stub(
            "TotemPole_01",
            "props/totem_pole",
            cf_pole_1,
            vec![("CarvingCount", Variant::Float64(5.0))],
            vec!["Sacred"],
        ),
    );
    place.insert(
        map,
        make_stub(
            "TotemPole_02",
            "props/totem_pole",
            cf_pole_2,
            vec![],
            vec![],
        ),
    );
    place.insert(
        map,
        make_stub("Turret_01", "props/turret", cf_t1, vec![], vec![]),
    );
    place.insert(
        map,
        make_stub("GuardPost_01", "rooms/guard_post", cf_gp, vec![], vec![]),
    );
    repo.write_place("raw.rbxl", &place);

    repo.cmd()
        .args(["hydrate", "--input", "raw.rbxl", "--output", "game.rbxl"])
        .assert()
        .success();

    let luau_script = format!(
        r#"--!strict
local CollectionService = game:GetService("CollectionService")
local EncodingService = game:GetService("EncodingService")
local HttpService = game:GetService("HttpService")
local SerializationService = game:GetService("SerializationService")

local cleanB64: string? = nil
local dirtyB64: string? = nil

local ok, err = pcall(function()
	local maps = workspace:WaitForChild("Maps", 5) :: Folder
	local arena = maps:WaitForChild("Arena", 5) :: Folder
	local pole1 = arena:WaitForChild("TotemPole_01", 5) :: Model
	local turret = arena:WaitForChild("Turret_01", 5) :: Model
	local gp = arena:WaitForChild("GuardPost_01", 5) :: Model

	-- Phase 1: clean Studio edits (PivotTo, rename, root attr/tag, unrelated map Part)
	pole1:PivotTo({new_pole_1_cf})
	gp:PivotTo({new_gp_cf})
	turret.Name = "Turret_North"
	turret:SetAttribute("MaxHealth", 300)
	CollectionService:AddTag(turret, "Overclocked")

	local mapLamp = Instance.new("Part")
	mapLamp.Name = "MapLamp"
	mapLamp.Anchored = true
	mapLamp.Size = Vector3.new(1, 6, 1)
	mapLamp.Position = Vector3.new(0, 3, 15)
	mapLamp.Parent = arena

	local cleanBuf = SerializationService:SerializeInstancesAsync({{ maps }})
	cleanB64 = buffer.tostring(EncodingService:Base64Encode(cleanBuf))

	-- Phase 2: dirty child edit inside Studio while TotemPole_01 is pivoted elsewhere
	pole1:PivotTo({promoted_pole_cf})
	local eyes = pole1:FindFirstChild("CrownEyes") :: BasePart
	assert(eyes ~= nil, "missing CrownEyes")
	eyes.Size = Vector3.new(1.8, 0.5, 0.5)
	eyes.Color = Color3.fromRGB(80, 255, 220)

	local upperFace = pole1:FindFirstChild("UpperFace") :: BasePart
	local column = pole1:FindFirstChild("Column") :: BasePart
	assert(upperFace ~= nil and column ~= nil, "missing UpperFace or Column")

	local feather = Instance.new("Part")
	feather.Name = "Feather"
	feather.Anchored = true
	feather.Material = Enum.Material.Neon
	feather.Color = Color3.fromRGB(255, 110, 90)
	feather.Size = Vector3.new(0.3, 1.4, 0.8)
	feather.CFrame = pole1:GetPivot() * CFrame.new(0, 11.2, 0.5)
	feather.Parent = pole1

	local weldFeather = Instance.new("WeldConstraint")
	weldFeather.Name = "WeldFeather"
	weldFeather.Part0 = upperFace
	weldFeather.Part1 = feather
	weldFeather.Parent = column

	local dirtyBuf = SerializationService:SerializeInstancesAsync({{ maps }})
	dirtyB64 = buffer.tostring(EncodingService:Base64Encode(dirtyBuf))
end)

print("TOTEM_STUDIO_EDIT_JSON:" .. HttpService:JSONEncode({{
	ok = ok,
	clean_maps_b64 = cleanB64,
	dirty_maps_b64 = dirtyB64,
	error = if ok then nil else tostring(err),
}}))
"#,
        new_pole_1_cf = cframe_to_luau_constructor(new_pole_1_cf),
        new_gp_cf = cframe_to_luau_constructor(new_gp_cf),
        promoted_pole_cf = cframe_to_luau_constructor(promoted_pole_cf),
    );

    let script_path = repo.path().join("edit_and_export.luau");
    fs::write(&script_path, luau_script).unwrap();

    let output = run_studio_luau(Some(&repo.path().join("game.rbxl")), &script_path);
    let report: EditReport = output
        .lines()
        .filter_map(|line| line.trim().strip_prefix("TOTEM_STUDIO_EDIT_JSON:"))
        .filter_map(|json_str| serde_json::from_str::<EditReport>(json_str).ok())
        .next()
        .unwrap_or_else(|| {
            panic!("could not find TOTEM_STUDIO_EDIT_JSON line in Studio output:\n{output}")
        });
    assert!(
        report.ok,
        "Studio edit script failed: {:?}\nfull output:\n{output}",
        report.error
    );

    let clean_bytes = decode_base64(report.clean_maps_b64.as_deref().unwrap());
    let dirty_bytes = decode_base64(report.dirty_maps_b64.as_deref().unwrap());

    let game_rbxl = repo.path().join("game.rbxl");
    let studio_clean_rbxl = repo.path().join("studio_clean.rbxl");
    let studio_dirty_rbxl = repo.path().join("studio_dirty.rbxl");
    splice_studio_maps_into_place(&game_rbxl, &clean_bytes, &studio_clean_rbxl);
    splice_studio_maps_into_place(&game_rbxl, &dirty_bytes, &studio_dirty_rbxl);

    // 1. Clean Studio-edited place must dehydrate cleanly with exit code 0 and re-hydrate cleanly.
    let clean_dehyd_out = repo
        .cmd()
        .args([
            "dehydrate",
            "--input",
            "studio_clean.rbxl",
            "--output",
            "dehyd_clean.rbxl",
        ])
        .output()
        .unwrap();
    assert_eq!(
        clean_dehyd_out.status.code(),
        Some(0),
        "clean Studio-edited place failed dehydrate (exit {:?}):\n{}",
        clean_dehyd_out.status.code(),
        String::from_utf8_lossy(&clean_dehyd_out.stdout)
    );

    let dehyd_clean = read_binary_file(&repo.path().join("dehyd_clean.rbxl")).unwrap();
    assert!(find_instance_by_path(&dehyd_clean, "ServerStorage/_TotemPalette").is_err());
    assert!(find_instance_by_path(&dehyd_clean, "Workspace/Maps/Arena/MapLamp").is_ok());

    let clean_pole_stub =
        find_instance_by_path(&dehyd_clean, "Workspace/Maps/Arena/TotemPole_01").unwrap();
    assert!(approx_eq_cframe(
        resolve_model_pivot(&dehyd_clean, clean_pole_stub),
        new_pole_1_cf,
        1e-4
    ));
    let clean_gp_stub =
        find_instance_by_path(&dehyd_clean, "Workspace/Maps/Arena/GuardPost_01").unwrap();
    assert!(approx_eq_cframe(
        resolve_model_pivot(&dehyd_clean, clean_gp_stub),
        new_gp_cf,
        1e-4
    ));
    let turret_north =
        find_instance_by_path(&dehyd_clean, "Workspace/Maps/Arena/Turret_North").unwrap();
    let turret_north_inst = dehyd_clean.get_by_ref(turret_north).unwrap();
    assert_eq!(
        get_attributes(turret_north_inst).and_then(|a| a.get("MaxHealth")),
        Some(&Variant::Float64(300.0))
    );
    assert!(get_tags(turret_north_inst).is_some_and(|t| t.iter().any(|x| x == "Overclocked")));

    repo.cmd()
        .args([
            "hydrate",
            "--input",
            "dehyd_clean.rbxl",
            "--output",
            "rehyd_clean.rbxl",
        ])
        .assert()
        .success();

    // 2. Dirty Studio-edited place:
    //    - `dehydrate` without --force must exit 2 and refuse to write
    //    - `dehydrate --force` must discard the child edit while keeping pivot + MapLamp
    //    - `promote` + `dehydrate` + `hydrate` must propagate the edit to all stamps
    let dirty_dehyd_out = repo
        .cmd()
        .args([
            "--format",
            "json",
            "dehydrate",
            "--input",
            "studio_dirty.rbxl",
            "--output",
            "should_not_exist.rbxl",
        ])
        .output()
        .unwrap();
    assert_eq!(dirty_dehyd_out.status.code(), Some(2));
    assert!(!repo.path().join("should_not_exist.rbxl").exists());
    let dirty_report = parse_report(&dirty_dehyd_out.stdout);
    assert!(dirty_report.diagnostics.iter().any(|d| {
        d.code == "DIRTY_CHILD" && d.instance_path == "Workspace/Maps/Arena/TotemPole_01"
    }));

    repo.cmd()
        .args([
            "dehydrate",
            "--force",
            "--input",
            "studio_dirty.rbxl",
            "--output",
            "dehyd_forced.rbxl",
        ])
        .assert()
        .success();
    repo.cmd()
        .args([
            "hydrate",
            "--input",
            "dehyd_forced.rbxl",
            "--output",
            "rehyd_forced.rbxl",
        ])
        .assert()
        .success();
    let rehyd_forced = read_binary_file(&repo.path().join("rehyd_forced.rbxl")).unwrap();
    assert!(
        find_instance_by_path(&rehyd_forced, "Workspace/Maps/Arena/TotemPole_01/Feather").is_err(),
        "dehydrate --force should have discarded unpromoted Feather before promote"
    );
    assert!(find_instance_by_path(&rehyd_forced, "Workspace/Maps/Arena/MapLamp").is_ok());

    repo.cmd()
        .args([
            "promote",
            "--input",
            "studio_dirty.rbxl",
            "--instance",
            "Workspace/Maps/Arena/TotemPole_01",
        ])
        .assert()
        .success();
    repo.cmd()
        .args(["validate", "assets/prefabs/props/totem_pole.rbxm"])
        .assert()
        .success();

    // Verify promoted canonical model normalized back to origin, preserved defaults, and stripped UniqueIds
    let promoted_canon = read_binary_file(&dest_pole).unwrap();
    let canon_root_ref = promoted_canon.root().children()[0];
    assert!(approx_eq_cframe(
        resolve_model_pivot(&promoted_canon, canon_root_ref),
        CFrame::identity(),
        1e-4
    ));
    assert!(
        find_instance_by_path(&promoted_canon, "TotemPole/Feather").is_ok(),
        "promoted prefab missing Feather"
    );
    assert!(
        find_instance_by_path(&promoted_canon, "TotemPole/Column/WeldFeather").is_ok(),
        "promoted prefab missing WeldFeather"
    );
    let canon_root_inst = promoted_canon.get_by_ref(canon_root_ref).unwrap();
    assert_eq!(
        get_attributes(canon_root_inst).and_then(|a| a.get("CarvingCount")),
        Some(&Variant::Float64(3.0))
    );
    assert!(
        !get_tags(canon_root_inst).is_some_and(|t| t.iter().any(|x| x == "Sacred")),
        "promote without --keep-root-overrides leaked placement tag into canonical .rbxm"
    );
    for inst in promoted_canon.descendants() {
        assert!(!inst.properties.contains_key(&ustr("UniqueId")));
    }

    // Now dehydrate must succeed with exit code 0 without --force!
    repo.cmd()
        .args([
            "dehydrate",
            "--input",
            "studio_dirty.rbxl",
            "--output",
            "dehyd_after_promote.rbxl",
        ])
        .assert()
        .success();

    let dehyd_after = read_binary_file(&repo.path().join("dehyd_after_promote.rbxl")).unwrap();
    assert!(find_instance_by_path(&dehyd_after, "Workspace/Maps/Arena/MapLamp").is_ok());
    let promoted_stub =
        find_instance_by_path(&dehyd_after, "Workspace/Maps/Arena/TotemPole_01").unwrap();
    assert!(approx_eq_cframe(
        resolve_model_pivot(&dehyd_after, promoted_stub),
        promoted_pole_cf,
        1e-4
    ));

    // Re-hydrate and verify the promoted edit propagated cleanly to TotemPole_02 as well.
    repo.cmd()
        .args([
            "hydrate",
            "--input",
            "dehyd_after_promote.rbxl",
            "--output",
            "rehyd_after_promote.rbxl",
        ])
        .assert()
        .success();

    let rehyd = read_binary_file(&repo.path().join("rehyd_after_promote.rbxl")).unwrap();
    let p1_feather =
        find_instance_by_path(&rehyd, "Workspace/Maps/Arena/TotemPole_01/Feather").unwrap();
    let p2_feather =
        find_instance_by_path(&rehyd, "Workspace/Maps/Arena/TotemPole_02/Feather").unwrap();
    let expected_feather_rel = CFrame::new(Vector3::new(0.0, 11.2, 0.5), Matrix3::identity());
    assert!(approx_eq_cframe(
        get_cframe(rehyd.get_by_ref(p1_feather).unwrap()).unwrap(),
        mul_cframe(promoted_pole_cf, expected_feather_rel),
        1e-3
    ));
    assert!(approx_eq_cframe(
        get_cframe(rehyd.get_by_ref(p2_feather).unwrap()).unwrap(),
        mul_cframe(cf_pole_2, expected_feather_rel),
        1e-3
    ));
    let p2_eyes =
        find_instance_by_path(&rehyd, "Workspace/Maps/Arena/TotemPole_02/CrownEyes").unwrap();
    assert!(approx_eq_vec3(
        get_part_size(rehyd.get_by_ref(p2_eyes).unwrap()).unwrap(),
        Vector3::new(1.8, 0.5, 0.5),
        1e-3
    ));
    let p1_inst = rehyd
        .get_by_ref(find_instance_by_path(&rehyd, "Workspace/Maps/Arena/TotemPole_01").unwrap())
        .unwrap();
    assert_eq!(
        get_attributes(p1_inst).and_then(|a| a.get("CarvingCount")),
        Some(&Variant::Float64(5.0))
    );
    assert!(get_tags(p1_inst).is_some_and(|t| t.iter().any(|x| x == "Sacred")));

    // 3. Re-open the final rehydrated place in live Studio to confirm full round-trip parity.
    #[derive(Debug, Deserialize)]
    struct ReopenReport {
        ok: bool,
        error: Option<String>,
    }

    let reopen_script = format!(
        r#"--!strict
local CollectionService = game:GetService("CollectionService")
local HttpService = game:GetService("HttpService")

local function closeCFrame(a: CFrame, b: CFrame, eps: number): boolean
	if (a.Position - b.Position).Magnitude > eps then
		return false
	end
	local _, angle = (a * b:Inverse()):ToAxisAngle()
	return math.abs(angle) <= eps
end

local ok, err = pcall(function()
	local arena = workspace:WaitForChild("Maps", 5):WaitForChild("Arena", 5) :: Folder
	local p1 = arena:WaitForChild("TotemPole_01", 5) :: Model
	local p2 = arena:WaitForChild("TotemPole_02", 5) :: Model
	local turret = arena:WaitForChild("Turret_North", 5) :: Model
	local gp = arena:WaitForChild("GuardPost_01", 5) :: Model
	local lamp = arena:WaitForChild("MapLamp", 5) :: BasePart

	assert(closeCFrame(p1:GetPivot(), {promoted_pole_cf}, 1e-3), "TotemPole_01 pivot mismatch")
	assert(closeCFrame(p2:GetPivot(), {cf_pole_2}, 1e-3), "TotemPole_02 pivot mismatch")
	assert(closeCFrame(gp:GetPivot(), {new_gp_cf}, 1e-3), "GuardPost_01 pivot mismatch")
	assert(turret:GetAttribute("MaxHealth") == 300, "Turret_North MaxHealth mismatch")
	assert(CollectionService:HasTag(turret, "Overclocked"), "Turret_North tag missing")
	assert(lamp.Size == Vector3.new(1, 6, 1), "MapLamp missing/resized")

	local p2Feather = p2:FindFirstChild("Feather") :: BasePart
	local p2Upper = p2:FindFirstChild("UpperFace") :: BasePart
	local p2Col = p2:FindFirstChild("Column") :: BasePart
	local p2Eyes = p2:FindFirstChild("CrownEyes") :: BasePart
	assert(p2Feather and p2Upper and p2Col and p2Eyes, "TotemPole_02 missing promoted children")
	assert((p2Eyes.Size - Vector3.new(1.8, 0.5, 0.5)).Magnitude < 1e-3, "TotemPole_02 CrownEyes size mismatch")
	local weldFeather = p2Col:FindFirstChild("WeldFeather") :: WeldConstraint
	assert(weldFeather and weldFeather.Part0 == p2Upper and weldFeather.Part1 == p2Feather, "WeldFeather ref mismatch on TotemPole_02")
end)

print("TOTEM_REOPEN_JSON:" .. HttpService:JSONEncode({{
	ok = ok,
	error = if ok then nil else tostring(err),
}}))
"#,
        promoted_pole_cf = cframe_to_luau_constructor(promoted_pole_cf),
        cf_pole_2 = cframe_to_luau_constructor(cf_pole_2),
        new_gp_cf = cframe_to_luau_constructor(new_gp_cf),
    );
    let reopen_path = repo.path().join("verify_reopened.luau");
    fs::write(&reopen_path, reopen_script).unwrap();
    let reopen_out = run_studio_luau(
        Some(&repo.path().join("rehyd_after_promote.rbxl")),
        &reopen_path,
    );
    let reopen_report: ReopenReport = reopen_out
        .lines()
        .filter_map(|line| line.trim().strip_prefix("TOTEM_REOPEN_JSON:"))
        .filter_map(|json_str| serde_json::from_str::<ReopenReport>(json_str).ok())
        .next()
        .unwrap_or_else(|| {
            panic!("could not find TOTEM_REOPEN_JSON line in Studio output:\n{reopen_out}")
        });
    assert!(
        reopen_report.ok,
        "Studio reopen verification failed: {:?}\nfull output:\n{reopen_out}",
        reopen_report.error
    );
}

// ---------------------------------------------------------------------------
// 13. Local Rojo End-to-End Test (opt-in via `cargo test -- --ignored`)
// ---------------------------------------------------------------------------

fn find_rojo_binary() -> PathBuf {
    if let Some(custom) = std::env::var_os("TOTEM_ROJO_BIN") {
        let path = PathBuf::from(custom);
        assert!(
            path.is_file(),
            "TOTEM_ROJO_BIN does not point to an executable file: {}",
            path.display()
        );
        return path;
    }

    let exe_name = if cfg!(windows) { "rojo.exe" } else { "rojo" };
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let home_dir = PathBuf::from(home);
        // Prefer direct tool binaries over shims (which can fail in temp dirs without a manifest).
        let direct_roots = [
            home_dir.join(".local/share/mise/installs/github-rojo-rbx-rojo"),
            home_dir.join(".rokit/tool-storage/rojo-rbx/rojo"),
        ];
        let mut candidates = Vec::new();
        for root in direct_roots {
            if let Ok(entries) = fs::read_dir(&root) {
                for entry in entries.flatten() {
                    let bin = entry.path().join(exe_name);
                    if bin.is_file() {
                        candidates.push(bin);
                    }
                }
            }
        }
        candidates.sort();
        if let Some(latest) = candidates.pop() {
            return latest;
        }
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }

    panic!("Rojo 7.7.1+ binary not found. Install Rojo or set TOTEM_ROJO_BIN.");
}

fn cframe_to_rojo_optional_json(cf: CFrame) -> serde_json::Value {
    let p = cf.position;
    let m = cf.orientation;
    serde_json::json!({
        "OptionalCFrame": {
            "position": [p.x, p.y, p.z],
            "orientation": [
                [m.x.x, m.x.y, m.x.z],
                [m.y.x, m.y.y, m.y.z],
                [m.z.x, m.z.y, m.z.z],
            ]
        }
    })
}

fn transform_model_subparts(dom: &mut WeakDom, model_ref: Ref, delta: CFrame, new_pivot: CFrame) {
    let refs: Vec<Ref> = dom
        .descendants_of(model_ref)
        .skip(1)
        .map(|i| i.referent())
        .collect();
    for r in refs {
        if let Some(inst) = dom.get_by_ref_mut(r)
            && is_base_part(inst.class.as_str())
            && let Some(cf) = get_cframe(inst)
        {
            inst.properties
                .insert(ustr("CFrame"), Variant::CFrame(mul_cframe(delta, cf)));
        }
    }
    if let Some(model) = dom.get_by_ref_mut(model_ref) {
        set_model_world_pivot(model, new_pivot);
    }
}

#[test]
#[ignore = "requires Rojo 7.7.1+ installed locally; run with `cargo test -- --ignored`"]
fn local_rojo_end_to_end_build_hydrate_dehydrate_syncback() {
    let rojo = find_rojo_binary();
    let repo = FixtureRepo::new();

    // 1. Initialize default totem.toml and copy Studio-exported totem_pole.rbxm
    repo.cmd().args(["init"]).assert().success();
    assert!(repo.path().join("totem.toml").is_file());

    let studio_pole =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/studio/totem_pole.rbxm");
    let dest_pole = repo.path().join("assets/prefabs/props/totem_pole.rbxm");
    fs::create_dir_all(dest_pole.parent().unwrap()).unwrap();
    fs::copy(&studio_pole, &dest_pole).expect("copy totem_pole.rbxm");

    // 2. Scaffold the recommended 3-project Fully Managed Rojo layout:
    //    - src/ scripts (`Server`, `Client`, `Shared`)
    //    - default.project.json (code-only, safe for `rojo serve`)
    //    - build.project.json (code + Workspace/Maps + ServerStorage)
    //    - syncback.project.json (Workspace/Maps + ServerStorage with syncbackRules)
    fs::create_dir_all(repo.path().join("src/server")).unwrap();
    fs::create_dir_all(repo.path().join("src/client")).unwrap();
    fs::create_dir_all(repo.path().join("src/shared")).unwrap();
    fs::write(
        repo.path().join("src/server/init.server.luau"),
        "print(\"server ready\")\n",
    )
    .unwrap();
    fs::write(
        repo.path().join("src/client/init.client.luau"),
        "print(\"client ready\")\n",
    )
    .unwrap();
    fs::write(
        repo.path().join("src/shared/Config.luau"),
        "return { Version = 1 }\n",
    )
    .unwrap();

    fs::create_dir_all(repo.path().join("assets/maps/Village")).unwrap();
    fs::create_dir_all(repo.path().join("assets/server_storage/KeepFolder")).unwrap();
    fs::write(
        repo.path()
            .join("assets/server_storage/KeepFolder/init.meta.json"),
        r#"{ "className": "Folder" }"#,
    )
    .unwrap();

    fs::write(
        repo.path().join("default.project.json"),
        r#"{
  "name": "totem-e2e",
  "tree": {
    "$className": "DataModel",
    "ReplicatedStorage": {
      "$className": "ReplicatedStorage",
      "Shared": { "$path": "src/shared" }
    },
    "ServerScriptService": {
      "$className": "ServerScriptService",
      "Server": { "$path": "src/server" }
    },
    "StarterPlayer": {
      "$className": "StarterPlayer",
      "StarterPlayerScripts": {
        "$className": "StarterPlayerScripts",
        "Client": { "$path": "src/client" }
      }
    },
    "ServerStorage": {
      "$className": "ServerStorage",
      "$ignoreUnknownInstances": true,
      "$path": "assets/server_storage"
    },
    "Workspace": {
      "$className": "Workspace",
      "$properties": { "FilteringEnabled": true }
    }
  }
}"#,
    )
    .unwrap();

    fs::write(
        repo.path().join("build.project.json"),
        r#"{
  "name": "totem-e2e",
  "tree": {
    "$className": "DataModel",
    "ReplicatedStorage": {
      "$className": "ReplicatedStorage",
      "Shared": { "$path": "src/shared" }
    },
    "ServerScriptService": {
      "$className": "ServerScriptService",
      "Server": { "$path": "src/server" }
    },
    "StarterPlayer": {
      "$className": "StarterPlayer",
      "StarterPlayerScripts": {
        "$className": "StarterPlayerScripts",
        "Client": { "$path": "src/client" }
      }
    },
    "ServerStorage": {
      "$className": "ServerStorage",
      "$ignoreUnknownInstances": true,
      "$path": "assets/server_storage"
    },
    "Workspace": {
      "$className": "Workspace",
      "$properties": { "FilteringEnabled": true },
      "Maps": { "$path": "assets/maps" }
    }
  }
}"#,
    )
    .unwrap();

    fs::write(
        repo.path().join("syncback.project.json"),
        r#"{
  "name": "totem-e2e",
  "tree": {
    "$className": "DataModel",
    "ServerStorage": {
      "$className": "ServerStorage",
      "$path": "assets/server_storage"
    },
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
}"#,
    )
    .unwrap();

    let cf_pole_1 = CFrame::new(
        Vector3::new(10.0, 2.0, -5.0),
        from_orientation_yxz(0.0, 0.55, 0.0),
    );
    let cf_pole_2 = CFrame::new(
        Vector3::new(-16.0, 0.0, 12.0),
        from_orientation_yxz(0.0, -0.95, 0.0),
    );
    let new_pole_1_cf = CFrame::new(
        Vector3::new(22.0, 4.0, -14.0),
        from_orientation_yxz(0.08, 1.35, -0.05),
    );

    let marker_1 = serde_json::json!({
        "className": "Model",
        "properties": {
            "Tags": ["Sacred"],
            "WorldPivotData": cframe_to_rojo_optional_json(cf_pole_1),
        },
        "attributes": {
            "PrefabId": "props/totem_pole",
            "CarvingCount": 5.0
        }
    });
    let marker_2 = serde_json::json!({
        "className": "Model",
        "properties": {
            "WorldPivotData": cframe_to_rojo_optional_json(cf_pole_2),
        },
        "attributes": {
            "PrefabId": "props/totem_pole"
        }
    });
    fs::write(
        repo.path()
            .join("assets/maps/Village/TotemPole_01.model.json"),
        serde_json::to_string_pretty(&marker_1).unwrap(),
    )
    .unwrap();
    fs::write(
        repo.path()
            .join("assets/maps/Village/TotemPole_02.model.json"),
        serde_json::to_string_pretty(&marker_2).unwrap(),
    )
    .unwrap();

    let run_rojo = |args: &[&str]| {
        let out = std::process::Command::new(&rojo)
            .current_dir(repo.path())
            .args(args)
            .output()
            .expect("spawn rojo");
        assert!(
            out.status.success(),
            "rojo {:?} failed ({:?}):\nstdout:\n{}\nstderr:\n{}",
            args,
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };

    // 3. Verify code-only default.project.json builds cleanly (no Workspace/Maps),
    //    then build full raw place with build.project.json, validate, and hydrate (dev + release)
    run_rojo(&["build", "-o", "build/code_only.rbxl"]);
    let code_only_dom = read_binary_file(&repo.path().join("build/code_only.rbxl")).unwrap();
    assert!(find_instance_by_path(&code_only_dom, "Workspace/Maps").is_err());
    assert!(find_instance_by_path(&code_only_dom, "ServerScriptService/Server").is_ok());

    run_rojo(&["build", "build.project.json", "-o", "build/raw.rbxl"]);
    repo.cmd()
        .args(["validate", "assets/prefabs"])
        .assert()
        .success();
    repo.cmd()
        .args(["validate", "--input", "build/raw.rbxl"])
        .assert()
        .success();
    repo.cmd()
        .args([
            "hydrate",
            "--input",
            "build/raw.rbxl",
            "--output",
            "build/game.rbxl",
        ])
        .assert()
        .success();
    repo.cmd()
        .args([
            "hydrate",
            "--release",
            "--input",
            "build/raw.rbxl",
            "--output",
            "build/release.rbxl",
        ])
        .assert()
        .success();

    let rel_dom = read_binary_file(&repo.path().join("build/release.rbxl")).unwrap();
    assert!(find_instance_by_path(&rel_dom, "ServerStorage/_TotemPalette").is_err());

    // 4. Simulate map edits on build/game.rbxl:
    //    - Pivot/rotate TotemPole_01 and add a non-prefab Part `VillageLamp`
    //    - Edit a child part inside TotemPole_02 (resize CrownEyes)
    let mut edited = read_binary_file(&repo.path().join("build/game.rbxl")).unwrap();
    let p1_ref = find_instance_by_path(&edited, "Workspace/Maps/Village/TotemPole_01").unwrap();
    let p1_delta = mul_cframe(new_pole_1_cf, inverse_cframe(cf_pole_1));
    transform_model_subparts(&mut edited, p1_ref, p1_delta, new_pole_1_cf);

    let village_ref = find_instance_by_path(&edited, "Workspace/Maps/Village").unwrap();
    edited.insert(
        village_ref,
        make_part(
            "VillageLamp",
            Vector3::new(1.0, 5.0, 1.0),
            CFrame::new(Vector3::new(0.0, 2.5, 4.0), Matrix3::identity()),
        ),
    );

    let p2_eyes_ref =
        find_instance_by_path(&edited, "Workspace/Maps/Village/TotemPole_02/CrownEyes").unwrap();
    edited
        .get_by_ref_mut(p2_eyes_ref)
        .unwrap()
        .properties
        .insert(ustr("Size"), Variant::Vector3(Vector3::new(2.0, 0.6, 0.6)));
    write_binary_file_atomic(
        &repo.path().join("build/edited.rbxl"),
        &edited,
        edited.root().children(),
        false,
    )
    .unwrap();

    // 5. Dirty-child protection triggers exit code 2 until promoted
    let dirty_out = repo
        .cmd()
        .args([
            "dehydrate",
            "--input",
            "build/edited.rbxl",
            "--output",
            "build/should_not_exist.rbxl",
        ])
        .output()
        .unwrap();
    assert_eq!(dirty_out.status.code(), Some(2));
    assert!(!repo.path().join("build/should_not_exist.rbxl").exists());

    repo.cmd()
        .args([
            "promote",
            "--input",
            "build/edited.rbxl",
            "--instance",
            "Workspace/Maps/Village/TotemPole_02",
        ])
        .assert()
        .success();
    repo.cmd()
        .args(["validate", "assets/prefabs"])
        .assert()
        .success();
    repo.cmd()
        .args([
            "dehydrate",
            "--input",
            "build/edited.rbxl",
            "--output",
            "build/dehydrated.rbxl",
        ])
        .assert()
        .success();

    // 6. Sync back to disk with real Rojo 7.7.1 using syncback.project.json and verify clean repo state
    run_rojo(&[
        "syncback",
        "syncback.project.json",
        "--dry-run",
        "--list",
        "--input",
        "build/dehydrated.rbxl",
    ]);
    run_rojo(&[
        "syncback",
        "syncback.project.json",
        "--non-interactive",
        "--input",
        "build/dehydrated.rbxl",
    ]);
    assert!(
        !repo
            .path()
            .join("assets/server_storage/_TotemPalette")
            .exists(),
        "_TotemPalette leaked into Rojo syncback output"
    );

    let synced_pole_1 = fs::read_to_string(
        repo.path()
            .join("assets/maps/Village/TotemPole_01.model.json"),
    )
    .expect("synced TotemPole_01.model.json");
    assert!(synced_pole_1.contains("_TotemPivot"));
    assert!(synced_pole_1.contains("props/totem_pole"));
    assert!(!synced_pole_1.contains("CrownEyes"));
    assert!(!synced_pole_1.contains("UpperFace"));

    // 7. Rebuild from synced-back files with Rojo and re-hydrate with Totem
    run_rojo(&["build", "build.project.json", "-o", "build/rebuilt.rbxl"]);
    repo.cmd()
        .args([
            "hydrate",
            "--input",
            "build/rebuilt.rbxl",
            "--output",
            "build/rehydrated.rbxl",
        ])
        .assert()
        .success();

    let rehyd = read_binary_file(&repo.path().join("build/rehydrated.rbxl")).unwrap();
    assert!(find_instance_by_path(&rehyd, "ServerScriptService/Server").is_ok());
    assert!(find_instance_by_path(&rehyd, "ReplicatedStorage/Shared/Config").is_ok());
    assert!(find_instance_by_path(&rehyd, "StarterPlayer/StarterPlayerScripts/Client").is_ok());
    assert!(find_instance_by_path(&rehyd, "ServerStorage/KeepFolder").is_ok());
    let r_p1 = find_instance_by_path(&rehyd, "Workspace/Maps/Village/TotemPole_01").unwrap();
    let r_p2 = find_instance_by_path(&rehyd, "Workspace/Maps/Village/TotemPole_02").unwrap();
    assert!(approx_eq_cframe(
        resolve_model_pivot(&rehyd, r_p1),
        new_pole_1_cf,
        1e-4
    ));
    assert!(approx_eq_cframe(
        resolve_model_pivot(&rehyd, r_p2),
        cf_pole_2,
        1e-4
    ));

    let r_p1_eyes =
        find_instance_by_path(&rehyd, "Workspace/Maps/Village/TotemPole_01/CrownEyes").unwrap();
    assert!(approx_eq_vec3(
        get_part_size(rehyd.get_by_ref(r_p1_eyes).unwrap()).unwrap(),
        Vector3::new(2.0, 0.6, 0.6),
        1e-3
    ));
    let r_p1_inst = rehyd.get_by_ref(r_p1).unwrap();
    assert_eq!(
        get_attributes(r_p1_inst).and_then(|a| a.get("CarvingCount")),
        Some(&Variant::Float64(5.0))
    );
    assert!(get_tags(r_p1_inst).is_some_and(|t| t.iter().any(|x| x == "Sacred")));
    assert!(find_instance_by_path(&rehyd, "Workspace/Maps/Village/VillageLamp").is_ok());

    // 8. Verify .rbxm map container round-trip (like GreyboxLane/Corridor.rbxm) is byte-identical
    //    across build -> hydrate -> Studio UniqueId stamp -> dehydrate -> syncback.
    let mut lane_dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let corr_ref = lane_dom.insert(
        lane_dom.root_ref(),
        InstanceBuilder::new("Model").with_name("Corridor"),
    );
    lane_dom.insert(
        corr_ref,
        make_part("Floor", Vector3::new(100.0, 1.0, 16.0), CFrame::identity()),
    );
    lane_dom.insert(
        corr_ref,
        make_stub(
            "Pole_A",
            "props/totem_pole",
            CFrame::new(Vector3::new(20.0, 0.5, 0.0), Matrix3::identity()),
            vec![],
            vec![],
        ),
    );
    lane_dom.insert(
        corr_ref,
        make_stub(
            "Pole_B",
            "props/totem_pole",
            CFrame::new(Vector3::new(50.0, 0.5, 0.0), Matrix3::identity()),
            vec![("CarvingCount", Variant::Float64(9.0))],
            vec!["LaneOverride"],
        ),
    );
    fs::create_dir_all(repo.path().join("assets/maps/GreyboxLane")).unwrap();
    let corridor_rbxm = repo.path().join("assets/maps/GreyboxLane/Corridor.rbxm");
    write_binary_file_atomic(&corridor_rbxm, &lane_dom, lane_dom.root().children(), false).unwrap();

    // Normalize through one build -> dehydrate -> syncback so Rojo writes its canonical .rbxm baseline
    run_rojo(&["build", "build.project.json", "-o", "build/corr_raw1.rbxl"]);
    repo.cmd()
        .args([
            "dehydrate",
            "--input",
            "build/corr_raw1.rbxl",
            "--output",
            "build/corr_dehyd1.rbxl",
        ])
        .assert()
        .success();
    run_rojo(&[
        "syncback",
        "syncback.project.json",
        "--non-interactive",
        "--input",
        "build/corr_dehyd1.rbxl",
    ]);
    let baseline_corridor_bytes = fs::read(&corridor_rbxm).unwrap();

    // Now run full round-trip: build -> hydrate -> simulate Studio UniqueIds -> dehydrate -> syncback
    run_rojo(&["build", "build.project.json", "-o", "build/corr_raw2.rbxl"]);
    repo.cmd()
        .args([
            "hydrate",
            "--input",
            "build/corr_raw2.rbxl",
            "--output",
            "build/corr_hyd2.rbxl",
        ])
        .assert()
        .success();
    let mut studio_saved = read_binary_file(&repo.path().join("build/corr_hyd2.rbxl")).unwrap();
    let corr_ws_ref =
        find_instance_by_path(&studio_saved, "Workspace/Maps/GreyboxLane/Corridor").unwrap();
    let corr_desc: Vec<Ref> = studio_saved
        .descendants_of(corr_ws_ref)
        .map(|i| i.referent())
        .collect();
    for r in corr_desc {
        if let Some(inst) = studio_saved.get_by_ref_mut(r) {
            inst.properties.insert(
                ustr("UniqueId"),
                Variant::UniqueId(UniqueId::now().unwrap()),
            );
        }
    }
    write_binary_file_atomic(
        &repo.path().join("build/corr_studio.rbxl"),
        &studio_saved,
        studio_saved.root().children(),
        false,
    )
    .unwrap();

    repo.cmd()
        .args([
            "dehydrate",
            "--input",
            "build/corr_studio.rbxl",
            "--output",
            "build/corr_dehyd2.rbxl",
        ])
        .assert()
        .success();
    run_rojo(&[
        "syncback",
        "syncback.project.json",
        "--non-interactive",
        "--input",
        "build/corr_dehyd2.rbxl",
    ]);
    let after_corridor_bytes = fs::read(&corridor_rbxm).unwrap();
    assert_eq!(
        baseline_corridor_bytes, after_corridor_bytes,
        "Corridor.rbxm churned across clean build -> hydrate -> Studio UniqueId -> dehydrate -> syncback round-trip"
    );

    let synced_corr = read_binary_file(&corridor_rbxm).unwrap();
    let synced_pa = synced_corr
        .get_by_ref(find_instance_by_path(&synced_corr, "Corridor/Pole_A").unwrap())
        .unwrap();
    assert_eq!(get_attributes(synced_pa).map(|a| a.len()), Some(2));
    assert_eq!(
        get_raw_string_attr(synced_pa, "PrefabId"),
        Some("props/totem_pole")
    );
    assert!(get_tags(synced_pa).is_none_or(|t| t.is_empty()));

    let synced_pb = synced_corr
        .get_by_ref(find_instance_by_path(&synced_corr, "Corridor/Pole_B").unwrap())
        .unwrap();
    assert_eq!(
        get_attributes(synced_pb).and_then(|a| a.get("CarvingCount")),
        Some(&Variant::Float64(9.0))
    );
    assert!(
        get_attributes(synced_pb)
            .and_then(|a| a.get("Biome"))
            .is_none()
    );
    assert_eq!(
        get_tags(synced_pb).unwrap().iter().collect::<Vec<&str>>(),
        vec!["LaneOverride"]
    );
}
