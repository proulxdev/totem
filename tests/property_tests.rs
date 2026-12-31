use std::fs;

use proptest::prelude::*;
use rbx_dom_weak::{InstanceBuilder, WeakDom, ustr};
use rbx_types::{Attributes, CFrame, Matrix3, Variant, Vector3};
use tempfile::TempDir;

use totem::cframe::{
    approx_eq_cframe, approx_eq_mat3, approx_eq_vec3, determinant, from_orientation_yxz,
    inverse_cframe, mul_cframe, mul_mat, transpose_mat,
};
use totem::config::TotemConfig;
use totem::dehydrate::{DehydrateOptions, dehydrate};
use totem::dom::{
    TOTEM_CHILD_HASH_ATTR, TOTEM_PIVOT_NAME, find_instance_by_path, get_attr_string,
    get_attributes, get_cframe, get_part_size, read_binary_file, write_binary_file_atomic,
};
use totem::hash::TOTEM_CHILD_HASH_PREFIX;
use totem::hydrate::{HydrateOptions, hydrate};
use totem::promote::{PromoteOptions, promote};

fn make_stub(name: &str, prefab_id: &str, pivot: CFrame) -> InstanceBuilder {
    let mut attrs = Attributes::new();
    attrs.insert(
        "PrefabId".to_string(),
        Variant::String(prefab_id.to_string()),
    );
    let pivot_part = InstanceBuilder::new("Part")
        .with_name(TOTEM_PIVOT_NAME)
        .with_property("Anchored", true)
        .with_property("Size", Vector3::new(0.2, 0.2, 0.2))
        .with_property("CFrame", pivot);
    let pivot_ref = pivot_part.referent();
    InstanceBuilder::new("Model")
        .with_name(name)
        .with_property("Attributes", attrs)
        .with_property("PrimaryPart", pivot_ref)
        .with_property("WorldPivotData", Variant::OptionalCFrame(Some(pivot)))
        .with_child(pivot_part)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn prop_cframe_inverse_and_orthogonality(
        rx in -std::f64::consts::PI..std::f64::consts::PI,
        ry in -std::f64::consts::PI..std::f64::consts::PI,
        rz in -std::f64::consts::PI..std::f64::consts::PI,
        px in -500.0f32..500.0f32,
        py in -500.0f32..500.0f32,
        pz in -500.0f32..500.0f32,
    ) {
        let rot = from_orientation_yxz(rx, ry, rz);
        let rtr = mul_mat(transpose_mat(rot), rot);
        prop_assert!(approx_eq_mat3(rtr, Matrix3::identity(), 1e-4));
        let det = determinant(rot);
        prop_assert!((det - 1.0).abs() < 1e-4);

        let cf = CFrame::new(Vector3::new(px, py, pz), rot);
        let prod = mul_cframe(cf, inverse_cframe(cf));
        prop_assert!(approx_eq_cframe(prod, CFrame::identity(), 1e-3));
    }

    #[test]
    fn prop_transform_and_roundtrip_stability(
        rx in -1.5f64..1.5f64,
        ry in -std::f64::consts::PI..std::f64::consts::PI,
        rz in -1.5f64..1.5f64,
        tx in -100.0f32..100.0f32,
        ty in -50.0f32..50.0f32,
        tz in -100.0f32..100.0f32,
    ) {
        let dir = TempDir::new().unwrap();
        let prefab_dir = dir.path().join("assets/prefabs");
        fs::create_dir_all(&prefab_dir).unwrap();

        let mut prefab = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = prefab.insert(
            prefab.root_ref(),
            InstanceBuilder::new("Model")
                .with_name("Prop")
                .with_property("WorldPivotData", Variant::OptionalCFrame(Some(CFrame::identity()))),
        );
        prefab.insert(
            root,
            InstanceBuilder::new("Part")
                .with_name("BoxA")
                .with_property("Size", Vector3::new(2.0, 1.0, 1.5))
                .with_property("CFrame", CFrame::new(Vector3::new(1.0, 0.5, 0.0), Matrix3::identity()))
                .with_property("Anchored", true),
        );
        prefab.insert(
            root,
            InstanceBuilder::new("Part")
                .with_name("BoxB")
                .with_property("Size", Vector3::new(1.0, 3.0, 1.0))
                .with_property("CFrame", CFrame::new(Vector3::new(-1.0, 2.0, 0.5), Matrix3::identity()))
                .with_property("Anchored", true),
        );
        write_binary_file_atomic(&prefab_dir.join("prop.rbxm"), &prefab, prefab.root().children(), false).unwrap();

        let mut place = WeakDom::new(InstanceBuilder::new("DataModel"));
        let ws = place.insert(place.root_ref(), InstanceBuilder::new("Workspace"));
        let maps = place.insert(ws, InstanceBuilder::new("Folder").with_name("Maps"));
        let map = place.insert(maps, InstanceBuilder::new("Folder").with_name("PropMap"));
        place.insert(place.root_ref(), InstanceBuilder::new("ServerStorage"));
        let target_pivot = CFrame::new(Vector3::new(tx, ty, tz), from_orientation_yxz(rx, ry, rz));
        place.insert(map, make_stub("Stamp", "prop", target_pivot));

        let raw_path = dir.path().join("raw.rbxl");
        let hyd1_path = dir.path().join("hyd1.rbxl");
        let dehyd_path = dir.path().join("dehyd.rbxl");
        let hyd2_path = dir.path().join("hyd2.rbxl");
        write_binary_file_atomic(&raw_path, &place, place.root().children(), false).unwrap();

        let mut cfg = TotemConfig {
            base_dir: dir.path().to_path_buf(),
            ..Default::default()
        };
        cfg.palette.enabled = false;

        let h1 = hydrate(
            &HydrateOptions { input: raw_path, output: hyd1_path.clone(), release: false, dry_run: false },
            &cfg,
        );
        prop_assert!(h1.report.ok);

        let dom1 = read_binary_file(&hyd1_path).unwrap();
        let stamp1_ref = find_instance_by_path(&dom1, "Workspace/Maps/PropMap/Stamp").unwrap();
        let stamp1_attrs = get_attributes(dom1.get_by_ref(stamp1_ref).unwrap()).unwrap();
        let stamp1_hash = get_attr_string(stamp1_attrs, TOTEM_CHILD_HASH_ATTR)
            .unwrap()
            .expect("TotemChildHash on hyd1");
        prop_assert!(stamp1_hash.starts_with(TOTEM_CHILD_HASH_PREFIX));
        prop_assert_eq!(stamp1_hash.len(), 47);
        prop_assert!(stamp1_hash.len() <= 50);
        prop_assert!(!(stamp1_hash.len() == 64 && stamp1_hash.bytes().all(|b| b.is_ascii_hexdigit())));

        let box_a_ref = find_instance_by_path(&dom1, "Workspace/Maps/PropMap/Stamp/BoxA").unwrap();
        let box_b_ref = find_instance_by_path(&dom1, "Workspace/Maps/PropMap/Stamp/BoxB").unwrap();
        let box_a = dom1.get_by_ref(box_a_ref).unwrap();
        prop_assert!(approx_eq_vec3(
            get_part_size(box_a).unwrap(),
            Vector3::new(2.0, 1.0, 1.5),
            1e-3,
        ));

        // Rigid-body relative offset invariant
        let cf_a = get_cframe(box_a).unwrap();
        let cf_b = get_cframe(dom1.get_by_ref(box_b_ref).unwrap()).unwrap();
        let rel = mul_cframe(inverse_cframe(cf_a), cf_b);
        prop_assert!(approx_eq_vec3(
            rel.position,
            Vector3::new(-2.0, 1.5, 0.5),
            2e-3,
        ));

        // Promote back from arbitrary rotation, then dehydrate -> re-hydrate
        let prom = promote(
            &PromoteOptions {
                input: hyd1_path.clone(),
                instance: "Workspace/Maps/PropMap/Stamp".to_string(),
                id: None,
                keep_root_overrides: false,
                dry_run: false,
            },
            &cfg,
        );
        prop_assert!(prom.report.ok);

        let deh = dehydrate(
            &DehydrateOptions { input: hyd1_path, output: dehyd_path.clone(), force: false, dry_run: false },
            &cfg,
        );
        prop_assert!(deh.report.ok);

        let h2 = hydrate(
            &HydrateOptions { input: dehyd_path, output: hyd2_path.clone(), release: false, dry_run: false },
            &cfg,
        );
        prop_assert!(h2.report.ok);

        let dom2 = read_binary_file(&hyd2_path).unwrap();
        let box_a_2 = dom2.get_by_ref(find_instance_by_path(&dom2, "Workspace/Maps/PropMap/Stamp/BoxA").unwrap()).unwrap();
        let cf_a_2 = get_cframe(box_a_2).unwrap();
        prop_assert!(approx_eq_cframe(cf_a, cf_a_2, 5e-3));
        let _ = ustr("Size");
    }
}
